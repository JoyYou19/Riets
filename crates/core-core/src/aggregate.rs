use std::collections::HashMap as StdHashMap;
use ahash::{HashMap, HashMapExt, HashSet};
use core_index::{analyzer::Analyzer, analyzer::text_analyzer::AnalyzerSet, document::IndexPolicy,
    lsm::IndexSnapshot, numeric_values::NumericValue, search::{SearchIndex, SearchStats},
    types::{DocId, XPathId}};
use core_protocol::{aggregate::{MeasureSpec, AggregateCommand, MeasureValue, AggregateResponse}, errors::CorelamoError};
use core_query::{executor::QueryExecutor, resolver::{FieldQuery, resolve_filters}};
use indexmap::IndexMap;
use parking_lot::Mutex;
use roaring::RoaringTreemap;
use simd_json::{OwnedValue, prelude::*};
use crate::shared_state::SharedShardState;

type Filters = StdHashMap<String, FieldQuery>;
type Key = Vec<Option<String>>;

struct LinkUse { link: XPathId, target: XPathId, filters: Option<Filters> }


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

pub struct AggregatePlan {
    filters: Option<Filters>,
    links: Vec<LinkUse>,
    groups: Vec<(usize, String)>,               // (link, field on the linked doc)
    measures: Vec<(MeasureSpec, Option<XPathId>)>,
    group_by: Vec<String>,
    names: Vec<String>,
}

impl AggregatePlan {
    pub fn compile(cmd: &AggregateCommand, policy: &IndexPolicy, analyzers: &AnalyzerSet) -> Result<Self, CorelamoError> {
        let bad = |m: String| CorelamoError::InvalidData(m);
        let mut links: Vec<LinkUse> = Vec::new();
        let link_of = |links: &mut Vec<LinkUse>, path: &str| -> Option<(usize, String)> {
            let (f, rest) = policy.link_fields().into_iter().find_map(|f| {
                path.strip_prefix(f.full_path.as_str())?.strip_prefix('/').map(|r| (f, r.to_owned()))
            })?;
            let x = f.xpath(policy);
              let i = if let Some(i) = links.iter().position(|l| l.link == x) {
                i
            } else {
                let target = policy.link_target_of(f).map_or(x, |t| t.xpath(policy));
                links.push(LinkUse { link: x, target, filters: None });
                links.len() - 1
            };
            Some((i, rest))
        };

        let mut own = IndexMap::new();
        let mut linked: Vec<(usize, IndexMap<String, OwnedValue>)> = Vec::new();
        for (path, v) in cmd.filters.iter().flatten() {
            match link_of(&mut links, path) {
                Some((i, rest)) => match linked.iter_mut().find(|(j, _)| *j == i) {
                    Some((_, m)) => { m.insert(rest, v.clone()); }
                    None => linked.push((i, IndexMap::from([(rest, v.clone())]))),
                },
                None => { own.insert(path.clone(), v.clone()); }
            }
        }
        for (i, raw) in linked {
            let compiled = resolve_filters(&raw, analyzers, policy, true)?;
            if let Some(l) = links.get_mut(i) { l.filters = Some(compiled); }
        }
        let filters = if own.is_empty() { None } else { Some(resolve_filters(&own, analyzers, policy, true)?) };

        let mut groups = Vec::new();
        for path in &cmd.group_by {
            groups.push(link_of(&mut links, path)
                .ok_or_else(|| bad(format!("group_by '{path}' must be <link field>/<field>")))?);
        }
        let mut measures = Vec::new();
        for (name, spec) in &cmd.measures {
            let xpath = match spec {
                MeasureSpec::Count(f) if f == "*" => None,
                MeasureSpec::Count(f) | MeasureSpec::Sum(f) | MeasureSpec::Avg(f) => Some(
                    policy.field_by_path(f).filter(|p| p.kind.is_numeric() || p.kind.is_date())
                        .ok_or_else(|| bad(format!("measure '{name}': '{f}' is not a number field")))?
                        .xpath(policy)),
            };
            measures.push((spec.clone(), xpath));
        }
        Ok(Self { filters, links, groups, measures, group_by: cmd.group_by.clone(),
                  names: cmd.measures.keys().cloned().collect() })
    }
}


fn docs_or_all(s: &IndexSnapshot, a: &Analyzer, f: Option<&Filters>) -> RoaringTreemap {
    f.and_then(|f| QueryExecutor::new(s, a).filter_doc_ids(f))
        .or_else(|| s.live_doc_ids())
        .unwrap_or_else(|| s.doc_range().map_or_else(RoaringTreemap::new,
            |(lo, hi)| (lo..=hi).filter(|d| !s.is_deleted(*d)).collect()))
}

// ── round 1, per shard: allowed target keys per link, and labels per group ──
#[derive(Default)]
pub struct Dimensions { allowed: Vec<Option<HashSet<i64>>>, labels: Vec<HashMap<i64, (DocId, Vec<String>)>> }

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

/// duplicate target value (old data): the newer document wins, on every shard
fn newest(m: &mut HashMap<i64, (DocId, Vec<String>)>, k: i64, doc: DocId, v: Vec<String>) {
    if m.get(&k).is_none_or(|(old, _)| *old < doc) { m.insert(k, (doc, v)); }
}

impl Dimensions {
    pub fn merge(parts: Vec<Self>) -> Self {
        let mut out = Self::default();
        for part in parts {
            if out.allowed.is_empty() { out.allowed = part.allowed.clone(); } else {
                for (m, s) in out.allowed.iter_mut().zip(part.allowed) {
                    if let (Some(m), Some(s)) = (m, s) { m.extend(s); }
                }
            }
            if out.labels.is_empty() { out.labels = part.labels; } else {
                for (m, s) in out.labels.iter_mut().zip(part.labels) {
                    for (k, (doc, v)) in s { newest(m, k, doc, v); }
                }
            }
        }
        out
    }
}

// ── round 2, per shard: groups + partial measures (sum and count, so shards add) ──
#[derive(Clone, Default)]
pub struct Acc { docs: u64, n: Vec<u64>, sum: Vec<f64> }
impl Acc {
    fn add(&mut self, vals: &[Option<f64>]) {
        self.n.resize(vals.len(), 0); self.sum.resize(vals.len(), 0.0);
        self.docs += 1;
        for ((n, s), v) in self.n.iter_mut().zip(&mut self.sum).zip(vals) {
            if let Some(v) = v { *n += 1; *s += v; }
        }
    }
    fn merge(&mut self, o: Self) {
        self.n.resize(o.n.len().max(self.n.len()), 0); self.sum.resize(self.n.len(), 0.0);
        self.docs += o.docs;
        for ((n, s), (on, os)) in self.n.iter_mut().zip(&mut self.sum).zip(o.n.into_iter().zip(o.sum)) { *n += on; *s += os; }
    }
    #[allow(clippy::cast_precision_loss)]
    fn finish(&self, p: &AggregatePlan) -> Vec<MeasureValue> {
        p.measures.iter().enumerate().map(|(i, (spec, x))| {
            let (n, s) = (self.n.get(i).copied().unwrap_or(0), self.sum.get(i).copied().unwrap_or(0.0));
            match (spec, x) {
                (MeasureSpec::Count(_), None) => MeasureValue::Count(self.docs),
                (MeasureSpec::Count(_), Some(_)) => MeasureValue::Count(n),
                _ if n == 0 => MeasureValue::Empty,
                (MeasureSpec::Sum(_), _) => MeasureValue::Number(s),
                (MeasureSpec::Avg(_), _) => MeasureValue::Number(s / n as f64),
            }
        }).collect()
    }
}

#[derive(Default)]
pub struct FactPart { groups: HashMap<Key, Acc>, total: Acc }

pub fn fact_part(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
) -> FactPart {
    let mut docs = docs_or_all(snapshot, analyzer, plan.filters.as_ref());

    // doc -> keys it links to, per link (one key per array row), one pass per segment
    let entries: Vec<HashMap<DocId, Vec<i64>>> = plan.links.iter().map(|l| {
        let mut m: HashMap<DocId, Vec<i64>> = HashMap::new();
        snapshot.for_each_doc_value(l.link, &mut |doc, value| {
            if let NumericValue::Int(k) = value
                && docs.contains(doc)
            {
                m.entry(doc).or_default().push(k);
            }
        });
        m
    }).collect();

    // filter through a link: at least one row points at an allowed target
    for (e, allowed) in entries.iter().zip(&dimensions.allowed) {
        if let Some(allowed) = allowed {
            docs = docs.iter()
                .filter(|doc| e.get(doc).is_some_and(|ks| ks.iter().any(|k| allowed.contains(k))))
                .collect();
        }
    }

    // each measure's column, read once for the documents that are left
    let columns: Vec<Option<HashMap<DocId, f64>>> = plan.measures.iter().map(|(_, xpath)| {
        xpath.map(|xpath| {
            let mut column = HashMap::new();
            snapshot.for_each_doc_value(xpath, &mut |doc, value| {
                if docs.contains(doc) {
                    column.insert(doc, value.as_f64());
                }
            });
            column
        })
    }).collect();

    let mut out = FactPart::default();
    let none = Vec::new();
    for doc in &docs {
        let vals: Vec<Option<f64>> = columns.iter()
            .map(|column| column.as_ref().and_then(|c| c.get(&doc).copied()))
            .collect();
        out.total.add(&vals);

        let mut keys: Vec<Key> = vec![Vec::new()];
        for ((link, _), labels) in plan.groups.iter().zip(&dimensions.labels) {
            let allowed = dimensions.allowed.get(*link).and_then(Option::as_ref);
            let mut found: Vec<Option<String>> = entries.get(*link)
                .and_then(|e| e.get(&doc)).unwrap_or(&none).iter()
                .filter(|k| allowed.is_none_or(|a| a.contains(*k)))   // same-link filter limits the groups
                .flat_map(|k| labels.get(k).map(|(_, v)| v.clone()).unwrap_or_default())
                .map(Some).collect();
            found.sort();
            found.dedup();                                  // a doc counts once per group
            if found.is_empty() { found.push(None); }      // (Blank)
            keys = keys.iter().flat_map(|k| found.iter().map(move |f| {
                let mut k = k.clone(); k.push(f.clone()); k
            })).collect();
        }
        for k in keys { out.groups.entry(k).or_default().add(&vals); }
    }
    out
}

pub fn finish(p: &AggregatePlan, parts: Vec<FactPart>) -> AggregateResponse {
    let mut groups: HashMap<Key, Acc> = HashMap::new();
    let mut total = Acc::default();
    for part in parts {
        for (k, acc) in part.groups { groups.entry(k).or_default().merge(acc); }
        total.merge(part.total);
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    groups.sort_by_key(|(k, _)| k.iter().map(|l| (l.is_none(), l.clone())).collect::<Vec<_>>()); // blank last
    AggregateResponse {
        group_by: p.group_by.clone(), measures: p.names.clone(),
        groups: groups.into_iter().map(|(k, acc)| (k, acc.finish(p))).collect(),
        total: total.finish(p),
    }
}