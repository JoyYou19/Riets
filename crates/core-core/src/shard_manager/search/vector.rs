//! Vector search: `{"vector": ...}` queries, and fusing vector hits with word hits.

use std::collections::HashSet;
use std::sync::Arc;

use ahash::{HashMap, HashMapExt};
use core_index::document::IndexPolicy;
use core_index::numeric_values::NumericValue;
use core_index::types::{DocId, XPathId};
use core_index::vector::{VectorHit, merge_hits};
use core_protocol::command_response_definitions::{SearchCommand, TotalHits};
use core_protocol::errors::CorelamoError;
use core_query::SearchHit;
use core_query::planner::RankPlan;
use core_query::resolver::QueryGroup;
use core_storage::search_database::SearchDocumentHit;
use simd_json::OwnedValue;
use tokio::task::JoinSet;

use crate::metrics::EmbeddingStatus;
use crate::shard_manager_helpers::compile_filters;
use crate::shard_worker::PreparedShardSearch;

use crate::shard_manager::ShardManager;

/// How many hits each list contributes to fusion. Deeper than a page, so a document ranked
/// moderately in both lists can still reach the top.
pub(super) const FUSION_DEPTH: usize = 100;

/// The usual RRF constant: damps the difference between the very top ranks.
pub(super) const RRF_K: f32 = 10.0;

/// Fewer words than this are usually names or codes, which word search already handles best.
const SEMANTIC_MIN_WORDS: usize = 3;

/// Automatic fusion needs at least this share of documents embedded (percent).
const SEMANTIC_MIN_PROGRESS: u8 = 95;

/// Largest result count a vector-only query returns (matches the total-hits cap).
const MAX_VECTOR_RESULTS: usize = 10000;

pub(super) struct VectorRequest {
    text: String,
    field: Option<String>,
}

impl ShardManager {
    /// `{"vector": ...}`: nearest documents by meaning only, no word matching.
    pub(super) async fn search_vectors_only(
        &self,
        command: &SearchCommand,
        request: VectorRequest,
        fetch: usize,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<SearchDocumentHit>, TotalHits), CorelamoError> {
        if command.sort.is_some() {
            return Err(CorelamoError::InvalidData(
                "vector queries do not support sort yet".into(),
            ));
        }
        let policy = self.policy.read().clone();
        let filters = compile_filters(&self.analyzer_set.read(), command, &policy)?;
        let names: Option<Vec<String>> = match request.field {
            Some(field) => Some(vec![field]),
            None => command.search_fields.clone(),
        };
        let xpaths = vector_xpaths(&policy, names.as_deref());
        if xpaths.is_empty() {
            return Err(CorelamoError::InvalidData(
                "no vector field to search: mark a text field with \"$vector\": true".into(),
            ));
        }

        let k = fetch.min(MAX_VECTOR_RESULTS);
        //stupid but so that this works too insetead of passing filters
        let empty_groups = Arc::new(Vec::<QueryGroup>::new());
        let empty_plans = Arc::new(Vec::<RankPlan>::new());
        let (_, prepared_shards) = self
            .collect_statistics_once(&empty_groups, &empty_plans, filters, None, None)
            .await?;
        let prepared_shards: Vec<Arc<PreparedShardSearch>> =
            prepared_shards.into_iter().map(Arc::new).collect();
        let hits = self
            .spawn_vector_search(request.text, xpaths, k, prepared_shards)
            .await
            .map_err(|e| CorelamoError::Internal(format!("vector search task panicked: {e}")))?
            .ok_or_else(|| {
                CorelamoError::Internal(
                    "vector search unavailable: the embedding model could not be loaded".into(),
                )
            })?;

        // one source: more exist if the vector search filled what it was asked for, or
        // returned more than this page needs
        let more = hits.len() >= k || hits.len() > fetch;

        let just_hits: Vec<SearchHit> = hits
            .into_iter()
            .map(|hit| SearchHit {
                doc_id: hit.doc_id,
                matched_terms: 0,
                weight_sum: 0,
                distance_factor: 1.0,
                score: hit.score,
                tier: 0,
                ..SearchHit::default()
            })
            .collect();
        let total_hits = just_hits.len();
        let (hits, total) = self
            .resolve_page(
                just_hits,
                offset,
                limit,
                total_hits,
                more,
                command,
                policy,
                None,
                Arc::new(Vec::new()),
                &[],
                None,
                Arc::new(Vec::new()),
            )
            .await?;
        Ok((hits, total))
    }

    /// The vector fields to search for this request, or None when fusion does not apply.
    ///
    ///
    /// VECTOR PRIKOLI
    pub(super) fn semantic_fields(
        &self,
        query_value: &OwnedValue,
        command: &SearchCommand,
        policy: &IndexPolicy,
        strict_sort: bool,
    ) -> Option<(String, Vec<XPathId>)> {
        let OwnedValue::String(text) = query_value else {
            return None;
        };
        if text.trim().is_empty() {
            return None;
        }
        // a strict sort ignores relevance, so vector ranks could not change the order
        if command.semantic == Some(false) || strict_sort {
            return None;
        }
        if command.semantic.is_none() {
            if text.split_whitespace().count() < SEMANTIC_MIN_WORDS {
                return None;
            }
            // partly embedded databases would favour documents that happen to have vectors
            let embedding = self.db_stats.snapshot().background.embedding;
            let ready = match embedding.status {
                EmbeddingStatus::Complete => true,
                EmbeddingStatus::Embedding
                | EmbeddingStatus::Waiting
                | EmbeddingStatus::Failing => embedding.progress >= SEMANTIC_MIN_PROGRESS,
                EmbeddingStatus::Disabled => false,
            };
            if !ready {
                return None;
            }
        }
        let xpaths = vector_xpaths(policy, command.search_fields.as_deref());
        (!xpaths.is_empty()).then(|| (text.clone(), xpaths))
    }

    /// Embeds the query once and searches every shard and field in parallel.
    /// Resolves to None when the model or any step is unavailable.
    pub(super) fn spawn_vector_search(
        &self,
        text: String,
        xpaths: Vec<XPathId>,
        k: usize,
        prepared_shards: Vec<Arc<PreparedShardSearch>>,
    ) -> tokio::task::JoinHandle<Option<Vec<VectorHit>>> {
        let models = Arc::clone(&self.models);
        let shards = self.shards.clone();
        tokio::spawn(async move {
            let query = tokio::task::spawn_blocking(move || {
                let embedder = models.default_embedder().ok()?;
                embedder.embed_query(&text).ok()
            })
            .await
            .ok()
            .flatten()?;

            let query = Arc::new(query);
            let xpaths = Arc::new(xpaths);
            let mut running = JoinSet::new();
            for (shard, prepared) in shards.into_iter().zip(prepared_shards) {
                let (query, xpaths) = (Arc::clone(&query), Arc::clone(&xpaths));
                running.spawn_blocking(move || shard.vector_search(&xpaths, &query, k, &prepared));
            }

            let mut lists = Vec::new();
            while let Some(result) = running.join_next().await {
                if let Ok(Ok(hits)) = result {
                    lists.push(hits);
                }
            }
            Some(merge_hits(lists, k))
        })
    }
}

/// A query that is only `{"vector": "text"}` or `{"vector": {"text": "...", "field": "..."}}`.
pub(super) fn vector_request(query: &OwnedValue) -> Result<Option<VectorRequest>, CorelamoError> {
    let OwnedValue::Object(obj) = query else {
        return Ok(None);
    };
    let Some(node) = obj.get("vector") else {
        return Ok(None);
    };
    if obj.len() != 1 {
        return Err(CorelamoError::InvalidData(
            "\"vector\" cannot be combined with other operators at the same level".into(),
        ));
    }
    let (text, field) = match node {
        OwnedValue::String(text) => (text.clone(), None),
        OwnedValue::Object(inner) => {
            let text = match inner.get("text") {
                Some(OwnedValue::String(text)) => text.clone(),
                _ => {
                    return Err(CorelamoError::InvalidData(
                        "\"vector\" object needs a \"text\" string".into(),
                    ));
                }
            };
            let field = match inner.get("field") {
                None => None,
                Some(OwnedValue::String(field)) => Some(field.clone()),
                Some(_) => {
                    return Err(CorelamoError::InvalidData(
                        "\"vector.field\" must be a string".into(),
                    ));
                }
            };
            (text, field)
        }
        _ => {
            return Err(CorelamoError::InvalidData(
                "\"vector\" must be a string or {\"text\": ..., \"field\": ...}".into(),
            ));
        }
    };
    if text.trim().is_empty() {
        return Err(CorelamoError::InvalidData(
            "\"vector\" text is empty".into(),
        ));
    }
    Ok(Some(VectorRequest { text, field }))
}

/// Vector fields of the policy, limited to `names` when given (full path or field name).
fn vector_xpaths(policy: &IndexPolicy, names: Option<&[String]>) -> Vec<XPathId> {
    policy
        .vector_fields()
        .into_iter()
        .filter(|field| {
            names.is_none_or(|names| {
                names
                    .iter()
                    .any(|name| *name == field.full_path || *name == field.name)
            })
        })
        .map(|field| field.xpath(policy))
        .collect()
}

//VECTOR
/// Semantic fusion that keeps what the query names first: hits from the name and exact tiers
/// (tiers below `named_limit`) stay on top in their order; the others are fused with the
/// vector hits by reciprocal rank and follow. Fusing everything would let a document that is
/// only close in meaning (ranked well by both lists) pass the one whose title is the query.
/// `add_vector_only`: also add documents only the vector side found (not for sorted searches,
/// whose hits need sort keys). `items` must be sorted by `rank_order`.
pub(super) fn fuse_keeping_named(
    mut items: Vec<(SearchHit, Vec<Option<NumericValue>>)>,
    vectors: &[VectorHit],
    named_limit: u8,
    add_vector_only: bool,
) -> Vec<(SearchHit, Vec<Option<NumericValue>>)> {
    let named = items.partition_point(|(hit, _)| hit.tier < named_limit);
    let rest = items.split_off(named);
    let kept: HashSet<DocId> = items.iter().map(|(hit, _)| hit.doc_id).collect();
    let vectors: Vec<VectorHit> = vectors
        .iter()
        .filter(|hit| !kept.contains(&hit.doc_id))
        .copied()
        .collect();
    items.extend(
        fuse_rrf(rest, &vectors, add_vector_only)
            .into_iter()
            .map(|(mut hit, keys)| {
                // after every kept hit, whatever later step orders by tier
                hit.tier = named_limit;
                hit.level = 0;
                (hit, keys)
            }),
    );
    items
}

/// Reciprocal Rank Fusion of the word ranking and the vector ranking: every document scores
/// Σ 1 / (`RRF_K` + rank) over the lists it appears in. It only uses ranks, so BM25 and cosine
/// scores never need to be on the same scale. `add_vector_only` adds documents only the vector
/// side found (they carry no sort keys, so sorted searches pass false). Fused scores are
/// scaled so the best is 1.0, the scale blended sorting expects; all hits share tier 0.
fn fuse_rrf(
    words: Vec<(SearchHit, Vec<Option<NumericValue>>)>,
    vectors: &[VectorHit],
    add_vector_only: bool,
) -> Vec<(SearchHit, Vec<Option<NumericValue>>)> {
    let contribution = |rank: usize| 1.0 / (RRF_K + (rank as f32) + 1.0);
    let mut fused: HashMap<DocId, (SearchHit, Vec<Option<NumericValue>>, f32)> =
        HashMap::with_capacity(words.len() + vectors.len());

    for (rank, (hit, keys)) in words.into_iter().enumerate() {
        fused.insert(hit.doc_id, (hit, keys, contribution(rank)));
    }
    for (rank, hit) in vectors.iter().enumerate() {
        if let Some(entry) = fused.get_mut(&hit.doc_id) {
            entry.2 += contribution(rank);
        } else if add_vector_only {
            let vector_hit = SearchHit {
                doc_id: hit.doc_id,
                matched_terms: 0,
                weight_sum: 0,
                distance_factor: 1.0,
                score: 0.0,
                tier: 0,
                ..SearchHit::default()
            };
            fused.insert(hit.doc_id, (vector_hit, Vec::new(), contribution(rank)));
        }
    }

    let best = fused
        .values()
        .map(|(_, _, score)| *score)
        .fold(0.0f32, f32::max);
    let mut out: Vec<(SearchHit, Vec<Option<NumericValue>>)> = fused
        .into_values()
        .map(|(mut hit, keys, score)| {
            hit.score = if best > 0.0 { score / best } else { 0.0 };
            hit.tier = 0;
            hit.level = 0;
            (hit, keys)
        })
        .collect();
    out.sort_unstable_by(|(a, _), (b, _)| {
        b.score.total_cmp(&a.score).then(a.doc_id.cmp(&b.doc_id))
    });
    out
}
