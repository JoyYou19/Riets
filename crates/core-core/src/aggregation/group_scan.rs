use ahash::HashMap;
use ahash::HashSet;
use core_index::analyzer::Analyzer;
use core_index::lsm::IndexSnapshot;
use core_index::types::DocId;
use core_index::types::XPathId;
use roaring::RoaringTreemap;

use crate::aggregation::AggregatePlan;
use crate::aggregation::Dimensions;
use crate::aggregation::MAX_KEPT_VALUES;
use crate::aggregation::bucket_setup::BucketRule;
use crate::aggregation::calendar;
use crate::aggregation::docs_or_all;
use crate::aggregation::edge_projection::EdgeProjection;
use crate::aggregation::measure_totals::DocumentValues;
use crate::aggregation::measure_totals::MeasureTotals;
use crate::aggregation::plan::MeasureSource;
use crate::aggregation::plan::PlannedLevel;
use crate::aggregation::time_scan::TimeScanSetup;

enum MeasurePairs {
    Values(Vec<(DocId, f64)>),
    RowCounts(Vec<(DocId, u64)>),
    Distinct(Vec<(DocId, u64)>),
    Targets(usize),
    Ordered {
        values: Vec<(DocId, f64)>,
        by: Vec<(DocId, f64)>,
    },
}
enum MeasureCursor<'pairs> {
    Values(Cursor<'pairs, f64>),
    RowCounts(Cursor<'pairs, u64>),
    Distinct(Cursor<'pairs, u64>),
    Targets(usize),
    Ordered {
        values: Cursor<'pairs, f64>,
        by: Cursor<'pairs, f64>,
    },
}
#[derive(Default)]
pub struct FactPart {
    pub(crate) groups: HashMap<u64, MeasureTotals>,
    pub(crate) total: MeasureTotals,
    /// per level: documents per label number (only `terms` levels; empty otherwise)
    pub(crate) documents_per_label: Vec<Vec<u64>>,
    pub(crate) subtotals: Vec<HashMap<u64, MeasureTotals>>,
    pub(crate) too_many_kept_values: bool,
}

const fn text_ahasher() -> ahash::RandomState {
    ahash::RandomState::with_seeds(0x5eed_0001, 0x5eed_0002, 0x5eed_0003, 0x5eed_0004)
}
/// distinct_count of a text field: (document, hash of each exact value), sorted, repeats removed.
/// Each part's dictionary is hashed once, not once per document.
fn distinct_text_pairs(
    snapshot: &IndexSnapshot,
    field: XPathId,
    documents: &RoaringTreemap,
) -> Vec<(DocId, u64)> {
    let hasher = text_ahasher();
    let mut pairs = Vec::new();
    for part in snapshot.text_parts(field) {
        let hash_by_value_number: Vec<u64> = (0..part.value_count())
            .map(|value_number| {
                part.value_of(u32::try_from(value_number).unwrap_or(u32::MAX))
                    .map_or(0, |value| hasher.hash_one(value))
            })
            .collect();
        part.for_each_document_number(&mut |document, value_number| {
            if documents.contains(document)
                && let Some(&hash) = hash_by_value_number.get(value_number as usize)
            {
                pairs.push((document, hash));
            }
        });
    }
    pairs.sort_unstable();
    pairs.dedup();
    pairs
}

/// distinct_count of a number or date field: every value's bits; -0.0 and 0.0 are one value.
fn distinct_number_pairs(
    snapshot: &IndexSnapshot,
    xpath: XPathId,
    documents: &RoaringTreemap,
) -> Vec<(DocId, u64)> {
    let mut pairs: Vec<(DocId, u64)> = field_value_pairs(snapshot, xpath, documents)
        .into_iter()
        .map(|(document, value)| (document, (value + 0.0).to_bits()))
        .collect();
    pairs.dedup(); // already sorted by document; equal values of one document are next to each other only if sorted
    pairs
}
/// One numeric field's values for `documents`, sorted by document.
fn field_value_pairs(
    snapshot: &IndexSnapshot,
    xpath: XPathId,
    documents: &RoaringTreemap,
) -> Vec<(DocId, f64)> {
    let mut pairs = Vec::new();
    snapshot.for_each_doc_value(xpath, &mut |document, value| {
        if documents.contains(document) {
            pairs.push((document, value.as_f64()));
        }
    });
    pairs.sort_unstable_by_key(|pair| pair.0);
    pairs
}

/// Not in the top N: the document has a value, but no group for it at this level.
const OUTSIDE_TOP: u32 = u32::MAX;

/// (document, label number) for `documents`, sorted, repeats removed. Each part's numbers
/// are translated to label numbers once, through one table per part.
fn terms_label_pairs(
    snapshot: &IndexSnapshot,
    field: XPathId,
    label_number_of_value: &HashMap<Box<str>, u32>,
    documents: &RoaringTreemap,
) -> Vec<(DocId, u32)> {
    let mut pairs = Vec::new();
    for part in snapshot.text_parts(field) {
        let label_number_by_value_number: Vec<u32> = (0..part.value_count())
            .map(|value_number| {
                part.value_of(u32::try_from(value_number).unwrap_or(u32::MAX))
                    .and_then(|value| label_number_of_value.get(value).copied())
                    .unwrap_or(OUTSIDE_TOP)
            })
            .collect();
        part.for_each_document_number(&mut |document, value_number| {
            if documents.contains(document) {
                let label_number = label_number_by_value_number
                    .get(value_number as usize)
                    .copied()
                    .unwrap_or(OUTSIDE_TOP);
                pairs.push((document, label_number));
            }
        });
    }
    pairs.sort_unstable();
    pairs.dedup();
    pairs
}
/// Walks sorted (document, value) pairs alongside documents taken in ascending order.
struct Cursor<'pairs, T> {
    pairs: &'pairs [(DocId, T)],
    position: usize,
}

impl<'pairs, T> Cursor<'pairs, T> {
    const fn new(pairs: &'pairs [(DocId, T)]) -> Self {
        Self { pairs, position: 0 }
    }

    /// The pairs of `document`. Documents must be asked for in ascending order.
    fn take(&mut self, document: DocId) -> &'pairs [(DocId, T)] {
        while self
            .pairs
            .get(self.position)
            .is_some_and(|pair| pair.0 < document)
        {
            self.position += 1;
        }
        let start = self.position;
        while self
            .pairs
            .get(self.position)
            .is_some_and(|pair| pair.0 == document)
        {
            self.position += 1;
        }
        self.pairs.get(start..self.position).unwrap_or_default()
    }
}

#[allow(clippy::cast_possible_truncation)]
pub fn fact_part(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
    projections: &[EdgeProjection],
    shard_index: usize,
    allowed: Option<&RoaringTreemap>,
    time_scan: Option<&TimeScanSetup>,
) -> FactPart {
    let filters = time_scan.map_or(plan.filters.as_ref(), |setup| setup.filters.as_ref());
    let mut documents = docs_or_all(snapshot, analyzer, filters);
    let moved_date_level = time_scan.map(|setup| (setup.time_scan.date_level(), setup.date_move));
    if let Some(allowed) = allowed {
        documents &= allowed;
    }
    // edges of this shard, one cursor per relationship type in plan.relations
    let mut relation_cursors: Vec<Cursor<'_, i64>> = projections
        .iter()
        .map(|projection| {
            Cursor::new(
                projection
                    .pairs_by_shard
                    .get(shard_index)
                    .map_or(&[][..], Vec::as_slice),
            )
        })
        .collect();
    let existing_targets_per_relation: Vec<Option<HashSet<i64>>> = (0..projections.len())
    .map(|relation| {
        let used = plan.measures.iter().any(|planned_measure| {
            matches!(planned_measure.source, MeasureSource::DistinctTargets(position) if position == relation)
        });
        used.then(|| {
            projections[relation]
                .targets_by_shard
                .iter()
                .flatten()
                .map(|&(_, target_number)| target_number)
                .collect()
        })
    })
    .collect();
    let measure_pair_lists: Vec<Option<MeasurePairs>> = plan
        .measures
        .iter()
        .map(|planned_measure| match planned_measure.source {
            MeasureSource::Documents => None,
            MeasureSource::Values(xpath) => Some(MeasurePairs::Values(field_value_pairs(
                snapshot, xpath, &documents,
            ))),
            MeasureSource::ArrayRows(xpath) => Some(MeasurePairs::RowCounts(
                snapshot
                    .array_row_counts(xpath)
                    .into_iter()
                    .filter(|(document, _)| documents.contains(*document))
                    .collect(),
            )),
            MeasureSource::DistinctNumbers(xpath) => Some(MeasurePairs::Distinct(
                distinct_number_pairs(snapshot, xpath, &documents),
            )),

            MeasureSource::DistinctTexts(xpath) => Some(MeasurePairs::Distinct(
                distinct_text_pairs(snapshot, xpath, &documents),
            )),
            MeasureSource::DistinctTargets(relation) => Some(MeasurePairs::Targets(relation)),
            MeasureSource::Ordered { value, by } => Some(MeasurePairs::Ordered {
                values: field_value_pairs(snapshot, value, &documents),
                by: field_value_pairs(snapshot, by, &documents),
            }),
            MeasureSource::KeptValues(_) => None,
        })
        .collect();
    let kept_value_pair_lists: Vec<Vec<(DocId, f64)>> = plan
        .kept_value_lists
        .iter()
        .map(|list| field_value_pairs(snapshot, list.field, &documents))
        .collect();
    let mut kept_value_cursors: Vec<Cursor<'_, f64>> = kept_value_pair_lists
        .iter()
        .map(|pairs| Cursor::new(pairs))
        .collect();
    let mut measure_cursors: Vec<Option<MeasureCursor<'_>>> = measure_pair_lists
        .iter()
        .map(|pairs| {
            pairs.as_ref().map(|pairs| match pairs {
                MeasurePairs::Values(values) => MeasureCursor::Values(Cursor::new(values)),
                MeasurePairs::RowCounts(row_counts) => {
                    MeasureCursor::RowCounts(Cursor::new(row_counts))
                }
                MeasurePairs::Distinct(pairs) => MeasureCursor::Distinct(Cursor::new(pairs)),
                MeasurePairs::Targets(relation) => MeasureCursor::Targets(*relation),
                MeasurePairs::Ordered { values, by } => MeasureCursor::Ordered {
                    values: Cursor::new(values),
                    by: Cursor::new(by),
                },
            })
        })
        .collect();
    let terms_pair_lists: Vec<Option<Vec<(DocId, u32)>>> = plan
        .groups
        .iter()
        .zip(&dimensions.lookups)
        .map(
            |(planned_level, level_lookup)| match (planned_level, level_lookup) {
                (
                    PlannedLevel::Terms { field, .. },
                    BucketRule::Terms {
                        label_number_of_value,
                    },
                ) => Some(terms_label_pairs(
                    snapshot,
                    *field,
                    label_number_of_value,
                    &documents,
                )),
                _ => None,
            },
        )
        .collect();
    let mut terms_cursors: Vec<Option<Cursor<'_, u32>>> = terms_pair_lists
        .iter()
        .map(|pairs| pairs.as_deref().map(Cursor::new))
        .collect();
    // values of the field a numeric level groups on (histogram, date histogram, range)
    let level_value_lists: Vec<Option<Vec<(DocId, f64)>>> = plan
        .groups
        .iter()
        .map(|planned_level| match planned_level {
            PlannedLevel::Histogram { field, .. }
            | PlannedLevel::DateHistogram { field, .. }
            | PlannedLevel::AutoHistogram { field, .. }
            | PlannedLevel::AutoDateHistogram { field, .. }
            | PlannedLevel::Range { field, .. } => {
                Some(field_value_pairs(snapshot, *field, &documents))
            }
            PlannedLevel::Terms { .. }
            | PlannedLevel::Edges { .. }
            | PlannedLevel::Segments { .. } => None,
        })
        .collect();
    let mut level_value_cursors: Vec<Option<Cursor<'_, f64>>> = level_value_lists
        .iter()
        .map(|pairs| pairs.as_deref().map(Cursor::new))
        .collect();

    let segment_document_sets: Vec<Option<Vec<RoaringTreemap>>> = plan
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

    let measure_filter_documents: Vec<Option<RoaringTreemap>> = plan
        .measure_filters
        .iter()
        .map(|measure_filter| {
            measure_filter
                .filters
                .as_ref()
                .map(|filters| docs_or_all(snapshot, analyzer, Some(filters)))
        })
        .collect();
    // per measure filter: does the current document pass it (reused for every document)
    let mut measure_filter_passes: Vec<bool> = vec![true; plan.measure_filters.len()];
    // buffers reused for every document: no allocation per document
    let mut fact_part = FactPart::default();
    let subtotal_depths = if plan.subtotals {
        plan.groups.len().saturating_sub(1)
    } else {
        0
    };
    fact_part.subtotals = (0..subtotal_depths).map(|_| HashMap::default()).collect();
    fact_part.documents_per_label = plan
        .groups
        .iter()
        .enumerate()
        .map(|(level, planned_level)| match planned_level {
            PlannedLevel::Terms { .. } | PlannedLevel::Edges { .. } => {
                vec![0; dimensions.label_count(level)]
            }
            _ => Vec::new(),
        })
        .collect();
    let mut document_values: Vec<DocumentValues> =
        vec![DocumentValues::default(); plan.measures.len()];
    let mut distinct_values: Vec<Vec<u64>> = vec![Vec::new(); plan.measures.len()];
    let mut kept_values: Vec<Vec<f64>> = vec![Vec::new(); plan.kept_value_lists.len()];
    let mut target_numbers_per_relation: Vec<Vec<i64>> = vec![Vec::new(); relation_cursors.len()];

    let mut label_numbers_per_level: Vec<Vec<u32>> = vec![Vec::new(); plan.groups.len()];
    let mut group_codes: Vec<u64> = Vec::new();

    'documents: for document in &documents {
        for (cursor, target_numbers) in relation_cursors
            .iter_mut()
            .zip(&mut target_numbers_per_relation)
        {
            target_numbers.clear();
            target_numbers.extend(cursor.take(document).iter().map(|pair| pair.1));
        }

        // edge filter: at least one edge of that type must reach an allowed target
        for ((target_numbers, allowed_targets), planned_relation) in target_numbers_per_relation
            .iter()
            .zip(&dimensions.allowed)
            .zip(&plan.relations)
        {
            if planned_relation.for_measure {
                continue; // a measure's own edge filter: handled per measure below
            }
            if let Some(allowed_targets) = allowed_targets
                && !target_numbers
                    .iter()
                    .any(|target_number| allowed_targets.contains(target_number))
            {
                continue 'documents;
            }
        }
        // measure filters: never drop the document, only decide which measures count it
        for ((passes, measure_filter), filter_documents) in measure_filter_passes
            .iter_mut()
            .zip(&plan.measure_filters)
            .zip(&measure_filter_documents)
        {
            let passes_own_filter = filter_documents
                .as_ref()
                .is_none_or(|passing_documents| passing_documents.contains(document));
            // every edge filter of the measure: at least one edge reaches an allowed target
            let passes_edge_filters = measure_filter.relations.iter().all(|&relation| {
                let Some(allowed_targets) =
                    dimensions.allowed.get(relation).and_then(Option::as_ref)
                else {
                    return true;
                };
                target_numbers_per_relation
                    .get(relation)
                    .is_some_and(|target_numbers| {
                        target_numbers
                            .iter()
                            .any(|target_number| allowed_targets.contains(target_number))
                    })
            });
            *passes = passes_own_filter && passes_edge_filters;
        }

        for (((values, document_distinct_values), measure_cursor), planned_measure) in
            document_values
                .iter_mut()
                .zip(&mut distinct_values)
                .zip(&mut measure_cursors)
                .zip(&plan.measures)
        {
            document_distinct_values.clear();
            *values = match measure_cursor {
                None => DocumentValues {
                    counted: true,
                    ..DocumentValues::default()
                },
                Some(MeasureCursor::Values(cursor)) => {
                    DocumentValues::of(cursor.take(document).iter().map(|pair| pair.1))
                }
                Some(MeasureCursor::RowCounts(cursor)) => {
                    let rows = cursor.take(document).first().map_or(0, |pair| pair.1);
                    DocumentValues {
                        counted: true,
                        first: (rows > 0).then_some(rows as f64),
                        minimum: rows as f64,
                        maximum: rows as f64,
                        value_count: rows,
                        ordered: None,
                    }
                }
                Some(MeasureCursor::Distinct(cursor)) => {
                    document_distinct_values
                        .extend(cursor.take(document).iter().map(|pair| pair.1));
                    DocumentValues {
                        counted: true,
                        ..DocumentValues::default()
                    }
                }
                Some(MeasureCursor::Targets(relation)) => {
                    let existing_targets = existing_targets_per_relation[*relation].as_ref();
                    document_distinct_values.extend(
                        target_numbers_per_relation[*relation]
                            .iter()
                            .filter(|target_number| {
                                existing_targets
                                    .is_some_and(|targets| targets.contains(target_number))
                            })
                            .map(|&target_number| target_number as u64),
                    );
                    DocumentValues {
                        counted: true,
                        ..DocumentValues::default()
                    }
                }
                Some(MeasureCursor::Ordered { values, by }) => {
                    let document_value = values.take(document).first().map(|pair| pair.1);
                    let document_by = by.take(document).first().map(|pair| pair.1);
                    DocumentValues {
                        counted: true,
                        ordered: document_by.zip(document_value),
                        ..DocumentValues::default()
                    }
                }
            };
            // read the cursor first either way, so it stays in step with the documents
            if planned_measure
                .filter
                .is_some_and(|filter_position| !measure_filter_passes[filter_position])
            {
                *values = DocumentValues::default();
                document_distinct_values.clear();
            }
        }
        for ((document_kept_values, cursor), list) in kept_values
            .iter_mut()
            .zip(&mut kept_value_cursors)
            .zip(&plan.kept_value_lists)
        {
            document_kept_values.clear();
            document_kept_values.extend(cursor.take(document).iter().map(|pair| pair.1));
            // read the cursor first either way, so it stays in step with the documents
            if list
                .filter
                .is_some_and(|filter_position| !measure_filter_passes[filter_position])
            {
                document_kept_values.clear();
            }
        }

        let mut first_level_outside_top: Option<usize> = None;
        let mut moved_date_outside_buckets = false;
        // this document's label numbers per level
        for (
            level_index,
            (
                (
                    (((planned_level, level_lookup), label_numbers), level_value_cursor),
                    segment_documents,
                ),
                terms_cursor,
            ),
        ) in plan
            .groups
            .iter()
            .zip(&dimensions.lookups)
            .zip(&mut label_numbers_per_level)
            .zip(&mut level_value_cursors)
            .zip(&segment_document_sets)
            .zip(&mut terms_cursors)
            .enumerate()
        {
            label_numbers.clear();
            match (planned_level, level_lookup) {
                (
                    PlannedLevel::Edges { relation, .. },
                    BucketRule::Labels(label_numbers_by_target),
                ) => {
                    // an edge filter on the same type also limits which targets give labels
                    let allowed_targets =
                        dimensions.allowed.get(*relation).and_then(Option::as_ref);
                    for target_number in target_numbers_per_relation
                        .get(*relation)
                        .into_iter()
                        .flatten()
                    {
                        if allowed_targets.is_none_or(|allowed| allowed.contains(target_number))
                            && let Some(target_label_numbers) =
                                label_numbers_by_target.get(target_number)
                        {
                            label_numbers.extend_from_slice(target_label_numbers);
                        }
                    }
                }
                (
                    PlannedLevel::Histogram { .. } | PlannedLevel::AutoHistogram { .. },
                    BucketRule::Histogram {
                        first_bucket,
                        interval,
                    },
                ) => {
                    if let Some(cursor) = level_value_cursor {
                        for (_, value) in cursor.take(document) {
                            let bucket = (value / interval).floor() as i64;
                            // + 1 because number 0 is the blank bucket
                            if let Ok(bucket_number) = u32::try_from(bucket - first_bucket + 1) {
                                label_numbers.push(bucket_number);
                            }
                        }
                    }
                }
                (
                    PlannedLevel::DateHistogram { .. } | PlannedLevel::AutoDateHistogram { .. },
                    BucketRule::DateHistogram {
                        first_bucket,
                        unit,
                        timezone,
                    },
                ) => {
                    if let Some(cursor) = level_value_cursor {
                        let document_pairs = cursor.take(document);
                        let moves_here =
                            moved_date_level.filter(|(date_level, _)| *date_level == level_index);
                        for (_, value) in document_pairs {
                            let moment = match moves_here {
                                Some((_, date_move)) => date_move.moved(*value as i64, *timezone),
                                None => Some(*value as i64),
                            };
                            if let Some(bucket) = moment
                                .and_then(|moment| calendar::bucket_index(moment, *unit, *timezone))
                                && let Ok(bucket_number) = u32::try_from(bucket - first_bucket + 1)
                                && (1..dimensions.label_count(level_index))
                                    .contains(&(bucket_number as usize))
                            {
                                label_numbers.push(bucket_number);
                            }
                        }
                        // dates, but none in a bucket: a moved date before the first or after the last
                        if label_numbers.is_empty() && !document_pairs.is_empty() {
                            moved_date_outside_buckets = moves_here.is_some();
                            first_level_outside_top.get_or_insert(level_index);
                        }
                    }
                }
                (PlannedLevel::Segments { .. }, BucketRule::Segments) => {
                    if let Some(segment_sets) = segment_documents {
                        for (segment_position, segment_set) in segment_sets.iter().enumerate() {
                            if segment_set.contains(document)
                                && let Ok(bucket_number) = u32::try_from(segment_position + 1)
                            {
                                label_numbers.push(bucket_number);
                            }
                        }
                    }
                }
                (PlannedLevel::Range { ranges, .. }, BucketRule::Range) => {
                    if let Some(cursor) = level_value_cursor {
                        for (_, value) in cursor.take(document) {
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
                (PlannedLevel::Terms { .. }, BucketRule::Terms { .. }) => {
                    if let Some(cursor) = terms_cursor {
                        let document_pairs = cursor.take(document);
                        label_numbers.extend(
                            document_pairs
                                .iter()
                                .map(|pair| pair.1)
                                .filter(|&label_number| label_number != OUTSIDE_TOP),
                        );
                        // has values, none in the top N: no group until CHA-490 adds "Other"
                        if label_numbers.is_empty() && !document_pairs.is_empty() {
                            first_level_outside_top.get_or_insert(level_index);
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
        // no date filter says what the extra scan covers: a document that lands in no bucket is left out
        if moved_date_outside_buckets && time_scan.is_some_and(|setup| setup.skip_outside_buckets) {
            continue 'documents;
        }
        fact_part
            .total
            .add_document(&document_values, &distinct_values, &kept_values);
        if fact_part.total.kept_value_count() > MAX_KEPT_VALUES {
            fact_part.too_many_kept_values = true;
            break 'documents;
        }
        if first_level_outside_top.is_none() {
            for (label_numbers, documents_per_label) in label_numbers_per_level
                .iter()
                .zip(&mut fact_part.documents_per_label)
            {
                for &label_number in label_numbers {
                    if let Some(count) = documents_per_label.get_mut(label_number as usize) {
                        *count += 1;
                    }
                }
            }
        }
        // every combination of one label per level, as one number
        group_codes.clear();
        group_codes.push(0);
        for (level, (label_numbers, stride)) in label_numbers_per_level
            .iter()
            .zip(&dimensions.strides)
            .enumerate()
        {
            // group_codes now holds this document's codes for the levels before `level`: its parent groups
            if let Some(subtotals_at_depth) = level
                .checked_sub(1)
                .and_then(|depth| fact_part.subtotals.get_mut(depth))
            {
                for parent_code in &group_codes {
                    subtotals_at_depth
                        .entry(*parent_code)
                        .or_default()
                        .add_document(&document_values, &distinct_values, &kept_values);
                }
            }
            if first_level_outside_top == Some(level) {
                break; // its parent rows are counted; no group below this level
            }
            group_codes = group_codes
                .iter()
                .flat_map(|group_code| {
                    label_numbers
                        .iter()
                        .map(move |label_number| group_code + u64::from(*label_number) * stride)
                })
                .collect();
        }
        if first_level_outside_top.is_none() {
            for group_code in &group_codes {
                fact_part
                    .groups
                    .entry(*group_code)
                    .or_default()
                    .add_document(&document_values, &distinct_values, &kept_values);
            }
        }
    }
    fact_part
}
