//! `boost` in a search: merges the word ranking with each boost's ranking by reciprocal rank.

use std::collections::HashMap as StdHashMap;
use std::sync::Arc;

use ahash::HashMap;
use core_index::numeric_values::NumericValue;
use core_index::types::DocId;
use core_protocol::command_response_definitions::BoostSpec;
use core_protocol::errors::CorelamoError;
use core_query::SearchHit;
use core_query::resolver::FieldQuery;
use roaring::RoaringTreemap;

use crate::aggregation::docs_or_all;
use crate::shard_manager::ShardManager;
use crate::shard_worker::PreparedShardSearch;

use super::vector::RRF_K;

/// A boost after the request is read, before the shards are asked.
pub(super) enum PlannedBoostSource {
    Where(Arc<StdHashMap<String, FieldQuery>>),
    /// graph rank per document: 0 = nearest
    Graph(Arc<HashMap<DocId, usize>>),
}

pub(super) struct PlannedBoost {
    pub(super) source: PlannedBoostSource,
    pub(super) weight: f32,
}

/// A boost ready to score hits.
pub(super) enum BoostRanks {
    Graph(Arc<HashMap<DocId, usize>>),
    /// every matching document ranks first
    Matching(RoaringTreemap),
}

pub(super) struct ResolvedBoost {
    ranks: BoostRanks,
    weight: f32,
}

impl ResolvedBoost {
    fn rank_of(&self, doc_id: DocId) -> Option<usize> {
        match &self.ranks {
            BoostRanks::Graph(ranks) => ranks.get(&doc_id).copied(),
            BoostRanks::Matching(matching) => matching.contains(doc_id).then_some(0),
        }
    }
}

impl ShardManager {
    /// Reads the boosts: `where` filters resolved now, graph walks run now (before ranking).
    pub(super) async fn plan_boosts(
        &self,
        boosts: Option<&[BoostSpec]>,
    ) -> Result<Vec<PlannedBoost>, CorelamoError> {
        let Some(boosts) = boosts else {
            return Ok(Vec::new());
        };
        let mut planned = Vec::with_capacity(boosts.len());
        for boost in boosts {
            let source = match (&boost.where_filters, &boost.graph) {
                (Some(where_filters), _) => {
                    let policy = self.policy.read().clone();
                    let filters = core_query::resolver::resolve_filters(
                        where_filters,
                        &self.analyzer_set.read(),
                        &policy,
                        true,
                    )?;
                    PlannedBoostSource::Where(Arc::new(filters))
                }
                (None, Some(graph_walk)) => {
                    PlannedBoostSource::Graph(Arc::new(self.graph_boost_ranks(graph_walk).await?))
                }
                (None, None) => continue, // check_all rejects this before
            };
            planned.push(PlannedBoost {
                source,
                weight: boost.weight(),
            });
        }
        Ok(planned)
    }

    /// `where` boosts read their matching documents from the same snapshots the search ranks.
    pub(super) async fn resolve_boosts(
        &self,
        planned: &[PlannedBoost],
        prepared_shards: &[Arc<PreparedShardSearch>],
    ) -> Result<Vec<ResolvedBoost>, CorelamoError> {
        let mut resolved = Vec::with_capacity(planned.len());
        for boost in planned {
            let ranks = match &boost.source {
                PlannedBoostSource::Graph(ranks) => BoostRanks::Graph(Arc::clone(ranks)),
                PlannedBoostSource::Where(filters) => {
                    let (filters, shards, prepared_shards) = (
                        Arc::clone(filters),
                        self.shards.clone(),
                        prepared_shards.to_vec(),
                    );
                    let matching = tokio::task::spawn_blocking(move || {
                        // DocIds carry their shard, so one set holds every shard's matches
                        let mut matching = RoaringTreemap::new();
                        for (shard, prepared) in shards.iter().zip(&prepared_shards) {
                            matching |= docs_or_all(
                                &prepared.snapshot,
                                shard.query_analyzer(),
                                Some(&filters),
                            );
                        }
                        matching
                    })
                    .await
                    .map_err(|error| {
                        CorelamoError::Internal(format!("boost filter panicked: {error}"))
                    })?;
                    BoostRanks::Matching(matching)
                }
            };
            resolved.push(ResolvedBoost {
                ranks,
                weight: boost.weight,
            });
        }
        Ok(resolved)
    }
}

/// Every hit scores 1/(K + word rank + 1), plus weight × 1/(K + rank + 1) for each boost it
/// is in. Only hits the text search found are kept.
pub(super) fn apply_boosts(
    items: Vec<(SearchHit, Vec<Option<NumericValue>>)>,
    boosts: &[ResolvedBoost],
) -> Vec<(SearchHit, Vec<Option<NumericValue>>)> {
    let contribution = |rank: usize| 1.0 / (RRF_K + (rank as f32) + 1.0);
    let mut fused: Vec<(SearchHit, Vec<Option<NumericValue>>, f32)> = items
        .into_iter()
        .enumerate()
        .map(|(word_rank, (hit, keys))| {
            let boost_part: f32 = boosts
                .iter()
                .filter_map(|boost| {
                    boost
                        .rank_of(hit.doc_id)
                        .map(|rank| boost.weight * contribution(rank))
                })
                .sum();
            (hit, keys, contribution(word_rank) + boost_part)
        })
        .collect();
    let best = fused
        .iter()
        .map(|(_, _, score)| *score)
        .fold(0.0f32, f32::max);
    fused.sort_unstable_by(|(left, _, left_score), (right, _, right_score)| {
        right_score
            .total_cmp(left_score)
            .then(left.doc_id.cmp(&right.doc_id))
    });
    fused
        .into_iter()
        .map(|(mut hit, keys, score)| {
            hit.score = if best > 0.0 { score / best } else { 0.0 };
            hit.tier = 0;
            hit.level = 0;
            (hit, keys)
        })
        .collect()
}
