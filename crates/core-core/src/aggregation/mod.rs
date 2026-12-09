use ahash::{HashMap, HashMapExt};
use core_index::{
    analyzer::Analyzer,
    lsm::IndexSnapshot,
    search::{SearchIndex, SearchStats},
};
use core_protocol::command_response_definitions::AggregateResponse;
use core_query::QueryExecutor;
use roaring::RoaringTreemap;

use plan::Filters;

pub use bucket_setup::{Dimensions, dimension_part};
pub use edge_projection::EdgeProjection;
pub use group_scan::{FactPart, fact_part};
pub use plan::AggregatePlan;

use crate::aggregation::{measure_totals::MeasureTotals, plan::PlannedLevel};

pub mod bucket_setup;
pub mod calendar;
pub mod edge_projection;
pub mod group_scan;
pub mod measure_totals;
pub mod plan;
type Key = Vec<Option<String>>;
pub fn finish(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    parts: Vec<FactPart>,
) -> AggregateResponse {
    let mut totals_by_group: HashMap<u64, MeasureTotals> = HashMap::new();
    let mut total = MeasureTotals::default();
    let mut documents_per_label: Vec<Vec<u64>> = Vec::new();
    for part in parts {
        for (group_code, group_totals) in part.groups {
            totals_by_group.entry(group_code).or_default().merge(group_totals);
        }
        total.merge(part.total);
        if documents_per_label.is_empty() {
            documents_per_label = part.documents_per_label;
        } else {
            for (merged_counts, part_counts) in documents_per_label.iter_mut().zip(part.documents_per_label) {
                for (merged_count, part_count) in merged_counts.iter_mut().zip(part_counts) {
                    *merged_count += part_count;
                }
            }
        }
    }

    // per terms level: rank of each label by exact count (0 = biggest), None = not kept
    let rank_per_level: Vec<Option<Vec<Option<u32>>>> = plan
        .groups
        .iter()
        .zip(&documents_per_label)
        .enumerate()
        .map(|(level, (planned_level, counts))| {
            let PlannedLevel::Terms { size, .. } = planned_level else { return None };
            let mut label_numbers: Vec<u32> = (1..u32::try_from(counts.len()).unwrap_or(0)).collect();
            label_numbers.sort_unstable_by(|&left, &right| {
                counts[right as usize].cmp(&counts[left as usize]).then_with(|| {
                    dimensions.label_text(level, left).cmp(&dimensions.label_text(level, right))
                })
            });
            let mut rank_of_label = vec![None; counts.len()];
            for (rank, &label_number) in label_numbers.iter().take(*size).enumerate() {
                rank_of_label[label_number as usize] = u32::try_from(rank).ok();
            }
            Some(rank_of_label)
        })
        .collect();

    let mut sorted_groups: Vec<(u64, MeasureTotals)> = totals_by_group
        .into_iter()
        .filter(|(group_code, _)| {
            rank_per_level.iter().enumerate().all(|(level, ranks)| {
                let Some(ranks) = ranks else { return true };
                let label_number = dimensions.label_number(*group_code, level);
                label_number == 0 || ranks.get(label_number as usize).copied().flatten().is_some()
            })
        })
        .collect();
    sorted_groups.sort_by_cached_key(|(group_code, _)| {
        let mut key = dimensions.sort_key(*group_code);
        // terms levels sort by exact count rank instead of label number
        for (level, ranks) in rank_per_level.iter().enumerate() {
            if let (Some(ranks), Some(level_key)) = (ranks, key.get_mut(level)) {
                let label_number = dimensions.label_number(*group_code, level);
                level_key.1 = ranks.get(label_number as usize).copied().flatten().unwrap_or(u32::MAX);
            }
        }
        key
    });
    AggregateResponse {
        group_by: plan.group_by.clone(),
        measures: plan.names.clone(),
        groups: sorted_groups
            .into_iter()
            .map(|(group_code, group_totals)| {
                (dimensions.decode(group_code), group_totals.finish(plan))
            })
            .collect(),
        total: total.finish(plan),
    }
}

/// Documents passing `filters`, or every live document when there are no filters.
pub(crate) fn docs_or_all(
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
    filters: Option<&Filters>,
) -> RoaringTreemap {
    filters
        .and_then(|filters| QueryExecutor::new(snapshot, analyzer).filter_doc_ids(filters))
        .or_else(|| snapshot.live_doc_ids())
        .unwrap_or_else(|| {
            snapshot.doc_range().map_or_else(
                RoaringTreemap::new,
                |(first_document, last_document)| {
                    (first_document..=last_document)
                        .filter(|document| !snapshot.is_deleted(*document))
                        .collect()
                },
            )
        })
}
