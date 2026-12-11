use super::Key;
use super::plan::PlannedLevel;
use crate::aggregation::{
    calendar::{self, CalendarUnit},
    docs_or_all,
    edge_projection::EdgeProjection,
    plan::AggregatePlan,
};
use ahash::{HashMap, HashMapExt, HashSet};
use chrono_tz::Tz;
use core_index::{
    analyzer::Analyzer,
    lsm::IndexSnapshot,
    types::{DocId, XPathId},
};
use core_protocol::command_response_definitions::ChosenInterval;
use core_protocol::errors::CorelamoError;
use roaring::RoaringTreemap;
use simd_json::prelude::*;

const MAX_BUCKETS: i64 = 10_000;

/// Round 1 result of one level on one shard.
enum ShardBucketInput {
    /// Edges level: target number -> labels, for the targets stored on this shard.
    Labels(HashMap<i64, Vec<String>>),
    /// Histogram and date histogram: smallest and largest value on this shard. None = no values.
    Bounds(Option<(f64, f64)>),
    /// Segments and ranges: the buckets come from the request, nothing to read in round 1.
    Predefined,
    /// Terms level: this shard's biggest values with their document counts, biggest first.
    TermCounts(Vec<(Box<str>, u64)>),
}

/// What round 2 needs per level to give a document its bucket numbers.
pub(crate) enum BucketRule {
    /// target number -> its label numbers
    Labels(HashMap<i64, Vec<u32>>),
    /// bucket number = floor(value / interval) - first + 1 (0 stays blank)
    Histogram {
        first_bucket: i64,
        interval: f64,
    },
    DateHistogram {
        first_bucket: i64,
        unit: CalendarUnit,
        timezone: Tz,
    },
    Segments,
    Range,
    /// value text → label number (1 = most documents). Values not here are outside the top N.
    Terms {
        label_number_of_value: HashMap<Box<str>, u32>,
    },
}

/// Documents per value of  text field among `documents` (all live ones when `None`).
/// A document counts once per value, however many times it holds it.
fn count_documents_per_value(
    snapshot: &IndexSnapshot,
    field: XPathId,
    documents: Option<&RoaringTreemap>,
) -> HashMap<Box<str>, u64> {
    let mut count_of_value: HashMap<Box<str>, u64> = HashMap::new();
    for part in snapshot.text_parts(field) {
        let mut count_by_number = vec![0u32; part.value_count()];
        // last document counted per number: ids arrive ascending (array rows ascend with
        // their document), so this drops repeats without a set per document
        let mut last_document_by_number = vec![DocId::MAX; part.value_count()];
        part.for_each_document_number(&mut |document, value_number| {
            let index = value_number as usize;
            if documents.is_some_and(|documents| !documents.contains(document))
                || last_document_by_number.get(index) == Some(&document)
            {
                return;
            }
            if let (Some(count), Some(last_document)) = (
                count_by_number.get_mut(index),
                last_document_by_number.get_mut(index),
            ) {
                *count += 1;
                *last_document = document;
            }
        });
        for (value_number, &count) in count_by_number.iter().enumerate() {
            if count == 0 {
                continue;
            }
            if let Some(value) = part.value_of(u32::try_from(value_number).unwrap_or(u32::MAX)) {
                *count_of_value.entry(value.into()).or_default() += u64::from(count);
            }
        }
    }
    count_of_value
}

/// The `keep` biggest counts, biggest first; equal counts by text.
fn biggest_counts(count_of_value: HashMap<Box<str>, u64>, keep: usize) -> Vec<(Box<str>, u64)> {
    let mut counts: Vec<(Box<str>, u64)> = count_of_value.into_iter().collect();
    let order = |left: &(Box<str>, u64), right: &(Box<str>, u64)| {
        right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0))
    };
    if counts.len() > keep {
        counts.select_nth_unstable_by(keep, order);
        counts.truncate(keep);
    }
    counts.sort_unstable_by(order);
    counts
}
/// Combines two shards' (min, max) into the smallest min and the largest max.
const fn widen_bounds(
    merged_bounds: Option<(f64, f64)>,
    shard_bounds: Option<(f64, f64)>,
) -> Option<(f64, f64)> {
    match (merged_bounds, shard_bounds) {
        (Some((merged_min, merged_max)), Some((shard_min, shard_max))) => {
            Some((merged_min.min(shard_min), merged_max.max(shard_max)))
        }
        (bounds, None) | (None, bounds) => bounds,
    }
}

// ── round 1, per shard: allowed targets per relation, and labels/bounds per level ──
#[derive(Default)]
pub struct Dimensions {
    /// per relation in plan.relations: target numbers that pass its edge filter.
    /// None = no edge filter through that relation.
    pub(crate) allowed: Vec<Option<HashSet<i64>>>,
    /// per level, one shard's result. Only used before merge.
    levels: Vec<ShardBucketInput>,
    /// after merge, per level: label number -> text. Number 0 is the blank group.
    names: Vec<Vec<Option<String>>>,
    /// after merge, per level: what round 2 needs to number a document's labels
    pub(crate) lookups: Vec<BucketRule>,
    /// per level: what its label number is multiplied by in a group code
    pub(crate) strides: Vec<u64>,
    too_many: bool,
    /// per level: the interval an auto level picked (None for the others)
    pub(crate) chosen_intervals: Vec<Option<ChosenInterval>>,
}

impl Dimensions {
    #[allow(clippy::cast_possible_truncation)]
    pub fn merge(plan: &AggregatePlan, parts: Vec<Self>) -> Result<Self, CorelamoError> {
        let mut out = Self {
            allowed: plan
                .relations
                .iter()
                .map(|planned_relation| {
                    planned_relation
                        .target_filters
                        .as_ref()
                        .map(|_| HashSet::default())
                })
                .collect(),
            ..Self::default()
        };
        let mut merged_levels: Vec<ShardBucketInput> = Vec::new();
        for part in parts {
            // a target lives on one shard, so the allowed sets are unions of disjoint parts
            for (merged_allowed, shard_allowed) in out.allowed.iter_mut().zip(part.allowed) {
                if let (Some(merged_allowed), Some(shard_allowed)) = (merged_allowed, shard_allowed)
                {
                    merged_allowed.extend(shard_allowed);
                }
            }
            if merged_levels.is_empty() {
                merged_levels = part.levels;
                continue;
            }
            for (merged_level, shard_level) in merged_levels.iter_mut().zip(part.levels) {
                match (merged_level, shard_level) {
                    (
                        ShardBucketInput::Labels(merged_labels),
                        ShardBucketInput::Labels(shard_labels),
                    ) => {
                        merged_labels.extend(shard_labels);
                    }
                    (
                        ShardBucketInput::Bounds(merged_bounds),
                        ShardBucketInput::Bounds(shard_bounds),
                    ) => {
                        *merged_bounds = widen_bounds(*merged_bounds, shard_bounds);
                    }
                    (
                        ShardBucketInput::TermCounts(merged_counts),
                        ShardBucketInput::TermCounts(shard_counts),
                    ) => {
                        merged_counts.extend(shard_counts); // added up per value below
                    }
                    _ => {} // every shard runs the same plan, so the kinds always match
                }
            }
        }

        for (planned_level, merged_level) in plan.groups.iter().zip(merged_levels) {
            match (planned_level, merged_level) {
                (PlannedLevel::Edges { .. }, ShardBucketInput::Labels(labels_by_target)) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    let mut number_of_label: HashMap<String, u32> = HashMap::new();
                    let mut label_numbers_by_target =
                        HashMap::with_capacity(labels_by_target.len());
                    for (target_number, labels) in labels_by_target {
                        let label_numbers: Vec<u32> = labels
                            .into_iter()
                            .map(|label| {
                                *number_of_label.entry(label.clone()).or_insert_with(|| {
                                    label_texts.push(Some(label));
                                    u32::try_from(label_texts.len() - 1).unwrap_or(u32::MAX)
                                })
                            })
                            .collect();
                        label_numbers_by_target.insert(target_number, label_numbers);
                    }
                    out.names.push(label_texts);
                    out.lookups
                        .push(BucketRule::Labels(label_numbers_by_target));
                }
                (PlannedLevel::Histogram { interval, .. }, ShardBucketInput::Bounds(bounds)) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    let mut first_bucket: i64 = 0;
                    if let Some((min_value, max_value)) = bounds {
                        first_bucket = (min_value / interval).floor() as i64;
                        let last_bucket = (max_value / interval).floor() as i64;
                        if last_bucket - first_bucket + 1 > MAX_BUCKETS {
                            return Err(CorelamoError::InvalidData(format!(
                                "histogram would have more than {MAX_BUCKETS} buckets; use a bigger interval"
                            )));
                        }
                        for bucket in first_bucket..=last_bucket {
                            label_texts.push(Some((bucket as f64 * interval).to_string()));
                        }
                    }
                    out.names.push(label_texts);
                    out.lookups.push(BucketRule::Histogram {
                        first_bucket,
                        interval: *interval,
                    });
                }
                (PlannedLevel::AutoHistogram { buckets, .. }, ShardBucketInput::Bounds(bounds)) => {
                    let interval = bounds.map_or(1.0, |(min_value, max_value)| {
                        nice_interval(min_value, max_value, *buckets)
                    });
                    let (label_texts, rule) = histogram_rule(bounds, interval)?;
                    out.names.push(label_texts);
                    out.lookups.push(rule);
                    out.chosen_intervals
                        .push(Some(ChosenInterval::Number(interval)));
                }
                (
                    PlannedLevel::DateHistogram { unit, timezone, .. },
                    ShardBucketInput::Bounds(bounds),
                ) => {
                    let (label_texts, rule) = date_histogram_rule(bounds, *unit, *timezone)?;
                    out.names.push(label_texts);
                    out.lookups.push(rule);
                    out.chosen_intervals.push(None);
                }
                (
                    PlannedLevel::AutoDateHistogram {
                        buckets, timezone, ..
                    },
                    ShardBucketInput::Bounds(bounds),
                ) => {
                    let unit = bounds.map_or(CalendarUnit::Day, |(min_value, max_value)| {
                        calendar_unit_for(min_value as i64, max_value as i64, *buckets, *timezone)
                    });
                    let (label_texts, rule) = date_histogram_rule(bounds, unit, *timezone)?;
                    out.names.push(label_texts);
                    out.lookups.push(rule);
                    out.chosen_intervals
                        .push(Some(ChosenInterval::Calendar(unit.to_json().to_owned())));
                }
                (PlannedLevel::Segments { segments }, ShardBucketInput::Predefined) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    label_texts.extend(
                        segments
                            .iter()
                            .map(|(segment_name, _)| Some(segment_name.clone())),
                    );
                    out.names.push(label_texts);
                    out.lookups.push(BucketRule::Segments);
                }
                (PlannedLevel::Range { ranges, .. }, ShardBucketInput::Predefined) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    label_texts.extend(ranges.iter().map(|range| Some(range.label.clone())));
                    out.names.push(label_texts);
                    out.lookups.push(BucketRule::Range);
                }
                (
                    PlannedLevel::Terms { other, .. },
                    ShardBucketInput::TermCounts(counts_from_shards),
                ) => {
                    let mut count_of_value: HashMap<Box<str>, u64> = HashMap::new();
                    for (value, count) in counts_from_shards {
                        *count_of_value.entry(value).or_default() += count;
                    }
                    // every candidate: the top `size` is chosen in `finish` from round 2's exact counts
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    let mut label_number_of_value = HashMap::with_capacity(count_of_value.len());
                    for (value, _) in count_of_value {
                        label_texts.push(Some(value.to_string()));
                        label_number_of_value.insert(
                            value,
                            u32::try_from(label_texts.len() - 1).unwrap_or(u32::MAX),
                        );
                    }
                    if *other {
                        label_texts.push(Some("Other".to_owned()));
                    }
                    out.names.push(label_texts);
                    out.lookups.push(BucketRule::Terms {
                        label_number_of_value,
                    });
                }
                _ => {
                    return Err(CorelamoError::Internal(
                        "aggregation level kinds do not match".to_owned(),
                    ));
                }
            }
        }

        // a group combination is one number: sum of label number × stride
        let mut stride: u64 = 1;
        for label_texts in &out.names {
            out.strides.push(stride);
            match stride.checked_mul(u64::try_from(label_texts.len()).unwrap_or(u64::MAX)) {
                Some(next_stride) => stride = next_stride,
                None => out.too_many = true,
            }
        }
        Ok(out)
    }

    pub fn check(&self) -> Result<(), CorelamoError> {
        if self.too_many {
            return Err(CorelamoError::InvalidData(
                "too many group combinations; group by fewer fields".to_owned(),
            ));
        }
        Ok(())
    }

    /// A group code back to one label per group_by entry.
    pub(crate) fn decode(&self, group_code: u64) -> Key {
        self.names
            .iter()
            .zip(&self.strides)
            .map(|(label_texts, stride)| {
                let label_count = u64::try_from(label_texts.len()).unwrap_or(1).max(1);
                let label_number = usize::try_from(group_code / stride % label_count).unwrap_or(0);
                label_texts.get(label_number).cloned().flatten()
            })
            .collect()
    }

    /// Sort key of a group code: per level, the bucket number for histograms, segments and
    /// ranges (already in request/value order) or the label text for edges. Blank sorts last.
    pub(crate) fn sort_key(&self, group_code: u64) -> Vec<(bool, u32, Option<String>)> {
        self.names
            .iter()
            .zip(&self.strides)
            .zip(&self.lookups)
            .map(|((label_texts, stride), level_lookup)| {
                let label_count = u64::try_from(label_texts.len()).unwrap_or(1).max(1);
                let label_number = u32::try_from(group_code / stride % label_count).unwrap_or(0);
                let is_blank = label_number == 0;
                match level_lookup {
                    BucketRule::Histogram { .. }
                    | BucketRule::DateHistogram { .. }
                    | BucketRule::Segments
                    | BucketRule::Terms { .. }
                    | BucketRule::Range => (is_blank, label_number, None),
                    BucketRule::Labels(_) => {
                        let text = label_texts.get(label_number as usize).cloned().flatten();
                        (is_blank, 0, text)
                    }
                }
            })
            .collect()
    }
    /// Label number of `level` in `group_code`.
    pub(crate) fn label_number(&self, group_code: u64, level: usize) -> u32 {
        let (Some(label_texts), Some(stride)) = (self.names.get(level), self.strides.get(level))
        else {
            return 0;
        };
        let label_count = u64::try_from(label_texts.len()).unwrap_or(1).max(1);
        u32::try_from(group_code / stride % label_count).unwrap_or(0)
    }

    /// Number of labels of `level`, the blank one included.
    pub(crate) fn label_count(&self, level: usize) -> usize {
        self.names.get(level).map_or(0, Vec::len)
    }
    pub(crate) fn label_text(&self, level: usize, label_number: u32) -> Option<&str> {
        self.names
            .get(level)?
            .get(label_number as usize)?
            .as_deref()
    }
}

pub fn dimension_part(
    plan: &AggregatePlan,
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
    projections: &[EdgeProjection],
    shard_index: usize,
) -> Result<Dimensions, CorelamoError> {
    let mut dimensions = Dimensions::default();
    let shard_targets_of = |relation: usize| -> &[(DocId, i64)] {
        projections
            .get(relation)
            .and_then(|projection| projection.targets_by_shard.get(shard_index))
            .map_or(&[][..], Vec::as_slice)
    };

    // target numbers on this shard that pass each relation's edge filter
    for (relation, planned_relation) in plan.relations.iter().enumerate() {
        dimensions.allowed.push(
            planned_relation
                .target_filters
                .as_ref()
                .map(|target_filters| {
                    let passing_documents = docs_or_all(snapshot, analyzer, Some(target_filters));
                    shard_targets_of(relation)
                        .iter()
                        .filter(|(target_document, _)| passing_documents.contains(*target_document))
                        .map(|(_, target_number)| *target_number)
                        .collect()
                }),
        );
    }
    let filtered_documents = plan
        .filters
        .as_ref()
        .map(|filters| docs_or_all(snapshot, analyzer, Some(filters)));

    for planned_level in &plan.groups {
        match planned_level {
            PlannedLevel::Edges {
                relation, field, ..
            } => {
                let shard_targets = shard_targets_of(*relation);
                let target_number_of_document: HashMap<DocId, i64> =
                    shard_targets.iter().copied().collect();
                // every existing target gets an entry, also one with no value (its edges go to blank)
                let mut labels_by_target: HashMap<i64, Vec<String>> = shard_targets
                    .iter()
                    .map(|&(_, target_number)| (target_number, Vec::new()))
                    .collect();
                if !shard_targets.is_empty() {
                    for part in snapshot.text_parts(*field) {
                        part.for_each_document_number(&mut |document, value_number| {
                            if let Some(target_number) = target_number_of_document.get(&document)
                                && let Some(value) = part.value_of(value_number)
                                && let Some(labels) = labels_by_target.get_mut(target_number)
                            {
                                labels.push(value.to_owned());
                            }
                        });
                    }
                    for labels in labels_by_target.values_mut() {
                        labels.sort_unstable();
                        labels.dedup();
                    }
                }
                dimensions
                    .levels
                    .push(ShardBucketInput::Labels(labels_by_target));
            }
            PlannedLevel::Histogram { field, .. }
            | PlannedLevel::DateHistogram { field, .. }
            | PlannedLevel::AutoDateHistogram { field, .. }
            | PlannedLevel::AutoHistogram { field, .. } => {
                let mut bounds: Option<(f64, f64)> = None;
                snapshot.for_each_doc_value(*field, &mut |document, value| {
                    if filtered_documents
                        .as_ref()
                        .is_some_and(|passing_documents| !passing_documents.contains(document))
                    {
                        return; // outside the request's filters: not part of the axis
                    }
                    let number = value.as_f64();
                    bounds = Some(match bounds {
                        None => (number, number),
                        Some((min_value, max_value)) => {
                            (min_value.min(number), max_value.max(number))
                        }
                    });
                });
                dimensions.levels.push(ShardBucketInput::Bounds(bounds));
            }
            PlannedLevel::Segments { .. } | PlannedLevel::Range { .. } => {
                dimensions.levels.push(ShardBucketInput::Predefined);
            }
            PlannedLevel::Terms {
                field, shard_size, ..
            } => {
                let count_of_value =
                    count_documents_per_value(snapshot, *field, filtered_documents.as_ref());
                dimensions
                    .levels
                    .push(ShardBucketInput::TermCounts(biggest_counts(
                        count_of_value,
                        *shard_size,
                    )));
            }
        }
    }
    Ok(dimensions)
}
fn histogram_rule(
    bounds: Option<(f64, f64)>,
    interval: f64,
) -> Result<(Vec<Option<String>>, BucketRule), CorelamoError> {
    let mut label_texts: Vec<Option<String>> = vec![None];
    let mut first_bucket: i64 = 0;
    if let Some((min_value, max_value)) = bounds {
        first_bucket = (min_value / interval).floor() as i64;
        let last_bucket = (max_value / interval).floor() as i64;
        if last_bucket - first_bucket + 1 > MAX_BUCKETS {
            return Err(CorelamoError::InvalidData(format!(
                "histogram would have more than {MAX_BUCKETS} buckets; use a bigger interval"
            )));
        }
        for bucket in first_bucket..=last_bucket {
            label_texts.push(Some((bucket as f64 * interval).to_string()));
        }
    }
    Ok((
        label_texts,
        BucketRule::Histogram {
            first_bucket,
            interval,
        },
    ))
}
fn date_histogram_rule(
    bounds: Option<(f64, f64)>,
    unit: CalendarUnit,
    timezone: Tz,
) -> Result<(Vec<Option<String>>, BucketRule), CorelamoError> {
    let mut label_texts: Vec<Option<String>> = vec![None];
    let mut first_bucket: i64 = 0;
    if let Some((min_value, max_value)) = bounds
        && let (Some(first), Some(last)) = (
            calendar::bucket_index(min_value as i64, unit, timezone),
            calendar::bucket_index(max_value as i64, unit, timezone),
        )
    {
        if last - first + 1 > MAX_BUCKETS {
            return Err(CorelamoError::InvalidData(format!(
                "date histogram would have more than {MAX_BUCKETS} buckets; use a bigger interval"
            )));
        }
        first_bucket = first;
        for bucket in first..=last {
            label_texts.push(Some(calendar::bucket_label(bucket, unit)));
        }
    }
    Ok((
        label_texts,
        BucketRule::DateHistogram {
            first_bucket,
            unit,
            timezone,
        },
    ))
}
/// The smallest "nice" interval (1, 2 or 5 × a power of ten) that gives at most `buckets` buckets.
/// hihi
fn nice_interval(min_value: f64, max_value: f64, buckets: usize) -> f64 {
    let span = max_value - min_value;
    if !span.is_finite() || span <= 0.0 {
        return 1.0; // one value, or every value the same: one bucket
    }
    let magnitude = 10f64.powf((span / buckets as f64).log10().floor());
    let bucket_count =
        |interval: f64| (max_value / interval).floor() - (min_value / interval).floor() + 1.0;
    [1.0, 2.0, 5.0, 10.0, 20.0, 50.0]
        .into_iter()
        .map(|multiplier| multiplier * magnitude)
        .find(|&interval| bucket_count(interval) <= buckets as f64)
        .unwrap_or(100.0 * magnitude)
}

/// The smallest calendar unit that gives at most `buckets` buckets; year if none does.
fn calendar_unit_for(
    first_millis: i64,
    last_millis: i64,
    buckets: usize,
    timezone: Tz,
) -> CalendarUnit {
    [
        CalendarUnit::Day,
        CalendarUnit::Week,
        CalendarUnit::Month,
        CalendarUnit::Quarter,
        CalendarUnit::Year,
    ]
    .into_iter()
    .find(|&unit| {
        match (
            calendar::bucket_index(first_millis, unit, timezone),
            calendar::bucket_index(last_millis, unit, timezone),
        ) {
            (Some(first), Some(last)) => last - first + 1 <= buckets as i64,
            _ => false,
        }
    })
    .unwrap_or(CalendarUnit::Year)
}
