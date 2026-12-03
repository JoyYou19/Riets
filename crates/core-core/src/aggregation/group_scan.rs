use ahash::HashMap;
use core_index::analyzer::Analyzer;
use core_index::lsm::IndexSnapshot;
use core_index::numeric_values::NumericValue;
use core_index::types::DocId;
use core_index::types::XPathId;
use roaring::RoaringTreemap;

use crate::aggregation::AggregatePlan;
use crate::aggregation::Dimensions;
use crate::aggregation::bucket_setup::LevelLookup;
use crate::aggregation::calendar;
use crate::aggregation::docs_or_all;
use crate::aggregation::measure_totals::MeasureTotals;
use crate::aggregation::plan::PlannedLevel;

/// Link keys of `docs`, sorted by document (several per document: one per array row).
fn link_pairs(
    snapshot: &IndexSnapshot,
    xpath: XPathId,
    docs: &RoaringTreemap,
) -> Vec<(DocId, i64)> {
    let mut pairs = Vec::new();
    snapshot.for_each_doc_value(xpath, &mut |doc, value| {
        if let NumericValue::Int(k) = value
            && docs.contains(doc)
        {
            pairs.push((doc, k));
        }
    });
    pairs.sort_unstable();
    pairs
}

/// One measure's values for `docs`, sorted by document.
fn measure_pairs(
    snapshot: &IndexSnapshot,
    xpath: XPathId,
    docs: &RoaringTreemap,
) -> Vec<(DocId, f64)> {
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
struct Cursor<T> {
    pairs: Vec<(DocId, T)>,
    at: usize,
}

impl<T> Cursor<T> {
    const fn new(pairs: Vec<(DocId, T)>) -> Self {
        Self { pairs, at: 0 }
    }

    /// The pairs of `doc`. Documents must be asked for in ascending order.
    fn take(&mut self, doc: DocId) -> &[(DocId, T)] {
        while self.pairs.get(self.at).is_some_and(|p| p.0 < doc) {
            self.at += 1;
        }
        let start = self.at;
        while self.pairs.get(self.at).is_some_and(|p| p.0 == doc) {
            self.at += 1;
        }
        self.pairs.get(start..self.at).unwrap_or_default()
    }
}
#[derive(Default)]
pub struct FactPart {
    pub(crate) groups: HashMap<u64, MeasureTotals>,
    pub(crate) total: MeasureTotals,
}
#[allow(clippy::cast_possible_truncation)]
pub fn fact_part(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
) -> FactPart {
    let docs = docs_or_all(snapshot, analyzer, plan.filters.as_ref());
    let mut links: Vec<Cursor<i64>> = plan
        .links
        .iter()
        .map(|l| Cursor::new(link_pairs(snapshot, l.link, &docs)))
        .collect();
    let mut measures: Vec<Option<Cursor<f64>>> = plan
        .measures
        .iter()
        .map(|(_, xpath)| xpath.map(|x| Cursor::new(measure_pairs(snapshot, x, &docs))))
        .collect();

    // buffers reused for every document: no allocation per movie
    let mut out = FactPart::default();
    let mut values: Vec<Option<f64>> = vec![None; plan.measures.len()];
    let mut doc_keys: Vec<Vec<i64>> = vec![Vec::new(); links.len()];
    let mut label_numbers_per_level: Vec<Vec<u32>> = vec![Vec::new(); plan.groups.len()];
    let mut codes: Vec<u64> = Vec::new();
    let mut histogram_cursors: Vec<Option<Cursor<f64>>> = plan
        .groups
        .iter()
        .map(|planned_level| match planned_level {
            PlannedLevel::Histogram { field, .. } | PlannedLevel::DateHistogram { field, .. } => {
                Some(Cursor::new(measure_pairs(snapshot, *field, &docs)))
            }
            _ => None,
        })
        .collect();
    let segment_bitmaps: Vec<Option<Vec<RoaringTreemap>>> = plan
        .groups
        .iter()
        .map(|planned_level| match planned_level {
            PlannedLevel::Segments { segments } => Some(
                segments
                    .iter()
                    .map(|(_, segment_filters)| {
                        docs_or_all(snapshot, analyzer, Some(segment_filters))
                    })
                    .collect(),
            ),
            _ => None,
        })
        .collect();
    'docs: for doc in &docs {
        for (cursor, keys) in links.iter_mut().zip(&mut doc_keys) {
            keys.clear();
            keys.extend(cursor.take(doc).iter().map(|pair| pair.1));
        }
        // filter through a link: one row must point at an allowed target
        for (keys, allowed) in doc_keys.iter().zip(&dimensions.allowed) {
            if let Some(allowed) = allowed
                && !keys.iter().any(|k| allowed.contains(k))
            {
                continue 'docs;
            }
        }
        for (slot, cursor) in values.iter_mut().zip(&mut measures) {
            *slot = cursor
                .as_mut()
                .and_then(|c| c.take(doc).first().map(|pair| pair.1));
        }
        out.total.add_document(&values);

        // this movie's label numbers per group (same-link filter limits them)
        for (
            (((planned_level, level_lookup), label_numbers), histogram_cursor),
            segment_bitmap_list,
        ) in plan
            .groups
            .iter()
            .zip(&dimensions.lookups)
            .zip(&mut label_numbers_per_level)
            .zip(&mut histogram_cursors)
            .zip(&segment_bitmaps)
        {
            label_numbers.clear();
            match (planned_level, level_lookup) {
                (
                    PlannedLevel::LinkedLabel { link, .. },
                    LevelLookup::Labels(label_numbers_by_target_key),
                ) => {
                    let allowed_keys = dimensions.allowed.get(*link).and_then(Option::as_ref);
                    for target_key in doc_keys.get(*link).into_iter().flatten() {
                        if allowed_keys.is_none_or(|allowed| allowed.contains(target_key))
                            && let Some(numbers) = label_numbers_by_target_key.get(target_key)
                        {
                            label_numbers.extend_from_slice(numbers);
                        }
                    }
                }
                (
                    PlannedLevel::Histogram { .. },
                    LevelLookup::Histogram {
                        first_bucket,
                        interval,
                    },
                ) => {
                    if let Some(cursor) = histogram_cursor {
                        for (_, value) in cursor.take(doc) {
                            let bucket = (value / interval).floor() as i64;
                            // + 1 because number 0 is the blank bucket
                            if let Ok(bucket_number) = u32::try_from(bucket - first_bucket + 1) {
                                label_numbers.push(bucket_number);
                            }
                        }
                    }
                }
                (
                    PlannedLevel::DateHistogram { .. },
                    LevelLookup::DateHistogram {
                        first_bucket,
                        unit,
                        timezone,
                    },
                ) => {
                    if let Some(cursor) = histogram_cursor {
                        for (_, value) in cursor.take(doc) {
                            if let Some(bucket) =
                                calendar::bucket_index(*value as i64, *unit, *timezone)
                                && let Ok(bucket_number) = u32::try_from(bucket - first_bucket + 1)
                            {
                                label_numbers.push(bucket_number);
                            }
                        }
                    }
                }
                (PlannedLevel::Segments { .. }, LevelLookup::Segments) => {
                    if let Some(bitmaps) = segment_bitmap_list {
                        for (segment_position, segment_documents) in bitmaps.iter().enumerate() {
                            if segment_documents.contains(doc)
                                && let Ok(bucket_number) = u32::try_from(segment_position + 1)
                            {
                                label_numbers.push(bucket_number);
                            }
                        }
                    }
                }
                (PlannedLevel::Range { ranges, .. }, LevelLookup::Range) => {
                    if let Some(cursor) = histogram_cursor {
                        for (_, value) in cursor.take(doc) {
                            for (range_position, range) in ranges.iter().enumerate() {
                                let above_from = range.from.is_none_or(|from| *value >= from);
                                let below_to = range.to.is_none_or(|to| *value < to);
                                if above_from
                                    && below_to
                                    && let Ok(bucket_number) = u32::try_from(range_position + 1)
                                {
                                    label_numbers.push(bucket_number);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            label_numbers.sort_unstable();
            label_numbers.dedup();
            if label_numbers.is_empty() {
                label_numbers.push(0);
            }
        }
        // every combination of one label per group, as one number
        codes.clear();
        codes.push(0);
        for (labels, stride) in label_numbers_per_level.iter().zip(&dimensions.strides) {
            codes = codes
                .iter()
                .flat_map(|code| labels.iter().map(move |id| code + u64::from(*id) * stride))
                .collect();
        }
        for code in &codes {
            out.groups.entry(*code).or_default().add_document(&values);
        }
    }
    out
}
