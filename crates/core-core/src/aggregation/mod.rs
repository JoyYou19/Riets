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
    bucket_setup::BucketRule,
    calculate::TimeContext,
    measure_totals::MeasureTotals,
    plan::{LevelOrder, PlannedLevel},
    time_scan::TimeScan,
};
pub mod bucket_setup;
pub mod calculate;
pub mod calendar;
pub mod edge_projection;
pub mod group_scan;
pub mod measure_totals;
pub mod plan;
pub mod time_scan;
type Key = Vec<Option<String>>;

/// One group of the result. The total is the group at depth 0, a subtotal group has the first `depth` levels.
struct ResultGroup {
    code: u64,
    /// how many leading levels its key has: 0 for the total, group_by.len() for the groups
    depth: usize,
    totals: MeasureTotals,
    /// false: cut by size or min_count, kept only so a window can see it (rank among every group)
    in_response: bool,
    /// running_total, moving_avg, previous and rank leave groups with an "Other" label out
    has_other_label: bool,
}

/// What `finish` knows about one group_by level's labels, worked out once per request.
struct LevelLabels {
    /// each label's place in the response order: 0 first, blank last, no two labels in the same place
    position_of_label: Vec<u32>,
    /// false: cut by size or min_count; the blank label and "Other" are always kept
    kept: Vec<bool>,
    other_label: Option<u32>,
    /// a group's place in the response order is the sum of position × order_stride over its levels
    order_stride: u64,
}

/// Every shard's part of round 2, merged.
struct MergedParts {
    totals_by_group: HashMap<u64, MeasureTotals>,
    subtotals_by_depth: Vec<HashMap<u64, MeasureTotals>>,
    total: MeasureTotals,
    documents_per_label: Vec<Vec<u64>>,
    too_many_kept_values: bool,
}

const MAX_GROUPS: usize = 10_000;
const MAX_DISTINCT_VALUES: usize = 1_000_000;

/// median / percentile keep every value of the matching documents: at most this many (80 MB)
pub(crate) const MAX_KEPT_VALUES: usize = 10_000_000;
pub fn finish(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    parts: Vec<FactPart>,
    time_parts: Vec<Option<Vec<FactPart>>>,
) -> Result<AggregateResponse, CorelamoError> {
    let merged = merge_parts(parts);
    if merged.total.largest_distinct_set() > MAX_DISTINCT_VALUES {
        return Err(CorelamoError::InvalidData(format!(
            "distinct_count would keep more than {MAX_DISTINCT_VALUES} values; narrow the filters"
        )));
    }
    if merged.too_many_kept_values || merged.total.kept_value_count() > MAX_KEPT_VALUES {
        return Err(CorelamoError::InvalidData(format!(
            "median and percentile would keep more than {MAX_KEPT_VALUES} values; narrow the filters"
        )));
    }
    let level_labels = rank_labels(plan, dimensions, &merged);
    let levels_with_series = calculate::levels_with_series(&plan.calculations, plan.groups.len());
    let result_groups =
        collect_result_groups(plan, dimensions, &level_labels, &levels_with_series, merged)?;
    let measure_values: Vec<Vec<MeasureValue>> = result_groups
        .iter()
        .map(|group| group.totals.finish(plan))
        .collect();
    let slot_values = calculate_values(
        plan,
        dimensions,
        &level_labels,
        &levels_with_series,
        &result_groups,
        &measure_values,
        time_parts,
    );
    Ok(build_response(
        plan,
        dimensions,
        &level_labels,
        &result_groups,
        measure_values,
        &slot_values,
    ))
}

fn merge_parts(parts: Vec<FactPart>) -> MergedParts {
    let mut merged = MergedParts {
        totals_by_group: HashMap::new(),
        subtotals_by_depth: Vec::new(),
        total: MeasureTotals::default(),
        documents_per_label: Vec::new(),
        too_many_kept_values: false,
    };
    for part in parts {
        for (group_code, group_totals) in part.groups {
            merged
                .totals_by_group
                .entry(group_code)
                .or_default()
                .merge(group_totals);
        }
        merged.total.merge(part.total);
        merged.too_many_kept_values |= part.too_many_kept_values;
        if merged.documents_per_label.is_empty() {
            merged.documents_per_label = part.documents_per_label;
        } else {
            for (merged_counts, part_counts) in merged
                .documents_per_label
                .iter_mut()
                .zip(part.documents_per_label)
            {
                for (merged_count, part_count) in merged_counts.iter_mut().zip(part_counts) {
                    *merged_count += part_count;
                }
            }
        }
        merged.subtotals_by_depth.resize_with(
            part.subtotals.len().max(merged.subtotals_by_depth.len()),
            HashMap::new,
        );
        for (merged_subtotals, part_subtotals) in
            merged.subtotals_by_depth.iter_mut().zip(part.subtotals)
        {
            for (parent_code, parent_totals) in part_subtotals {
                merged_subtotals
                    .entry(parent_code)
                    .or_default()
                    .merge(parent_totals);
            }
        }
    }
    merged
}

/// Per level: the order of its labels, and which are kept by size / min_count.
fn rank_labels(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    merged: &MergedParts,
) -> Vec<LevelLabels> {
    let mut level_labels: Vec<LevelLabels> = (0..plan.groups.len())
        .map(|level| {
            let ranks = label_ranks(plan, dimensions, merged, level);
            let rank_of = |label_number: u32| {
                ranks
                    .as_ref()
                    .map(|ranks| ranks.get(label_number as usize).copied().flatten())
            };
            let label_count = u32::try_from(dimensions.label_count(level)).unwrap_or(u32::MAX);
            let mut labels_in_order: Vec<u32> = (0..label_count).collect();
            labels_in_order.sort_by_cached_key(|&label_number| {
                let (is_blank, natural_place, label_text) =
                    dimensions.label_sort_key(level, label_number);
                // terms and edges: their rank (cut labels last); other levels: their own order
                let place =
                    rank_of(label_number).map_or(natural_place, |rank| rank.unwrap_or(u32::MAX));
                (is_blank, place, label_text, label_number)
            });
            let mut position_of_label = vec![0; labels_in_order.len()];
            for (position, &label_number) in labels_in_order.iter().enumerate() {
                position_of_label[label_number as usize] =
                    u32::try_from(position).unwrap_or(u32::MAX);
            }
            LevelLabels {
                position_of_label,
                kept: (0..label_count)
                    .map(|label_number| {
                        label_number == 0 || rank_of(label_number).is_none_or(|rank| rank.is_some())
                    })
                    .collect(),
                other_label: other_label_of_level(plan, dimensions, level),
                order_stride: 0,
            }
        })
        .collect();
    // the first level decides the order first, like in the response
    let mut order_stride: u64 = 1;
    for labels in level_labels.iter_mut().rev() {
        labels.order_stride = order_stride;
        order_stride = order_stride.saturating_mul(
            u64::try_from(labels.position_of_label.len().max(1)).unwrap_or(u64::MAX),
        );
    }
    level_labels
}

/// A terms or edges level's rank of each label (0 = first), None = cut. None for the other levels.
fn label_ranks(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    merged: &MergedParts,
    level: usize,
) -> Option<Vec<Option<u32>>> {
    let (order, size, min_count) = match plan.groups.get(level)? {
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
    let counts = merged.documents_per_label.get(level)?;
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
            let label_totals = totals_per_label(&merged.totals_by_group, dimensions, level);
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
}

/// A group's place in the response order, as one number.
fn order_code(level_labels: &[LevelLabels], dimensions: &Dimensions, code: u64) -> u64 {
    level_labels
        .iter()
        .enumerate()
        .map(|(level, labels)| {
            u64::from(labels.position_of_label[dimensions.label_number(code, level) as usize])
                * labels.order_stride
        })
        .sum()
}

/// Every group of the result, the total first: subtotal groups and groups after size, min_count, other
/// and fill_empty, and the cut ones too when a window runs along a level that cut labels.
fn collect_result_groups(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    levels_with_series: &[bool],
    merged: MergedParts,
) -> Result<Vec<ResultGroup>, CorelamoError> {
    let level_count = plan.groups.len();
    let windows_see_cut_groups = levels_with_series
        .iter()
        .zip(level_labels)
        .any(|(has_series, labels)| *has_series && labels.kept.contains(&false));
    let mut cut_groups: Vec<(u64, MeasureTotals)> = Vec::new();
    let mut kept_groups = fold_into_kept_labels(
        dimensions,
        level_labels,
        merged.totals_by_group,
        level_count,
        windows_see_cut_groups.then_some(&mut cut_groups),
    );
    fill_empty_buckets(plan, dimensions, &mut kept_groups)?;

    let mut result_groups: Vec<ResultGroup> =
        Vec::with_capacity(1 + kept_groups.len() + cut_groups.len());
    result_groups.push(ResultGroup {
        code: 0,
        depth: 0,
        totals: merged.total,
        in_response: true,
        has_other_label: false,
    });
    for (depth_index, subtotals) in merged.subtotals_by_depth.into_iter().enumerate() {
        let depth = depth_index + 1;
        let mut cut_subtotals: Vec<(u64, MeasureTotals)> = Vec::new();
        let kept_subtotals = fold_into_kept_labels(
            dimensions,
            level_labels,
            subtotals,
            depth,
            windows_see_cut_groups.then_some(&mut cut_subtotals),
        );
        add_result_groups(
            &mut result_groups,
            dimensions,
            level_labels,
            kept_subtotals,
            depth,
            true,
        );
        add_result_groups(
            &mut result_groups,
            dimensions,
            level_labels,
            cut_subtotals,
            depth,
            false,
        );
    }
    add_result_groups(
        &mut result_groups,
        dimensions,
        level_labels,
        kept_groups,
        level_count,
        true,
    );
    add_result_groups(
        &mut result_groups,
        dimensions,
        level_labels,
        cut_groups,
        level_count,
        false,
    );
    Ok(result_groups)
}

/// fill_empty: every bucket between the first and the last, for each combination of the other
/// levels' labels that has data. Label 0 (blank) is never filled.
fn fill_empty_buckets(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    kept_groups: &mut HashMap<u64, MeasureTotals>,
) -> Result<(), CorelamoError> {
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
        let label_count = dimensions.label_count(level);
        if !fills || label_count <= 1 {
            continue; // not asked, or no values at all
        }
        let stride = dimensions.strides[level];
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
                "fill_empty would return {groups_after_fill} groups (more than {MAX_GROUPS}); use a bigger interval or group by fewer fields"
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
    Ok(())
}

/// Each result group's slots: its measures, then every calculation.
fn calculate_values(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    levels_with_series: &[bool],
    result_groups: &[ResultGroup],
    measure_values: &[Vec<MeasureValue>],
    time_parts: Vec<Option<Vec<FactPart>>>,
) -> calculate::SlotValues {
    if plan.calculations.is_empty() {
        return calculate::SlotValues::new(0, 0);
    }
    let measure_count = plan.measures.len();
    let mut slot_values =
        calculate::SlotValues::new(result_groups.len(), measure_count + plan.calculations.len());
    for (group, values) in measure_values.iter().enumerate() {
        for (slot, value) in values.iter().enumerate() {
            slot_values.set(group, slot, calculate::number_of(*value));
        }
    }
    let relations = group_relations(
        dimensions,
        level_labels,
        levels_with_series,
        result_groups,
        calculate::uses_parent(&plan.calculations),
    );
    let time_context_values = time_context_values(
        plan,
        dimensions,
        level_labels,
        result_groups,
        &relations,
        time_parts,
    );
    calculate::calculate_all(
        &plan.calculations,
        measure_count,
        &mut slot_values,
        &relations,
        &time_context_values,
    );
    slot_values
}

fn build_response(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    result_groups: &[ResultGroup],
    mut measure_values: Vec<Vec<MeasureValue>>,
    slot_values: &calculate::SlotValues,
) -> AggregateResponse {
    let level_count = plan.groups.len();
    // the named calculations' slots; helper calculations stay out of the response
    let named_slots: Vec<usize> = plan
        .calculations
        .iter()
        .enumerate()
        .filter(|(_, calculation)| calculation.name.is_some())
        .map(|(position, _)| plan.measures.len() + position)
        .collect();
    let mut values_of_group = |group: usize| -> Vec<MeasureValue> {
        let mut values = std::mem::take(&mut measure_values[group]);
        values.extend(named_slots.iter().map(|&slot| {
            slot_values
                .get(group, slot)
                .map_or(MeasureValue::Empty, MeasureValue::Number)
        }));
        values
    };
    let order_of = |group: usize| order_code(level_labels, dimensions, result_groups[group].code);

    let mut groups_in_order: Vec<usize> = (calculate::TOTAL_GROUP + 1..result_groups.len())
        .filter(|&group| {
            result_groups[group].in_response && result_groups[group].depth == level_count
        })
        .collect();
    groups_in_order.sort_by_cached_key(|&group| order_of(group));
    // shallow subtotal groups first, each depth in the same order as the groups
    let mut subtotal_groups_in_order: Vec<usize> = Vec::new();
    if plan.show_subtotals {
        subtotal_groups_in_order = (calculate::TOTAL_GROUP + 1..result_groups.len())
            .filter(|&group| {
                let result_group = &result_groups[group];
                result_group.in_response
                    && result_group.depth >= 1
                    && result_group.depth < level_count
            })
            .collect();
        subtotal_groups_in_order
            .sort_by_cached_key(|&group| (result_groups[group].depth, order_of(group)));
    }

    let groups = groups_in_order
        .into_iter()
        .map(|group| {
            (
                dimensions.decode(result_groups[group].code),
                values_of_group(group),
            )
        })
        .collect();
    let subtotals = subtotal_groups_in_order
        .into_iter()
        .map(|group| {
            let mut key = dimensions.decode(result_groups[group].code);
            key.truncate(result_groups[group].depth);
            (key, values_of_group(group))
        })
        .collect();
    let total = values_of_group(calculate::TOTAL_GROUP);
    AggregateResponse {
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
        subtotals,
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
fn add_result_groups(
    result_groups: &mut Vec<ResultGroup>,
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    totals_by_code: impl IntoIterator<Item = (u64, MeasureTotals)>,
    depth: usize,
    in_response: bool,
) {
    result_groups.extend(totals_by_code.into_iter().map(|(code, totals)| {
        ResultGroup {
            code,
            depth,
            totals,
            in_response,
            has_other_label: level_labels
                .iter()
                .take(depth)
                .enumerate()
                .any(|(level, labels)| {
                    labels.other_label == Some(dimensions.label_number(code, level))
                }),
        }
    }));
}

/// The code with only the first `levels` levels' labels: a group's parent at that depth.
fn prefix_code(dimensions: &Dimensions, code: u64, levels: usize) -> u64 {
    (0..levels)
        .map(|level| u64::from(dimensions.label_number(code, level)) * dimensions.strides[level])
        .sum()
}

/// For parent(): each group's parent group. For each level a window runs along: its series, in order.
fn group_relations(
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    levels_with_series: &[bool],
    result_groups: &[ResultGroup],
    uses_parent: bool,
) -> calculate::GroupRelations {
    let mut parent_of_group = Vec::new();
    if uses_parent {
        // the total last, so it wins over a group without group_by, which has the same code
        let group_of_code: HashMap<(usize, u64), usize> = result_groups
            .iter()
            .enumerate()
            .skip(calculate::TOTAL_GROUP + 1)
            .map(|(group, result_group)| ((result_group.depth, result_group.code), group))
            .chain([((0, 0), calculate::TOTAL_GROUP)])
            .collect();
        parent_of_group = result_groups
            .iter()
            .map(|result_group| {
                let parent_depth = result_group.depth.checked_sub(1)?;
                let parent_code = prefix_code(dimensions, result_group.code, parent_depth);
                group_of_code.get(&(parent_depth, parent_code)).copied()
            })
            .collect();
    }
    // let  parent_of_group = if uses_parent { ..; result_groups
    //          .iter()
    //          .map(|result_group| {
    //             let parent_depth = result_group.depth.checked_sub(1)?;
    //             let parent_code = prefix_code(dimensions, result_group.code, parent_depth);
    //             group_of_code.get(&(parent_depth, parent_code)).copied()
    //         })
    //          .collect() } else { Vec::new() };
    let series_per_level = levels_with_series
        .iter()
        .enumerate()
        .map(|(level, has_series)| {
            if !*has_series {
                return Vec::new();
            }
            let labels = &level_labels[level];
            // (depth, place without this level, place on this level, group): sorted, one series per first two
            let mut groups_along_level: Vec<(usize, u64, u32, usize)> = result_groups
                .iter()
                .enumerate()
                .skip(calculate::TOTAL_GROUP + 1)
                .filter(|(_, result_group)| {
                    result_group.depth > level && !result_group.has_other_label
                })
                .map(|(group, result_group)| {
                    let position = labels.position_of_label
                        [dimensions.label_number(result_group.code, level) as usize];
                    let place_without_level =
                        order_code(level_labels, dimensions, result_group.code)
                            - u64::from(position) * labels.order_stride;
                    (result_group.depth, place_without_level, position, group)
                })
                .collect();
            groups_along_level.sort_unstable();
            groups_along_level
                .chunk_by(|left, right| (left.0, left.1) == (right.0, right.1))
                .map(|series| series.iter().map(|&(_, _, _, group)| group).collect())
                .collect()
        })
        .collect();
    calculate::GroupRelations {
        parent_of_group,
        series_per_level,
    }
}

/// Groups outside a level's kept labels: into that level's "Other" if it has one, otherwise dropped.
/// Only the first `levels` levels are looked at (all of them for groups, `depth` for subtotals).
/// With `cut_groups`, every group that was folded or dropped is also copied there, unchanged.
fn fold_into_kept_labels(
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    totals_by_code: HashMap<u64, MeasureTotals>,
    levels: usize,
    mut cut_groups: Option<&mut Vec<(u64, MeasureTotals)>>,
) -> HashMap<u64, MeasureTotals> {
    let mut kept: HashMap<u64, MeasureTotals> = HashMap::with_capacity(totals_by_code.len());
    for (code, totals) in totals_by_code {
        let mut folded_code = Some(code);
        for (level, labels) in level_labels.iter().enumerate().take(levels) {
            let label_number = dimensions.label_number(code, level);
            if labels.kept[label_number as usize] {
                continue;
            }
            let stride = dimensions.strides[level];
            // no "Other" on this level: the group is dropped
            folded_code = folded_code
                .zip(labels.other_label)
                .map(|(folded, other_label)| {
                    folded - u64::from(label_number) * stride + u64::from(other_label) * stride
                });
        }
        if folded_code != Some(code)
            && let Some(cut_groups) = cut_groups.as_deref_mut()
        {
            cut_groups.push((code, totals.clone()));
        }
        if let Some(folded_code) = folded_code {
            kept.entry(folded_code).or_default().merge(totals);
        }
    }
    kept
}
//DATE FUNKCIJAS LOTI NEPATIK
/// Per time context the calculations use: each result group's measures in that context
/// (last year's documents, the period before's, or the year so far).
fn time_context_values(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    result_groups: &[ResultGroup],
    relations: &calculate::GroupRelations,
    time_parts: Vec<Option<Vec<FactPart>>>,
) -> Vec<calculate::TimeContextValues> {
    let mut merged_scans: Vec<Option<MergedParts>> = time_parts
        .into_iter()
        .map(|parts| parts.map(merge_parts))
        .collect();
    calculate::time_contexts(&plan.calculations)
        .into_iter()
        .map(|(context, date_level)| {
            let wanted_scan = match context {
                TimeContext::SamePeriodLastYear => TimeScan::LastYear { date_level },
                TimeContext::PreviousPeriod => TimeScan::PreviousPeriod { date_level },
                TimeContext::ToDate {
                    period,
                    fiscal_year_start_month,
                } => TimeScan::BeforeFilterStart {
                    date_level,
                    period,
                    fiscal_year_start_month,
                },
            };
            let scan = plan
                .time_scans
                .iter()
                .position(|time_scan| *time_scan == wanted_scan)
                .and_then(|position| merged_scans[position].take());
            let measures_per_group = match context {
                TimeContext::SamePeriodLastYear | TimeContext::PreviousPeriod => {
                    shifted_measures(plan, dimensions, level_labels, result_groups, scan)
                }
                TimeContext::ToDate {
                    period,
                    fiscal_year_start_month,
                } => to_date_measures(
                    plan,
                    dimensions,
                    result_groups,
                    relations,
                    date_level,
                    period,
                    fiscal_year_start_month,
                    scan,
                ),
            };
            calculate::TimeContextValues::new(
                context,
                date_level,
                plan.measures.len(),
                &measures_per_group,
            )
        })
        .collect()
}

/// Last year's (or the period before's) measures of every result group, from its extra scan.
/// A group with no such documents has the measures of an empty group: count 0, sum null.
fn shifted_measures(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    level_labels: &[LevelLabels],
    result_groups: &[ResultGroup],
    scan: Option<MergedParts>,
) -> Vec<Option<Vec<MeasureValue>>> {
    let Some(scan) = scan else {
        return vec![None; result_groups.len()]; // no buckets: nothing to compare
    };
    // the same folding into "Other" as the request's own groups; cut groups stay under their own code
    let mut totals_of_group: HashMap<(usize, u64), MeasureTotals> = HashMap::new();
    let scan_groups = scan
        .subtotals_by_depth
        .into_iter()
        .zip(1_usize..)
        .map(|(subtotals, depth)| (depth, subtotals))
        .chain(std::iter::once((plan.groups.len(), scan.totals_by_group)));
    for (depth, totals_by_code) in scan_groups {
        let mut cut_groups = Vec::new();
        let kept_groups = fold_into_kept_labels(
            dimensions,
            level_labels,
            totals_by_code,
            depth,
            Some(&mut cut_groups),
        );
        totals_of_group.extend(
            kept_groups
                .into_iter()
                .chain(cut_groups)
                .map(|(code, totals)| ((depth, code), totals)),
        );
    }
    totals_of_group.insert((0, 0), scan.total);
    let empty_group = MeasureTotals::default().finish(plan);
    result_groups
        .iter()
        .map(|result_group| {
            Some(
                totals_of_group
                    .get(&(result_group.depth, result_group.code))
                    .map_or_else(|| empty_group.clone(), |totals| totals.finish(plan)),
            )
        })
        .collect()
}

/// The year (quarter, month) so far of every result group that has the date level: its own documents
/// and its series' earlier groups' since the period started, plus the documents before the date
/// filter's start (its extra scan). Groups without the date level, and "Other" groups, get None.
#[allow(clippy::too_many_arguments)]
fn to_date_measures(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    result_groups: &[ResultGroup],
    relations: &calculate::GroupRelations,
    date_level: usize,
    period: calendar::CalendarPeriod,
    fiscal_year_start_month: u32,
    scan: Option<MergedParts>,
) -> Vec<Option<Vec<MeasureValue>>> {
    let mut measures_per_group = vec![None; result_groups.len()];
    let Some(BucketRule::DateHistogram {
        first_bucket, unit, ..
    }) = dimensions.lookups.get(date_level)
    else {
        return measures_per_group;
    };
    let stride = dimensions.strides[date_level];
    // the year (quarter, month) a bucket's first day is in; None for the blank bucket
    let period_of_label = |label_number: u32| -> Option<i64> {
        let bucket_index = first_bucket + i64::from(label_number.checked_sub(1)?);
        let first_day = calendar::bucket_first_day(bucket_index, *unit)?;
        Some(calendar::period_index(
            first_day,
            period,
            fiscal_year_start_month,
        ))
    };
    // a group's series: its code without the date label
    let series_code =
        |code: u64| code - u64::from(dimensions.label_number(code, date_level)) * stride;

    // the documents before the date filter's start, per series, with the period they are in
    let mut before_start: HashMap<(usize, u64), (i64, MeasureTotals)> = HashMap::new();
    if let Some(scan) = scan {
        let scan_groups = scan
            .subtotals_by_depth
            .into_iter()
            .zip(1_usize..)
            .map(|(subtotals, depth)| (depth, subtotals))
            .chain(std::iter::once((plan.groups.len(), scan.totals_by_group)));
        for (depth, totals_by_code) in scan_groups.filter(|(depth, _)| *depth > date_level) {
            for (code, totals) in totals_by_code {
                let Some(period_index) = period_of_label(dimensions.label_number(code, date_level))
                else {
                    continue;
                };
                before_start
                    .entry((depth, series_code(code)))
                    .or_insert_with(|| (period_index, MeasureTotals::default()))
                    .1
                    .merge(totals);
            }
        }
    }

    for series in relations
        .series_per_level
        .get(date_level)
        .into_iter()
        .flatten()
    {
        let mut so_far: Option<(i64, MeasureTotals)> = None;
        for &group in series {
            let result_group = &result_groups[group];
            let Some(period_index) =
                period_of_label(dimensions.label_number(result_group.code, date_level))
            else {
                continue; // the blank date group
            };
            if so_far
                .as_ref()
                .is_none_or(|(current_period, _)| *current_period != period_index)
            {
                // a new year (quarter, month): start from what came before the filter's start, if it's this one
                let carried = before_start
                    .get(&(result_group.depth, series_code(result_group.code)))
                    .filter(|(carried_period, _)| *carried_period == period_index)
                    .map_or_else(MeasureTotals::default, |(_, totals)| totals.clone());
                so_far = Some((period_index, carried));
            }
            if let Some((_, totals_so_far)) = so_far.as_mut() {
                totals_so_far.merge(result_group.totals.clone());
                measures_per_group[group] = Some(totals_so_far.finish(plan));
            }
        }
    }
    measures_per_group
}
