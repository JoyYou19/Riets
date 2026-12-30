//! Turns the evidence the cascade collects into the final order. Every hit, whichever tier or
//! candidate source found it and whichever analyzer group scored it, gets its score here, once:
//!
//! ```text
//! score = base × coverage^COVERAGE_POWER × (1 + DENSITY_BOOST × density) × (1 + NAME_BONUS × name_share)
//! ```
//!
//! Coverage is skipped for documents a name field ties to the query: their name is the evidence.

use std::collections::{HashMap, hash_map::Entry};

use core_index::types::DocId;
use core_timing::timed;

use crate::{
    score_limits::FieldMatch, search_hit::{SearchHit, rank_order},
};

/// Coverage is raised to this power: 0 ignores it; 4 made partial matches nearly worthless.
pub const COVERAGE_POWER: f32 = 2.1;
/// Share of the query's weight a document needs to enter the ranked pool, when the plan allows
/// partial matches.
pub const MIN_COVERAGE: f32 = 0.7;
/// Candidates the ranked pool keeps before the final scoring.
pub const POOL_SIZE: usize = 500;
/// Candidates the "any word" source keeps, so pages holding more words survive to be scored.
pub const ANY_POOL_SIZE: usize = 300;
/// Clauses tracked in `SearchHit::mask`, one bit each; longer queries are scored without
/// coverage.
pub const MAX_CLAUSES: usize = 64;

/// The hits one analyzer group's cascade found, with the weight (idf) of each query clause their
/// masks refer to. Empty weights: the group measured no coverage.
#[derive(Debug, Clone, Default)]
pub struct RankedGroup {
    pub hits: Vec<SearchHit>,
    pub clause_weights: Vec<f32>,
    pub fields: Option<HashMap<DocId, Vec<FieldMatch>>>,
}


/// Every hit once, scored, best first. A document's score is the sum of its field scores, each
/// held under the field's `max`. Every field belongs to one group, so the groups add up.
///
/// A query without clauses to weigh (a structured one, a lone prefix) is scored by its BM25.
#[timed(search)]
pub fn finalize(groups: Vec<RankedGroup>, k: usize) -> Vec<SearchHit> {
    if k == 0 {
        return Vec::new();
    }
    let limited = groups.iter().all(|group| group.fields.is_some());
    // The groups measure a clause in different fields. When they split the query the same way
    // they share one weight per clause: the lowest of the groups that know the clause.
    let clause_count = groups.first().map_or(0, |group| group.clause_weights.len());
    let shared: Option<Vec<f32>> = groups
        .iter()
        .all(|group| group.clause_weights.len() == clause_count)
        .then(|| {
            (0..clause_count)
                .map(|index| {
                    groups
                        .iter()
                        .filter_map(|group| group.clause_weights.get(index).copied())
                        .filter(|weight| *weight > 0.0)
                        .reduce(f32::min)
                        .unwrap_or(0.0)
                })
                .collect()
        });

    let mut merged: HashMap<DocId, SearchHit> = HashMap::new();
    for group in groups {
        let weights = shared.as_deref().unwrap_or(&group.clause_weights);
        let fields = group.fields.unwrap_or_default();
        for mut hit in group.hits {
            hit.score = if limited {
                fields.get(&hit.doc_id).map_or(0.0, |fields| {
                    fields.iter().map(|field| field.score(weights)).sum()
                })
            } else {
                hit.base
            };
            match merged.entry(hit.doc_id) {
                Entry::Occupied(mut slot) => {
                    let known = slot.get_mut();
                    if (hit.tier, hit.level) < (known.tier, known.level) {
                        known.tier = hit.tier;
                        known.level = hit.level;
                    }
                    known.score += hit.score;
                    known.base += hit.base;
                    known.mask |= hit.mask;
                    known.matched_terms = known.matched_terms.max(hit.matched_terms);
                    known.distance_factor = known.distance_factor.max(hit.distance_factor);
                    known.name_share = known.name_share.max(hit.name_share);
                    known.weight_sum = known.weight_sum.saturating_add(hit.weight_sum);
                }
                Entry::Vacant(slot) => {
                    slot.insert(hit);
                }
            }
        }
    }
    let mut hits: Vec<SearchHit> = merged.into_values().collect();
    hits.sort_unstable_by(rank_order);
    hits.truncate(k);
    hits
}
