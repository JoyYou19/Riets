//! Turning ranked hits into the documents of the page, with highlights.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use ahash::{HashMap, HashMapExt};
use core_index::analyzer::Analyzer;
use core_index::analyzer::text_analyzer::AnalyzerSet;
use core_index::document::IndexPolicy;
use core_index::document::policy::FieldKind;
use core_index::types::{DocId, XPathId, shard_of};
use core_protocol::command_response_definitions::{
    HighlightFieldOptions, SearchCommand, TotalHits,
};
use core_protocol::errors::CorelamoError;
use core_query::highlight::{
    field_texts, highlight_field, highlight_field_array, highlight_field_row_keyed,
    highlight_field_row_keyed_flattened,
};
use core_query::planner::RankPlan;
use core_query::resolver::{QueryGroup, field_analyzer};
use core_query::{CorpusStats, MatchedTerm, SearchHit};
use core_storage::search_database::SearchDocumentHit;
use indexmap::IndexMap;
use tokio::task::JoinSet;

use crate::shard_worker::PreparedShardSearch;

use crate::shard_manager::ShardManager;

#[derive(Clone)]
struct FieldHighlight {
    xpath: XPathId,
    full_path: String,
    analyzer: Analyzer,
    opts: HighlightFieldOptions,
    flattened: bool,
    row_keyed: bool,
}

#[derive(Clone)]
pub(super) struct HighlightSpec {
    explicit: Vec<FieldHighlight>,
    auto: Option<Vec<FieldHighlight>>,
}

impl ShardManager {
    //loads the requested page of ranked hits as documents, with highlights when asked.
    pub(super) async fn resolve_page(
        &self,
        just_hits: Vec<SearchHit>,
        offset: usize,
        limit: usize,
        total_hits: usize,
        more: bool,
        command: &SearchCommand,
        policy: Arc<IndexPolicy>,
        highlight: Option<HighlightSpec>,
        groups: Arc<Vec<QueryGroup>>,
        prepared: &[Arc<PreparedShardSearch>],
        corpus: Option<Arc<CorpusStats>>,
        plans: Arc<Vec<RankPlan>>,
    ) -> Result<(Vec<SearchDocumentHit>, TotalHits), CorelamoError> {
        if offset >= just_hits.len() {
            // past the last hit: nothing to show, but the query still matched what it matched
            return Ok((
                Vec::new(),
                TotalHits {
                    value: total_hits,
                    more,
                },
            ));
        }

        //for the resolve hit to save position
        let page: Vec<(usize, SearchHit)> = just_hits
            .into_iter()
            .skip(offset)
            .take(limit)
            .enumerate()
            .collect();

        let page_len = page.len();

        let mut by_shard: HashMap<usize, Vec<(usize, SearchHit)>> = HashMap::new();
        for (pos, hit) in page {
            by_shard
                .entry(shard_of(hit.doc_id).0 as usize)
                .or_default()
                .push((pos, hit));
        }

        //recover matched spans only when the caller asked to highlight
        let want_matches = highlight.is_some();

        //sorted hits -> full documents + matched spans for pretty results :)
        let mut set = JoinSet::new();
        for (idx, hits) in by_shard {
            let handle = self.shards[idx].clone();
            let return_fields = command.return_fields.clone();
            let policy = policy.clone();
            let groups = Arc::clone(&groups);
            let prepared = prepared.get(idx).cloned();
            let corpus = corpus.as_ref().map(Arc::clone);
            let positions: Vec<usize> = hits.iter().map(|(pos, _)| *pos).collect();
            let bare_hits: Vec<SearchHit> = hits.into_iter().map(|(_, h)| h).collect();
            let plans = Arc::clone(&plans);
            set.spawn(async move {
                let hit_count = bare_hits.len();

                let matching = match (want_matches, prepared, corpus) {
                    (true, Some(prep), Some(corp)) => {
                        let handle = handle.clone();
                        let hits = bare_hits.clone();
                        Some(tokio::task::spawn_blocking(move || {
                            handle.matched_terms_for(&hits, groups.as_slice(), &plans, &prep, &corp)
                        }))
                    }
                    _ => None,
                };
                let resolved = handle
                    .resolve_hits_direct(bare_hits, return_fields, Arc::clone(&policy))
                    .await;
                let matched = match matching {
                    Some(task) => task.await.map_err(|je| {
                        CorelamoError::Internal(format!("highlight matching panicked: {je}"))
                    }),
                    None => Ok(vec![Vec::new(); hit_count]),
                };
                (positions, resolved, matched)
            });
        }

        //join results
        let mut resolved: Vec<Option<SearchDocumentHit>> = vec![None; page_len];
        let mut matched_by_doc: HashMap<DocId, Vec<MatchedTerm>> = HashMap::new();
        let mut first_err = None;
        while let Some(res) = set.join_next().await {
            match res {
                Ok((positions, Ok(hits), Ok(matched))) => {
                    for (pos, (hit, m)) in positions.into_iter().zip(hits.into_iter().zip(matched))
                    {
                        if let Some(h) = hit {
                            matched_by_doc.insert(h.internal_id, m);
                            resolved[pos] = Some(h);
                        }
                    }
                }
                Ok((_, Err(e), _)) if first_err.is_none() => {
                    first_err = Some(e);
                }
                Err(je) if first_err.is_none() => {
                    first_err = Some(CorelamoError::Internal(format!(
                        "shard resolve panicked: {je}"
                    )));
                }
                _ => {}
            }
        }
        if let Some(e) = first_err {
            return Err(e);
        }

        //populate highlights from the matched spans
        if let Some(spec) = &highlight {
            let spec = spec.clone();
            let matched_by_doc = matched_by_doc;
            resolved = tokio::task::spawn_blocking(move || {
                for slot in &mut resolved {
                    let Some(hit) = slot else {
                        continue;
                    };
                    let matched = matched_by_doc
                        .get(&hit.internal_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let mut highlights: IndexMap<String, Vec<String>> = IndexMap::new();
                    if !matched.is_empty() {
                        // explicit fields first, then auto fields ranked by this
                        // document's best match weight (descending)
                        let mut ordered: Vec<&FieldHighlight> = spec.explicit.iter().collect();
                        if let Some(auto) = &spec.auto {
                            let mut ranked: Vec<(f32, &FieldHighlight)> = auto
                                .iter()
                                .map(|f| {
                                    let best = matched
                                        .iter()
                                        .filter(|m| m.xpath == f.xpath)
                                        .map(|m| m.weight)
                                        .fold(0.0f32, f32::max);
                                    (best, f)
                                })
                                .collect();
                            ranked.sort_unstable_by(|a, b| {
                                b.0.total_cmp(&a.0).then(a.1.full_path.cmp(&b.1.full_path))
                            });
                            ordered.extend(ranked.into_iter().map(|(_, f)| f));
                        }
                        let value = match &hit.full_doc {
                            Some(full) => Cow::Borrowed(full),
                            None => match hit.doc.value() {
                                Ok(v) => v,
                                Err(_) => {
                                    continue;
                                }
                            },
                        };
                        for f in ordered {
                            let field_matches: Vec<&MatchedTerm> =
                                matched.iter().filter(|m| m.xpath == f.xpath).collect();
                            if field_matches.is_empty() {
                                continue;
                            }
                            let frags = if f.flattened && f.row_keyed {
                                highlight_field_row_keyed_flattened(
                                    &value,
                                    &f.full_path,
                                    &f.analyzer,
                                    &field_matches,
                                    &f.opts,
                                )
                            } else if f.flattened {
                                let texts = field_texts(&value, &f.full_path);
                                highlight_field_array(&texts, &f.analyzer, &field_matches, &f.opts)
                            } else if f.row_keyed {
                                highlight_field_row_keyed(
                                    &value,
                                    &f.full_path,
                                    &f.analyzer,
                                    &field_matches,
                                    &f.opts,
                                )
                            } else {
                                let mut out = Vec::new();
                                for text in field_texts(&value, &f.full_path) {
                                    out.extend(highlight_field(
                                        &text,
                                        &f.analyzer,
                                        &field_matches,
                                        &f.opts,
                                    ));
                                }
                                out
                            };
                            if !frags.is_empty() {
                                highlights
                                    .entry(f.full_path.clone())
                                    .or_default()
                                    .extend(frags);
                            }
                        }
                    }
                    hit.highlights = highlights;
                }
                resolved
            })
            .await
            .map_err(|e| CorelamoError::Internal(format!("highlight task panicked: {e}")))?;
        }

        let resolved: Vec<SearchDocumentHit> = resolved.into_iter().flatten().collect();

        let total = TotalHits {
            value: total_hits,
            more,
        };
        Ok((resolved, total))
    }
}

pub(super) fn highlight_request(
    command: &SearchCommand,
    policy: &IndexPolicy,
    analyzers: &AnalyzerSet,
    searched: &HashSet<XPathId>,
) -> Result<Option<HighlightSpec>, CorelamoError> {
    let Some(cmd) = &command.highlight else {
        return Ok(None);
    };

    let star = cmd.fields.get("*");
    let auto_opts = cmd.fields.get("$auto");

    let mut explicit: Vec<FieldHighlight> = Vec::new();
    let mut seen: HashSet<XPathId> = HashSet::new();

    for (name, opts) in &cmd.fields {
        if name == "*" || name == "$auto" {
            continue;
        }
        let field = policy
            .field_by_path(name)
            .ok_or_else(|| CorelamoError::PathNotIndexed(name.clone()))?;
        if field.kind != FieldKind::Text {
            return Err(CorelamoError::InvalidData(format!(
                "cannot highlight '{name}': only text fields support highlighting"
            )));
        }
        let xpath = field.xpath(policy);
        if !searched.contains(&xpath) {
            return Err(CorelamoError::InvalidData(format!(
                "cannot highlight '{name}': it is not a searched field"
            )));
        }
        if seen.insert(xpath) {
            explicit.push(FieldHighlight {
                xpath,
                full_path: field.full_path.clone(),
                analyzer: field_analyzer(field, analyzers).clone(),
                opts: opts.clone(),
                flattened: field.repeated,
                row_keyed: field.row_keyed,
            });
        }
    }

    // remaining searched text fields, defaulted by "$auto" (preferred) or "*"
    let default_opts = auto_opts.or(star);
    let mut rest: Vec<FieldHighlight> = Vec::new();
    if let Some(default_opts) = default_opts {
        for field in policy.indexed_fields() {
            let xpath = field.xpath(policy);
            if !searched.contains(&xpath) || field.kind != FieldKind::Text {
                continue;
            }
            if !seen.insert(xpath) {
                continue;
            }
            rest.push(FieldHighlight {
                xpath,
                full_path: field.full_path.clone(),
                analyzer: field_analyzer(field, analyzers).clone(),
                opts: default_opts.clone(),
                flattened: field.repeated,
                row_keyed: field.row_keyed,
            });
        }
    }

    let auto = if auto_opts.is_some() {
        Some(rest)
    } else {
        explicit.extend(rest);
        None
    };

    Ok(Some(HighlightSpec { explicit, auto }))
}
