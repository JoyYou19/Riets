use super::Key;
use super::plan::PlannedLevel;
use crate::{
    aggregation::{
        calendar::{self, CalendarUnit},
        docs_or_all,
        edge_projection::EdgeProjection,
        plan::AggregatePlan,
    },
    shared_state::SharedShardState,
};
use ahash::{HashMap, HashMapExt, HashSet};
use chrono_tz::Tz;
use core_index::{analyzer::Analyzer, lsm::IndexSnapshot, types::DocId};
use core_protocol::errors::CorelamoError;
use parking_lot::Mutex;
use simd_json::{OwnedValue, prelude::*};

const MAX_BUCKETS: i64 = 10_000;

/// Round 1 result of one level on one shard.
enum ShardBucketInput {
    /// Edges level: target number -> labels, for the targets stored on this shard.
    Labels(HashMap<i64, Vec<String>>),
    /// Histogram and date histogram: smallest and largest value on this shard. None = no values.
    Bounds(Option<(f64, f64)>),
    /// Segments and ranges: the buckets come from the request, nothing to read in round 1.
    Predefined,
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
}

/// Labels of target documents, remembered between queries per shard, keyed by
/// (relationship type, label field). A DocId's stored document never changes (a replace makes
/// a new DocId), so an entry is never stale; documents that are gone are dropped on the
/// next query that reads the same key.
#[derive(Default)]
pub struct LabelCache {
    labels: HashMap<(String, String), HashMap<DocId, Vec<String>>>,
}

/// Reads `field` of one target document from the store. `None`: the document is gone, or
/// its id already points at a newer version (replaced after the snapshot was taken).
/// An array field gives one label per element.
fn read_labels(
    shared: &SharedShardState,
    document: DocId,
    field: &str,
) -> Result<Option<Vec<String>>, CorelamoError> {
    let Some(stored) = shared.read_document_by_doc_id(document)? else {
        return Ok(None);
    };
    if stored.internal_id != document {
        return Ok(None);
    }
    let mut source = stored.source.to_vec();
    let Ok(parsed) = simd_json::to_owned_value(&mut source) else {
        return Ok(Some(Vec::new()));
    };
    let label_text = |value: &OwnedValue| {
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned)
    };
    let labels = match parsed.get(field) {
        None => Vec::new(),
        Some(value) if value.is_null() => Vec::new(),
        Some(value) => match value.as_array() {
            Some(elements) => elements
                .iter()
                .filter(|element| !element.is_null())
                .map(label_text)
                .collect(),
            None => vec![label_text(value)],
        },
    };
    Ok(Some(labels))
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
                (
                    PlannedLevel::DateHistogram { unit, timezone, .. },
                    ShardBucketInput::Bounds(bounds),
                ) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    let mut first_bucket: i64 = 0;
                    if let Some((min_value, max_value)) = bounds
                        && let (Some(first), Some(last)) = (
                            calendar::bucket_index(min_value as i64, *unit, *timezone),
                            calendar::bucket_index(max_value as i64, *unit, *timezone),
                        )
                    {
                        if last - first + 1 > MAX_BUCKETS {
                            return Err(CorelamoError::InvalidData(format!(
                                "date histogram would have more than {MAX_BUCKETS} buckets; use a bigger interval"
                            )));
                        }
                        first_bucket = first;
                        for bucket in first..=last {
                            label_texts.push(Some(calendar::bucket_label(bucket, *unit)));
                        }
                    }
                    out.names.push(label_texts);
                    out.lookups.push(BucketRule::DateHistogram {
                        first_bucket,
                        unit: *unit,
                        timezone: *timezone,
                    });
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
                    | BucketRule::Range => (is_blank, label_number, None),
                    BucketRule::Labels(_) => {
                        let text = label_texts.get(label_number as usize).cloned().flatten();
                        (is_blank, 0, text)
                    }
                }
            })
            .collect()
    }
}

pub fn dimension_part(
    plan: &AggregatePlan,
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
    shared: &SharedShardState,
    cache: &Mutex<LabelCache>,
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

    for planned_level in &plan.groups {
        match planned_level {
            PlannedLevel::Edges { relation, field } => {
                let mut labels_by_target: HashMap<i64, Vec<String>> = HashMap::new();
                let relation_name = plan
                    .relations
                    .get(*relation)
                    .map(|planned_relation| planned_relation.relation.clone())
                    .unwrap_or_default();
                let cache_key = (relation_name, field.clone());
                // take this key's entries out, so the lock is not held while reading documents
                let known_labels = cache.lock().labels.remove(&cache_key).unwrap_or_default();
                let shard_targets = shard_targets_of(*relation);
                let mut still_present = HashMap::with_capacity(shard_targets.len());

                for (target_document, target_number) in shard_targets {
                    let labels = match known_labels.get(target_document) {
                        Some(labels) => labels.clone(),
                        None => match read_labels(shared, *target_document, field)? {
                            Some(labels) => labels,
                            None => continue,
                        },
                    };
                    still_present.insert(*target_document, labels.clone());
                    labels_by_target.insert(*target_number, labels);
                }
                // only targets that still exist stay cached
                cache.lock().labels.insert(cache_key, still_present);
                dimensions
                    .levels
                    .push(ShardBucketInput::Labels(labels_by_target));
            }
            PlannedLevel::Histogram { field, .. } | PlannedLevel::DateHistogram { field, .. } => {
                let mut bounds: Option<(f64, f64)> = None;
                snapshot.for_each_doc_value(*field, &mut |_, value| {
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
        }
    }
    Ok(dimensions)
}
