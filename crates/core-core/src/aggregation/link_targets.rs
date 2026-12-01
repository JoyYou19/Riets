use ahash::{HashMap, HashMapExt, HashSet};
use core_index::{analyzer::Analyzer, lsm::IndexSnapshot, numeric_values::NumericValue, types::{DocId, XPathId}};
use core_protocol::errors::CorelamoError;
use parking_lot::Mutex;
use simd_json::prelude::*;
use super::Key;

use crate::{aggregation::{docs_or_all, plan::AggregatePlan}, shared_state::SharedShardState};

/// duplicate target value (old data): the newer document wins, on every shard
fn newest(m: &mut HashMap<i64, (DocId, Vec<String>)>, k: i64, doc: DocId, v: Vec<String>) {
    if m.get(&k).is_none_or(|(old, _)| *old < doc) { m.insert(k, (doc, v)); }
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

// ── round 1, per shard: allowed target keys per link, and labels per group ──
#[derive(Default)]
pub struct Dimensions {
    pub(crate) allowed: Vec<Option<HashSet<i64>>>,
    /// per shard, per group: target key -> (target doc, labels). Only used before merge.
    labels: Vec<HashMap<i64, (DocId, Vec<String>)>>,
    /// after merge, per group: label number -> text. Number 0 is the blank group.
    names: Vec<Vec<Option<String>>>,
    /// after merge, per group: target key -> its label numbers
    pub(crate) ids: Vec<HashMap<i64, Vec<u32>>>,
    /// per group: what its label number is multiplied by in a group code
    pub(crate) strides: Vec<u64>,
    too_many: bool,
}
impl Dimensions {
    pub fn merge(parts: Vec<Self>) -> Self {
        let mut out = Self::default();
        let mut merged: Vec<HashMap<i64, (DocId, Vec<String>)>> = Vec::new();
        for part in parts {
            if out.allowed.is_empty() {
                out.allowed = part.allowed;
            } else {
                for (m, s) in out.allowed.iter_mut().zip(part.allowed) {
                    if let (Some(m), Some(s)) = (m, s) { m.extend(s); }
                }
            }
            if merged.is_empty() {
                merged = part.labels;
            } else {
                for (m, s) in merged.iter_mut().zip(part.labels) {
                    for (k, (doc, v)) in s { newest(m, k, doc, v); }
                }
            }
        }
        // give every distinct label one number per group (0 = blank)
        for labels in merged {
            let mut names: Vec<Option<String>> = vec![None];
            let mut number: HashMap<String, u32> = HashMap::new();
            let mut ids = HashMap::with_capacity(labels.len());
            for (key, (_, values)) in labels {
                let list: Vec<u32> = values.into_iter().map(|value| {
                    *number.entry(value.clone()).or_insert_with(|| {
                        names.push(Some(value));
                        u32::try_from(names.len() - 1).unwrap_or(u32::MAX)
                    })
                }).collect();
                ids.insert(key, list);
            }
            out.names.push(names);
            out.ids.push(ids);
        }
        // a group combination is one number: sum of label number × stride
        let mut stride: u64 = 1;
        for names in &out.names {
            out.strides.push(stride);
            match stride.checked_mul(u64::try_from(names.len()).unwrap_or(u64::MAX)) {
                Some(next) => stride = next,
                None => out.too_many = true,
            }
        }
        out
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
        self.names.iter().zip(&self.strides).map(|(names, stride)| {
            let len = u64::try_from(names.len()).unwrap_or(1).max(1);
            let id = usize::try_from(code / stride % len).unwrap_or(0);
            names.get(id).cloned().flatten()
        }).collect()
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

    for (link, field) in &plan.groups {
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
        dimensions.labels.push(labels);
    }
    Ok(dimensions)
}
