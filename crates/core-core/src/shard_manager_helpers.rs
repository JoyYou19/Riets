use core_index::analyzer::text_analyzer::AnalyzerSet;
use core_index::document::IndexPolicy;
use core_index::lsm::IndexSnapshot;
use core_index::numeric_values::NumericValue;
use core_index::search::{SearchIndex, SearchNumeric};
use core_index::types::{DocId, XPathId};
use core_protocol::command_response_definitions::{
    SearchCommand, SortMode, SortModifier, SortOrderRequest,
};
use core_protocol::errors::{CorelamoError, DocFailure, FailReason};
use core_query::SearchHit;
use core_query::resolver::{FieldQuery, resolve_filters};
use core_storage::search_database::{DeleteReport, InsertReport, ReplaceReport};
use roaring::RoaringTreemap;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;
#[allow(
    clippy::cast_possible_truncation,
    reason = "a normalised 0..1 sort component: f32 precision is plenty"
)]
const fn narrow(value: f64) -> f32 {
    value as f32
}
#[derive(Debug)]
pub struct SortField {
    pub xpath: XPathId,
    pub order: SortOrderRequest,
    pub ratio: u8,
    pub is_bool: bool,
    pub modifier: SortModifier,
}

#[derive(Clone)]
pub struct ResolvedSort {
    pub mode: SortMode,
    pub fields: Arc<Vec<SortField>>,
}

pub(crate) trait WriteReport: Send + 'static {
    fn empty() -> Self;
    fn merge(&mut self, other: Self);
    fn failures_mut(&mut self) -> &mut Vec<DocFailure>;
}

impl WriteReport for InsertReport {
    fn empty() -> Self {
        Self {
            inserted: 0,
            failures: Vec::new(),
        }
    }
    fn merge(&mut self, other: Self) {
        self.inserted += other.inserted;
        self.failures.extend(other.failures);
    }
    fn failures_mut(&mut self) -> &mut Vec<DocFailure> {
        &mut self.failures
    }
}
impl WriteReport for ReplaceReport {
    fn empty() -> Self {
        Self {
            replaced: 0,
            failures: Vec::new(),
        }
    }
    fn merge(&mut self, other: Self) {
        self.replaced += other.replaced;
        self.failures.extend(other.failures);
    }
    fn failures_mut(&mut self) -> &mut Vec<DocFailure> {
        &mut self.failures
    }
}
impl WriteReport for DeleteReport {
    fn empty() -> Self {
        Self {
            deleted: 0,
            failures: Vec::new(),
        }
    }
    fn merge(&mut self, other: Self) {
        self.deleted += other.deleted;
        self.failures.extend(other.failures);
    }
    fn failures_mut(&mut self) -> &mut Vec<DocFailure> {
        &mut self.failures
    }
}

pub(crate) fn set_request_positions(failures: &mut [DocFailure], ids: &[(usize, String)]) {
    if failures.is_empty() {
        return;
    }
    let mut first_position: HashMap<&str, usize> = HashMap::new();
    for (position, id) in ids.iter().rev() {
        first_position.insert(id.as_str(), *position);
    }
    for failure in failures.iter_mut() {
        // the shard's index is the item's place in its own batch, which is ids[i]
        let by_index = failure
            .index
            .and_then(|i| ids.get(i))
            .map(|(position, _)| *position);
        let by_id = failure
            .id
            .as_deref()
            .and_then(|id| first_position.get(id).copied());
        failure.index = by_index.or(by_id);
    }
}
pub(crate) fn mark_all_failed(
    failures: &mut Vec<DocFailure>,
    ids: Vec<(usize, String)>,
    error: &CorelamoError,
) {
    let reason = error.to_string();
    failures.extend(ids.into_iter().map(|(position, id)| {
        DocFailure::new(
            Some(position),
            Some(id),
            FailReason::Internal(reason.clone()),
        )
    }));
}
fn cmp_desc(a: Option<NumericValue>, b: Option<NumericValue>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => y.cmp(&x),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cmp_asc(a: Option<NumericValue>, b: Option<NumericValue>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn apply_modifier(v: f64, m: SortModifier) -> f64 {
    match m {
        SortModifier::None => v,
        SortModifier::Log1p => v.ln_1p(),
        SortModifier::Sqrt => v.sqrt(),
    }
}

fn fold_min(a: Option<NumericValue>, b: Option<NumericValue>) -> Option<NumericValue> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        _ => a.or(b),
    }
}

fn fold_max(a: Option<NumericValue>, b: Option<NumericValue>) -> Option<NumericValue> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        _ => a.or(b),
    }
}

pub fn fold_sort_bounds(
    fields: &[SortField],
    per_shard: impl IntoIterator<Item = Vec<(Option<NumericValue>, Option<NumericValue>)>>,
) -> Vec<(Option<NumericValue>, Option<NumericValue>)> {
    let mut bounds: Vec<(Option<NumericValue>, Option<NumericValue>)> = fields
        .iter()
        .map(|f| {
            if f.is_bool {
                (Some(NumericValue::Int(0)), Some(NumericValue::Int(1)))
            } else {
                (None, None)
            }
        })
        .collect();

    for shard_bounds in per_shard {
        for ((field, slot), (min, max)) in fields.iter().zip(bounds.iter_mut()).zip(shard_bounds) {
            if field.is_bool {
                continue;
            }
            slot.0 = fold_min(slot.0, min);
            slot.1 = fold_max(slot.1, max);
        }
    }

    bounds
}

pub fn order_blended(
    items: &mut Vec<(SearchHit, Vec<Option<NumericValue>>)>,
    specs: &[SortField],
    bounds: &[(Option<NumericValue>, Option<NumericValue>)],
) {
    if items.is_empty() {
        return;
    }

    let total_ratio = specs
        .iter()
        .map(|s| f32::from(s.ratio))
        .sum::<f32>()
        .min(100.0);
    let relevance_weight = 100.0 - total_ratio;

    // tiers are ranked by their place among the (tier, level) pairs present, not by value.
    // Scores are compared within one pair only: named hits keep their BM25 while fused hits
    // carry RRF scores of at most 1
    let mut ranks: Vec<(u8, u8)> = items.iter().map(|(h, _)| (h.tier, h.level)).collect();
    ranks.sort_unstable();
    ranks.dedup();
    let last_rank = ranks.len().saturating_sub(1).max(1) as f32;
    let mut best_in_rank: HashMap<(u8, u8), f32> = HashMap::with_capacity(ranks.len());
    for (hit, _) in items.iter() {
        let best = best_in_rank.entry((hit.tier, hit.level)).or_insert(0.0);
        *best = best.max(hit.score);
    }

    let blends: Vec<f32> = items
        .iter()
        .map(|(hit, keys)| {
            //relevance is rank (tier) + score, both on 0..1
            let key = (hit.tier, hit.level);
            let position = ranks.binary_search(&key).unwrap_or(0) as f32;
            let rank_norm = 1.0 - position / last_rank; // 1.0 best tier, 0.0 worst
            let best = best_in_rank.get(&key).copied().unwrap_or(0.0);
            let score_norm = if best > 0.0 {
                (hit.score / best).clamp(0.0, 1.0)
            } else {
                0.0
            };

            //we do / 2 so that final relevance is [0...1] not [0....2]
            let relevance = f32::midpoint(rank_norm, score_norm) * relevance_weight;

            let mut field = 0.0f32;
            for (index, spec) in specs.iter().enumerate() {
                let component = match keys.get(index).copied().flatten() {
                    None => 0.0,
                    Some(v) => match bounds.get(index).copied() {
                        Some((Some(min), Some(max))) => {
                            let min = apply_modifier(min.as_f64(), spec.modifier);
                            let max = apply_modifier(max.as_f64(), spec.modifier);
                            let v = apply_modifier(v.as_f64(), spec.modifier);
                            if max > min {
                                let norm = narrow((v - min) / (max - min));
                                match spec.order {
                                    SortOrderRequest::Asc => 1.0 - norm,
                                    SortOrderRequest::Desc => norm,
                                }
                            } else {
                                1.0
                            }
                        }
                        _ => 1.0,
                    },
                };
                field = f32::mul_add(f32::from(spec.ratio), component, field);
            }
            relevance + field
        })
        .collect();

    let mut scored: Vec<_> = blends.into_iter().zip(items.drain(..)).collect();

    scored.sort_unstable_by(|(a_blend, (a, _)), (b_blend, (b, _))| {
        b_blend
            .total_cmp(a_blend)
            .then_with(|| a.doc_id.cmp(&b.doc_id))
    });
    *items = scored
        .into_iter()
        .map(|(blend, (mut hit, keys))| {
            hit.score = blend;
            (hit, keys)
        })
        .collect();
}

pub fn compile_filters(
    analyzers: &AnalyzerSet,
    command: &SearchCommand,
    policy: &IndexPolicy,
) -> Result<Option<Arc<HashMap<String, FieldQuery>>>, CorelamoError> {
    let Some(filters) = command.filters.as_ref() else {
        return Ok(None);
    };
    Ok(Some(Arc::new(resolve_filters(
        filters,
        analyzers,
        policy,
        command.wildcard_enabled,
    )?)))
}

pub fn resolve_sorts(
    command: &SearchCommand,
    policy: &IndexPolicy,
) -> Result<Option<ResolvedSort>, CorelamoError> {
    let Some(sort_cmd) = command.sort.as_ref() else {
        return Ok(None);
    };
    let fields_map = sort_cmd.sort_fields();
    if fields_map.is_empty() {
        return Ok(None);
    }

    let field_count = fields_map.len();
    let mut fields = Vec::with_capacity(field_count);
    let mut total_ratio: u32 = 0;

    for (name, spec) in fields_map {
        let field_pol = policy
            .field_by_path(name)
            .ok_or_else(|| CorelamoError::PathNotIndexed(name.clone()))?;

        if !field_pol.kind.is_numeric() && !field_pol.kind.is_bool() && !field_pol.kind.is_date() {
            return Err(CorelamoError::InvalidData(format!(
                "sorting by '{name}' is not supported yet (only numeric, bool or date fields)"
            )));
        }

        let ratio = match sort_cmd.mode {
            SortMode::Strict => 0,
            SortMode::Blend => {
                //sort optional
                let r = match spec.ratio {
                    Some(r) => r,
                    None if field_count == 1 => 40,
                    None => u8::try_from(100 / field_count.saturating_add(1)).unwrap_or(100),
                };
                if r > 100 {
                    return Err(CorelamoError::InvalidData(format!(
                        "sort ratio for '{name}' must be between 0 and 100"
                    )));
                }
                total_ratio += u32::from(r);
                if total_ratio > 100 {
                    return Err(CorelamoError::InvalidData(
                        "sort ratios must add up to at most 100 (the rest is relevance)".to_owned(),
                    ));
                }
                r
            }
        };

        fields.push(SortField {
            xpath: field_pol.xpath(policy),
            order: spec.order,
            ratio,
            is_bool: field_pol.kind.is_bool(),
            modifier: spec.modifier,
        });
    }
    Ok(Some(ResolvedSort {
        mode: sort_cmd.mode,
        fields: Arc::new(fields),
    }))
}

//strict: apply fields in declaration order, relevance is the final tiebreak.
pub fn order_strict(items: &mut [(SearchHit, Vec<Option<NumericValue>>)], specs: &[SortField]) {
    items.sort_unstable_by(|(left, left_values), (right, right_values)| {
        for (index, spec) in specs.iter().enumerate() {
            let comparison = compare_sort_values(
                left_values.get(index).copied().flatten(),
                right_values.get(index).copied().flatten(),
                spec.order,
            );
            if comparison != Ordering::Equal {
                return comparison;
            }
        }
        (left.tier, left.level)
            .cmp(&(right.tier, right.level))
            .then_with(|| right.score.total_cmp(&left.score))
            .then_with(|| left.doc_id.cmp(&right.doc_id))
    });
}
fn compare_sort_values(
    left: Option<NumericValue>,
    right: Option<NumericValue>,
    order: SortOrderRequest,
) -> Ordering {
    match order {
        SortOrderRequest::Desc => cmp_desc(left, right),
        SortOrderRequest::Asc => cmp_asc(left, right),
    }
}

/// The first `keep` of `matches` in strict sort order, chosen from all of them.
pub fn best_by_sort(
    snapshot: &IndexSnapshot,
    matches: &RoaringTreemap,
    sort_fields: &[SortField],
    keep: usize,
) -> Vec<(SearchHit, Vec<Option<NumericValue>>)> {
    let Some(first_field) = sort_fields.first() else {
        return Vec::new();
    };
    if keep == 0 {
        return Vec::new();
    }

    // 1. the first field's value for every match
    let mut first_values: Vec<(Option<NumericValue>, DocId)> = Vec::new();
    let mut without_value = matches.clone();
    if first_field.is_bool {
        for bool_value in [false, true] {
            let mut documents = RoaringTreemap::new();
            snapshot.union_bool_ids(first_field.xpath, bool_value, &mut documents);
            documents &= matches;
            without_value -= &documents;
            let sort_value = Some(NumericValue::Int(i64::from(bool_value)));
            first_values.extend(documents.iter().map(|document| (sort_value, document)));
        }
    } else {
        snapshot.for_each_doc_value(first_field.xpath, &mut |document, value| {
            if without_value.remove(document) {
                first_values.push((Some(value), document));
            }
        });
    }
    first_values.extend(without_value.iter().map(|document| (None, document)));

    // 2. keep the best, and everything tied with the last of them: the next field decides ties
    if first_values.len() > keep {
        let (_, last_kept, _) = first_values.select_nth_unstable_by(keep - 1, |left, right| {
            compare_sort_values(left.0, right.0, first_field.order)
        });
        let last_value = last_kept.0;
        first_values.retain(|(value, _)| {
            compare_sort_values(*value, last_value, first_field.order) != Ordering::Greater
        });
    }

    // 3. read the other fields only for those that are left
    let mut items: Vec<(SearchHit, Vec<Option<NumericValue>>)> = first_values
        .into_iter()
        .map(|(first_value, document)| {
            let mut sort_values = vec![first_value];
            sort_values.extend(sort_fields.iter().skip(1).map(|field| {
                if field.is_bool {
                    snapshot
                        .bool_value(field.xpath, document)
                        .map(|value| NumericValue::Int(i64::from(value)))
                } else {
                    snapshot.numeric_value(field.xpath, document)
                }
            }));
            let hit = SearchHit {
                doc_id: document,
                ..SearchHit::default()
            };
            (hit, sort_values)
        })
        .collect();
    order_strict(&mut items, sort_fields);
    if let Some(last_values) = items.get(keep - 1).map(|(_, values)| values.clone()) {
        let tied_after = items
            .iter()
            .skip(keep)
            .take_while(|(_, values)| *values == last_values)
            .count();
        items.truncate(keep + tied_after);
    }
    items
}
