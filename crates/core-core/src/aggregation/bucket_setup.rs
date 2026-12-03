use super::Key;
use super::plan::PlannedLevel;
use crate::{
    aggregation::{
        calendar::{self, CalendarUnit},
        docs_or_all,
        plan::AggregatePlan,
    },
    shared_state::SharedShardState,
};
use ahash::{HashMap, HashMapExt, HashSet};
use chrono_tz::Tz;
use core_index::{
    analyzer::Analyzer,
    lsm::IndexSnapshot,
    numeric_values::NumericValue,
    types::{DocId, XPathId},
};
use core_protocol::errors::CorelamoError;
use parking_lot::Mutex;
use simd_json::prelude::*;

const MAX_BUCKETS: i64 = 10_000;
//For histograms
/// Round 1 result of one level on one shard.
enum ShardLevel {
    /// Linked label level: target key -> (target doc, labels).
    Labels(HashMap<i64, (DocId, Vec<String>)>),
    /// Histogram level: smallest and largest value on this shard. None = no values.
    Bounds(Option<(f64, f64)>),
    /// Segments and ranges: the buckets come from the request, nothing to read in round 1.
    Predefined,
}
/// What round 2 needs per level to give a document its bucket numbers.
pub(crate) enum LevelLookup {
    /// target key -> its label numbers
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
/// duplicate target value (old data): the newer document wins, on every shard
fn newest(m: &mut HashMap<i64, (DocId, Vec<String>)>, k: i64, doc: DocId, v: Vec<String>) {
    if m.get(&k).is_none_or(|(old, _)| *old < doc) {
        m.insert(k, (doc, v));
    }
}

/// Labels of each target document, remembered between queries, keyed by
/// (target field, label field). A DocId's stored document never changes (a replace makes
/// a new DocId), so an entry is never stale; documents that are gone are dropped on the
/// next query.

#[derive(Default)]
pub struct LinkCache {
    fields: HashMap<(XPathId, String), HashMap<DocId, Vec<String>>>,
}
/// Reads `field` of one target document from the store. `None`: the document is gone, or
/// its id already points at a newer version (replaced after the snapshot was taken).
fn read_labels(
    shared: &SharedShardState,
    doc: DocId,
    field: &str,
) -> Result<Option<Vec<String>>, CorelamoError> {
    let Some(stored) = shared.read_document_by_doc_id(doc)? else {
        return Ok(None);
    };
    if stored.internal_id != doc {
        return Ok(None);
    }
    let mut source = stored.source.to_vec();
    let Ok(value) = simd_json::to_owned_value(&mut source) else {
        return Ok(Some(Vec::new()));
    };
    Ok(Some(
        value
            .get(field)
            .map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_owned))
            .into_iter()
            .collect(),
    ))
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
// ── round 1, per shard: allowed target keys per link, and labels per group ──
#[derive(Default)]
pub struct Dimensions {
    pub(crate) allowed: Vec<Option<HashSet<i64>>>,
    /// per shard, per group: target key -> (target doc, labels). Only used before merge.
    levels: Vec<ShardLevel>,
    /// after merge, per group: label number -> text. Number 0 is the blank group.
    names: Vec<Vec<Option<String>>>,
    /// after merge, per group: target key -> its label numbers
    pub(crate) lookups: Vec<LevelLookup>,
    /// per group: what its label number is multiplied by in a group code
    pub(crate) strides: Vec<u64>,
    too_many: bool,
}
impl Dimensions {
    #[allow(clippy::cast_possible_truncation)]
    pub fn merge(plan: &AggregatePlan, parts: Vec<Self>) -> Result<Self, CorelamoError> {
        let mut out = Self::default();
        let mut merged_levels: Vec<ShardLevel> = Vec::new();
        for part in parts {
            if merged_levels.is_empty() {
                merged_levels = part.levels;
            } else {
                for (merged_level, shard_level) in merged_levels.iter_mut().zip(part.levels) {
                    match (merged_level, shard_level) {
                        (ShardLevel::Labels(merged_labels), ShardLevel::Labels(shard_labels)) => {
                            for (target_key, (target_doc, labels)) in shard_labels {
                                newest(merged_labels, target_key, target_doc, labels);
                            }
                        }
                        (ShardLevel::Bounds(merged_bounds), ShardLevel::Bounds(shard_bounds)) => {
                            *merged_bounds = widen_bounds(*merged_bounds, shard_bounds);
                        }
                        _ => {} // every shard runs the same plan, so the kinds always match
                    }
                }
            }
        }

        for (planned_level, merged_level) in plan.groups.iter().zip(merged_levels) {
            match (planned_level, merged_level) {
                (_, ShardLevel::Labels(labels_by_target_key)) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    let mut number_of_label: HashMap<String, u32> = HashMap::new();
                    let mut label_numbers_by_target_key =
                        HashMap::with_capacity(labels_by_target_key.len());
                    for (target_key, (_, labels)) in labels_by_target_key {
                        let label_numbers: Vec<u32> = labels
                            .into_iter()
                            .map(|label| {
                                *number_of_label.entry(label.clone()).or_insert_with(|| {
                                    label_texts.push(Some(label));
                                    u32::try_from(label_texts.len() - 1).unwrap_or(u32::MAX)
                                })
                            })
                            .collect();
                        label_numbers_by_target_key.insert(target_key, label_numbers);
                    }
                    out.names.push(label_texts);
                    out.lookups
                        .push(LevelLookup::Labels(label_numbers_by_target_key));
                }
                (PlannedLevel::Histogram { interval, .. }, ShardLevel::Bounds(bounds)) => {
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
                    out.lookups.push(LevelLookup::Histogram {
                        first_bucket,
                        interval: *interval,
                    });
                }
                (
                    PlannedLevel::DateHistogram { unit, timezone, .. },
                    ShardLevel::Bounds(bounds),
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
                    out.lookups.push(LevelLookup::DateHistogram {
                        first_bucket,
                        unit: *unit,
                        timezone: *timezone,
                    });
                }
                (PlannedLevel::Segments { segments }, ShardLevel::Predefined) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    label_texts.extend(
                        segments
                            .iter()
                            .map(|(segment_name, _)| Some(segment_name.clone())),
                    );
                    out.names.push(label_texts);
                    out.lookups.push(LevelLookup::Segments);
                }
                (PlannedLevel::Range { ranges, .. }, ShardLevel::Predefined) => {
                    let mut label_texts: Vec<Option<String>> = vec![None];
                    label_texts.extend(ranges.iter().map(|range| Some(range.label.clone())));
                    out.names.push(label_texts);
                    out.lookups.push(LevelLookup::Range);
                }
                _ => {
                    return Err(CorelamoError::Internal(
                        "aggregation level kinds do not match".to_owned(),
                    ));
                }
            }
        } // a group combination is one number: sum of label number × stride
        let mut stride: u64 = 1;
        for names in &out.names {
            out.strides.push(stride);
            match stride.checked_mul(u64::try_from(names.len()).unwrap_or(u64::MAX)) {
                Some(next) => stride = next,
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

    /// A group code back to one label per group_by path.
    pub(crate) fn decode(&self, code: u64) -> Key {
        self.names
            .iter()
            .zip(&self.strides)
            .map(|(names, stride)| {
                let len = u64::try_from(names.len()).unwrap_or(1).max(1);
                let id = usize::try_from(code / stride % len).unwrap_or(0);
                names.get(id).cloned().flatten()
            })
            .collect()
    }
    /// Sort key of a group code: per level, the bucket number for histograms
    /// (already in value order) or the label text for linked labels. Blank sorts last.
    pub(crate) fn sort_key(&self, code: u64) -> Vec<(bool, u32, Option<String>)> {
        self.names
            .iter()
            .zip(&self.strides)
            .zip(&self.lookups)
            .map(|((label_texts, stride), level_lookup)| {
                let label_count = u64::try_from(label_texts.len()).unwrap_or(1).max(1);
                let label_number = u32::try_from(code / stride % label_count).unwrap_or(0);
                let is_blank = label_number == 0;
                match level_lookup {
                    LevelLookup::Histogram { .. }
                    | LevelLookup::DateHistogram { .. }
                    | LevelLookup::Segments
                    | LevelLookup::Range => (is_blank, label_number, None),
                    LevelLookup::Labels(_) => {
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
    cache: &Mutex<LinkCache>,
) -> Result<Dimensions, CorelamoError> {
    let mut dimensions = Dimensions::default();

    // keys of the targets that pass each link's filters, read in one pass
    for l in &plan.links {
        dimensions.allowed.push(l.filters.as_ref().map(|f| {
            let passed = docs_or_all(snapshot, analyzer, Some(f));
            let mut keys = HashSet::default();
            snapshot.for_each_doc_value(l.target, &mut |doc, value| {
                if let NumericValue::Int(k) = value
                    && passed.contains(doc)
                {
                    keys.insert(k);
                }
            });
            keys
        }));
    }

    for level in &plan.groups {
        match level {
            PlannedLevel::LinkedLabel { link, field } => {
                let mut labels = HashMap::new();
                if let Some(l) = plan.links.get(*link) {
                    let cache_key = (l.target, field.clone());
                    // take this field's entries out, so the lock is not held while reading
                    let known = cache.lock().fields.remove(&cache_key).unwrap_or_default();
                    let mut seen = HashMap::with_capacity(known.len());

                    // every target document and its key, in one pass over each segment
                    let mut targets: Vec<(DocId, i64)> = Vec::new();
                    snapshot.for_each_doc_value(l.target, &mut |doc, value| {
                        if let NumericValue::Int(k) = value {
                            targets.push((doc, k));
                        }
                    });

                    for (doc, k) in targets {
                        let values = match known.get(&doc) {
                            Some(values) => values.clone(),
                            None => match read_labels(shared, doc, field)? {
                                Some(values) => values,
                                None => continue,
                            },
                        };
                        seen.insert(doc, values.clone());
                        newest(&mut labels, k, doc, values);
                    }
                    // only documents still in this snapshot stay cached
                    cache.lock().fields.insert(cache_key, seen);
                }
                dimensions.levels.push(ShardLevel::Labels(labels));
            }
            PlannedLevel::Histogram { field, .. } | PlannedLevel::DateHistogram { field, .. } => {
                let mut bounds: Option<(f64, f64)> = None;
                snapshot.for_each_doc_value(*field, &mut |_, value| {
                    let number = value.as_f64();
                    bounds = Some(match bounds {
                        None => (number, number),
                        Some((min, max)) => (min.min(number), max.max(number)),
                    });
                });
                dimensions.levels.push(ShardLevel::Bounds(bounds));
            }

            PlannedLevel::Segments { .. } | PlannedLevel::Range { .. } => {
                dimensions.levels.push(ShardLevel::Predefined);
            }
        }
    }
    Ok(dimensions)
}
