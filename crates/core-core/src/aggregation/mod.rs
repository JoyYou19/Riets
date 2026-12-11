use ahash::{HashMap, HashMapExt, HashSet};
use core_index::{
    analyzer::Analyzer,
    lsm::IndexSnapshot,
    search::{SearchIndex, SearchStats},
};
use core_protocol::{
    command_response_definitions::{AggregateResponse, MeasureValue, SortDirection},
    errors::CorelamoError,
};
use core_query::QueryExecutor;
use roaring::RoaringTreemap;

use plan::Filters;

pub use bucket_setup::{Dimensions, dimension_part};
pub use edge_projection::EdgeProjection;
pub use group_scan::{FactPart, fact_part};
pub use plan::AggregatePlan;

use crate::aggregation::{
    measure_totals::MeasureTotals,
    plan::{LevelOrder, PlannedLevel},
};
pub mod bucket_setup;
pub mod calculate;
pub mod calendar;
pub mod edge_projection;
pub mod group_scan;
pub mod measure_totals;
pub mod plan;
type Key = Vec<Option<String>>;
const MAX_GROUPS: usize = 10_000;
const MAX_DISTINCT_VALUES: usize = 1_000_000;
pub fn finish(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    parts: Vec<FactPart>,
) -> Result<AggregateResponse, CorelamoError> {
    let mut totals_by_group: HashMap<u64, MeasureTotals> = HashMap::new();
    let mut subtotals_by_depth: Vec<HashMap<u64, MeasureTotals>> = Vec::new();
    let mut total = MeasureTotals::default();
    let mut documents_per_label: Vec<Vec<u64>> = Vec::new();
    for part in parts {
        for (group_code, group_totals) in part.groups {
            totals_by_group
                .entry(group_code)
                .or_default()
                .merge(group_totals);
        }
        total.merge(part.total);
        if documents_per_label.is_empty() {
            documents_per_label = part.documents_per_label;
        } else {
            for (merged_counts, part_counts) in
                documents_per_label.iter_mut().zip(part.documents_per_label)
            {
                for (merged_count, part_count) in merged_counts.iter_mut().zip(part_counts) {
                    *merged_count += part_count;
                }
            }
        }
        subtotals_by_depth.resize_with(
            part.subtotals.len().max(subtotals_by_depth.len()),
            HashMap::new,
        );
        for (merged_subtotals, part_subtotals) in subtotals_by_depth.iter_mut().zip(part.subtotals)
        {
            for (parent_code, parent_totals) in part_subtotals {
                merged_subtotals
                    .entry(parent_code)
                    .or_default()
                    .merge(parent_totals);
            }
        }
    }

    // per terms / edges level: the rank of each label (0 = first), None = not kept
    let rank_per_level: Vec<Option<Vec<Option<u32>>>> = plan
        .groups
        .iter()
        .enumerate()
        .map(|(level, planned_level)| {
            let (order, size, min_count) = match planned_level {
                PlannedLevel::Terms {
                    order,
                    size,
                    min_count,
                    ..
                } => (*order, *size, *min_count),
                PlannedLevel::Edges {
                    order, min_count, ..
                } => (*order, usize::MAX, *min_count),
                _ => return None,
            };
            let counts = documents_per_label.get(level)?;
            // labels with documents; label 0 (blank) is never ranked, it always comes last
            let mut label_numbers: Vec<u32> = (1..u32::try_from(counts.len()).unwrap_or(0))
                .filter(|&label_number| {
                    let count = counts[label_number as usize];
                    count > 0 && count >= min_count
                })
                .collect();
            let label_text = |label_number: u32| dimensions.label_text(level, label_number);

            match order {
                LevelOrder::Count(direction) => label_numbers.sort_unstable_by(|&left, &right| {
                    let by_count = counts[left as usize].cmp(&counts[right as usize]);
                    let by_count = if direction == SortDirection::Desc {
                        by_count.reverse()
                    } else {
                        by_count
                    };
                    by_count.then_with(|| label_text(left).cmp(&label_text(right)))
                }),
                LevelOrder::Key(direction) => label_numbers.sort_unstable_by(|&left, &right| {
                    let by_key = label_text(left).cmp(&label_text(right));
                    if direction == SortDirection::Desc {
                        by_key.reverse()
                    } else {
                        by_key
                    }
                }),
                LevelOrder::Measure {
                    position,
                    direction,
                } => {
                    let label_totals = totals_per_label(&totals_by_group, dimensions, level);
                    let value_of_label: Vec<Option<f64>> = label_totals
                        .iter()
                        .map(|totals| sortable_value(totals.finish(plan)[position]))
                        .collect();
                    label_numbers.sort_unstable_by(|&left, &right| {
                        match (
                            value_of_label[left as usize],
                            value_of_label[right as usize],
                        ) {
                            (Some(left_value), Some(right_value)) => {
                                let by_value = left_value.total_cmp(&right_value);
                                if direction == SortDirection::Desc {
                                    by_value.reverse()
                                } else {
                                    by_value
                                }
                            }
                            (Some(_), None) => std::cmp::Ordering::Less, // empty values last
                            (None, Some(_)) => std::cmp::Ordering::Greater,
                            (None, None) => std::cmp::Ordering::Equal,
                        }
                        .then_with(|| label_text(left).cmp(&label_text(right)))
                    });
                }
            }

            let mut rank_of_label = vec![None; counts.len()];
            for (rank, &label_number) in label_numbers.iter().take(size).enumerate() {
                rank_of_label[label_number as usize] = u32::try_from(rank).ok();
            }
            let kept_count = label_numbers.len().min(size);
            if let Some(other_label) = other_label_of_level(plan, dimensions, level) {
                rank_of_label[other_label as usize] = u32::try_from(kept_count).ok();
            }
            Some(rank_of_label)
        })
        .collect();

    let mut kept_groups: HashMap<u64, MeasureTotals> =
        HashMap::with_capacity(totals_by_group.len());
    'groups: for (group_code, group_totals) in totals_by_group {
        let mut folded_code = group_code;
        for (level, ranks) in rank_per_level.iter().enumerate() {
            let Some(ranks) = ranks else { continue };
            let label_number = dimensions.label_number(group_code, level);
            let kept = label_number == 0
                || ranks
                    .get(label_number as usize)
                    .copied()
                    .flatten()
                    .is_some();
            if kept {
                continue;
            }
            let Some(other_label) = other_label_of_level(plan, dimensions, level) else {
                continue 'groups;
            };
            let stride = dimensions.strides[level];
            folded_code =
                folded_code - u64::from(label_number) * stride + u64::from(other_label) * stride;
        }
        kept_groups
            .entry(folded_code)
            .or_default()
            .merge(group_totals);
    }
    if total.largest_distinct_set() > MAX_DISTINCT_VALUES {
        return Err(CorelamoError::InvalidData(format!(
            "distinct_count would keep more than {MAX_DISTINCT_VALUES} values; narrow the filters"
        )));
    }
    // fill_empty: every bucket between the first and the last, for each combination of the other
    // levels' labels that has data. Label 0 (blank) is never filled.
    for (level, planned_level) in plan.groups.iter().enumerate() {
        let fills = matches!(
            planned_level,
            PlannedLevel::Histogram {
                fill_empty: true,
                ..
            } | PlannedLevel::DateHistogram {
                fill_empty: true,
                ..
            } | PlannedLevel::AutoHistogram {
                fill_empty: true,
                ..
            } | PlannedLevel::AutoDateHistogram {
                fill_empty: true,
                ..
            }
        );
        if !fills {
            continue;
        }
        let stride = dimensions.strides[level];
        let label_count = dimensions.label_count(level);
        if label_count <= 1 {
            continue; // no values at all: nothing to fill
        }
        // each group's code without this level's label: the combination of the other levels
        let other_level_codes: HashSet<u64> = kept_groups
            .keys()
            .map(|&group_code| {
                group_code - u64::from(dimensions.label_number(group_code, level)) * stride
            })
            .collect();
        let groups_after_fill = other_level_codes.len() * (label_count - 1);
        if groups_after_fill.max(kept_groups.len()) > MAX_GROUPS {
            return Err(CorelamoError::InvalidData(format!(
                "fill_empty would return {groups_after_fill} groups (more than {MAX_GROUPS}); \
             use a bigger interval or group by fewer fields"
            )));
        }
        for other_level_code in other_level_codes {
            for label_number in 1..label_count {
                kept_groups
                    .entry(other_level_code + label_number as u64 * stride)
                    .or_default();
            }
        }
    }
    let mut sorted_groups: Vec<(u64, MeasureTotals)> = kept_groups.into_iter().collect();
    sorted_groups.sort_by_cached_key(|(group_code, _)| group_sort_key(dimensions, &rank_per_level, *group_code));
    //calculations
    let mut calculation_slots: Vec<Option<f64>> = Vec::new();
    let mut calculation_stack: Vec<Option<f64>> = Vec::new();
    let mut finish_values = |totals: &MeasureTotals| {
        let mut values = totals.finish(plan);
        calculate::add_calcs(
            &plan.calculations,
            &mut values,
            &mut calculation_slots,
            &mut calculation_stack,
        );
        values
    };

    let groups = sorted_groups
        .into_iter()
        .map(|(group_code, group_totals)| {
            (dimensions.decode(group_code), finish_values(&group_totals))
        })
        .collect();
    let total = finish_values(&total);
    let mut subtotal_rows: Vec<(Vec<Option<String>>, Vec<MeasureValue>)> = Vec::new();
    for (depth_index, subtotals) in subtotals_by_depth.into_iter().enumerate() {
        let depth = depth_index + 1; // how many leading levels the key has
        let kept = fold_into_kept_labels(plan, dimensions, &rank_per_level, subtotals, depth);
        let mut sorted: Vec<(u64, MeasureTotals)> = kept.into_iter().collect();
        sorted.sort_by_cached_key(|(code, _)| {
            // the same key as for groups (terms ranks included); the levels past `depth` are 0 for every row
            group_sort_key(dimensions, &rank_per_level, *code)
        });
        for (code, totals) in sorted {
            let mut key = dimensions.decode(code);
            key.truncate(depth);
            subtotal_rows.push((key, finish_values(&totals)));
        }
    }
    Ok(AggregateResponse {
        group_by: plan.group_by.clone(),
        measures: plan.names.clone(),
        groups,
        total,
        intervals: plan
            .group_by
            .iter()
            .zip(&dimensions.chosen_intervals)
            .filter_map(|(level_key, interval)| {
                interval
                    .clone()
                    .map(|interval| (level_key.clone(), interval))
            })
            .collect(),
        subtotals:subtotal_rows
    })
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
/// Each label's totals: every group with that label at `level`, merged.
fn totals_per_label(
    totals_by_group: &HashMap<u64, MeasureTotals>,
    dimensions: &Dimensions,
    level: usize,
) -> Vec<MeasureTotals> {
    let mut label_totals = vec![MeasureTotals::default(); dimensions.label_count(level)];
    for (&group_code, group_totals) in totals_by_group {
        let label_number = dimensions.label_number(group_code, level) as usize;
        if let Some(totals) = label_totals.get_mut(label_number) {
            totals.merge(group_totals.clone());
        }
    }
    label_totals
}

/// A measure's value as a number to sort by. None (empty) always sorts last.
const fn sortable_value(value: MeasureValue) -> Option<f64> {
    match value {
        MeasureValue::Count(count) => Some(count as f64),
        MeasureValue::Number(number) => Some(number),
        MeasureValue::Empty => None,
    }
}

/// The "Other" label of a terms level with `other`: always its last label.
fn other_label_of_level(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    level: usize,
) -> Option<u32> {
    match plan.groups.get(level) {
        Some(PlannedLevel::Terms { other: true, .. }) => {
            u32::try_from(dimensions.label_count(level).checked_sub(1)?).ok()
        }
        _ => None,
    }
}
fn group_sort_key(
    dimensions: &Dimensions,
    rank_per_level: &[Option<Vec<Option<u32>>>],
    code: u64,
) -> Vec<(bool, u32, Option<String>)> {
    let mut key = dimensions.sort_key(code);
    for (level, ranks) in rank_per_level.iter().enumerate() {
        if let (Some(ranks), Some(level_key)) = (ranks, key.get_mut(level)) {
            let label_number = dimensions.label_number(code, level);
            level_key.1 = ranks
                .get(label_number as usize)
                .copied()
                .flatten()
                .unwrap_or(u32::MAX);
        }
    }
    key
}
/// Groups outside a level's kept labels: into that level's "Other" if it has one, otherwise dropped.
/// Only the first `levels` levels are looked at (all of them for groups, `depth` for subtotals).
fn fold_into_kept_labels(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    rank_per_level: &[Option<Vec<Option<u32>>>],
    totals_by_code: HashMap<u64, MeasureTotals>,
    levels: usize,
) -> HashMap<u64, MeasureTotals> {
    let mut kept: HashMap<u64, MeasureTotals> = HashMap::with_capacity(totals_by_code.len());
    'codes: for (code, totals) in totals_by_code {
        let mut folded_code = code;
        for (level, ranks) in rank_per_level.iter().enumerate().take(levels) {
            let Some(ranks) = ranks else { continue };
            let label_number = dimensions.label_number(code, level);
            let label_is_kept = label_number == 0
                || ranks.get(label_number as usize).copied().flatten().is_some();
            if label_is_kept {
                continue;
            }
            let Some(other_label) = other_label_of_level(plan, dimensions, level) else {
                continue 'codes; // no "Other" on this level: the code is dropped
            };
            let stride = dimensions.strides[level];
            folded_code = folded_code - u64::from(label_number) * stride + u64::from(other_label) * stride;
        }
        kept.entry(folded_code).or_default().merge(totals);
    }
    kept
}
