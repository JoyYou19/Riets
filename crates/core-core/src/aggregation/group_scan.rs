


use ahash::HashMap;
use core_index::analyzer::Analyzer;
use core_index::lsm::IndexSnapshot;
use core_index::numeric_values::NumericValue;
use core_index::types::DocId;
use core_index::types::XPathId;
use roaring::RoaringTreemap;

use crate::aggregation::Dimensions;
use crate::aggregation::AggregatePlan;
use crate::aggregation::docs_or_all;
use crate::aggregation::measure_totals::MeasureTotals;



/// Link keys of `docs`, sorted by document (several per document: one per array row).
fn link_pairs(snapshot: &IndexSnapshot, xpath: XPathId, docs: &RoaringTreemap) -> Vec<(DocId, i64)> {
    let mut pairs = Vec::new();
    snapshot.for_each_doc_value(xpath, &mut |doc, value| {
        if let NumericValue::Int(k) = value && docs.contains(doc) {
            pairs.push((doc, k));
        }
    });
    pairs.sort_unstable();
    pairs
}

/// One measure's values for `docs`, sorted by document.
fn measure_pairs(snapshot: &IndexSnapshot, xpath: XPathId, docs: &RoaringTreemap) -> Vec<(DocId, f64)> {
    let mut pairs = Vec::new();
    snapshot.for_each_doc_value(xpath, &mut |doc, value| {
        if docs.contains(doc) {
            pairs.push((doc, value.as_f64()));
        }
    });
    pairs.sort_unstable_by_key(|pair| pair.0);
    pairs
}


/// Walks sorted (doc, value) pairs alongside documents taken in ascending order.
struct Cursor<T> { pairs: Vec<(DocId, T)>, at: usize }

impl<T> Cursor<T> {
    const fn new(pairs: Vec<(DocId, T)>) -> Self { Self { pairs, at: 0 } }

    /// The pairs of `doc`. Documents must be asked for in ascending order.
    fn take(&mut self, doc: DocId) -> &[(DocId, T)] {
        while self.pairs.get(self.at).is_some_and(|p| p.0 < doc) { self.at += 1; }
        let start = self.at;
        while self.pairs.get(self.at).is_some_and(|p| p.0 == doc) { self.at += 1; }
        self.pairs.get(start..self.at).unwrap_or_default()
    }
}
#[derive(Default)]
pub struct FactPart { pub(crate) groups: HashMap<u64, MeasureTotals>, pub(crate) total: MeasureTotals }

pub fn fact_part(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
) -> FactPart {
    let docs = docs_or_all(snapshot, analyzer, plan.filters.as_ref());
    let mut links: Vec<Cursor<i64>> = plan.links.iter()
        .map(|l| Cursor::new(link_pairs(snapshot, l.link, &docs)))
        .collect();
    let mut measures: Vec<Option<Cursor<f64>>> = plan.measures.iter()
        .map(|(_, xpath)| xpath.map(|x| Cursor::new(measure_pairs(snapshot, x, &docs))))
        .collect();

    // buffers reused for every document: no allocation per movie
    let mut out = FactPart::default();
    let mut values: Vec<Option<f64>> = vec![None; plan.measures.len()];
    let mut doc_keys: Vec<Vec<i64>> = vec![Vec::new(); links.len()];
    let mut found: Vec<Vec<u32>> = vec![Vec::new(); plan.groups.len()];
    let mut codes: Vec<u64> = Vec::new();

    'docs: for doc in &docs {
        for (cursor, keys) in links.iter_mut().zip(&mut doc_keys) {
            keys.clear();
            keys.extend(cursor.take(doc).iter().map(|pair| pair.1));
        }
        // filter through a link: one row must point at an allowed target
        for (keys, allowed) in doc_keys.iter().zip(&dimensions.allowed) {
            if let Some(allowed) = allowed && !keys.iter().any(|k| allowed.contains(k)) {
                continue 'docs;
            }
        }
        for (slot, cursor) in values.iter_mut().zip(&mut measures) {
            *slot = cursor.as_mut().and_then(|c| c.take(doc).first().map(|pair| pair.1));
        }
        out.total.add_document(&values);

        // this movie's label numbers per group (same-link filter limits them)
        for (((link, _), ids), labels) in plan.groups.iter().zip(&dimensions.ids).zip(&mut found) {
            labels.clear();
            let allowed = dimensions.allowed.get(*link).and_then(Option::as_ref);
            for k in doc_keys.get(*link).into_iter().flatten() {
                if allowed.is_none_or(|a| a.contains(k)) && let Some(list) = ids.get(k) {
                    labels.extend_from_slice(list);
                }
            }
            labels.sort_unstable();
            labels.dedup();                          // once per group
            if labels.is_empty() { labels.push(0); } // blank
        }
        // every combination of one label per group, as one number
        codes.clear();
        codes.push(0);
        for (labels, stride) in found.iter().zip(&dimensions.strides) {
            codes = codes.iter()
                .flat_map(|code| labels.iter().map(move |id| code + u64::from(*id) * stride))
                .collect();
        }
        for code in &codes {
            out.groups.entry(*code).or_default().add_document(&values);
        }
    }
    out
}