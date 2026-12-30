use ahash::{HashSet, HashSetExt};
use core_protocol::command_response_definitions::{MeasureSpec, MeasureValue, PercentileSpec};

use crate::aggregation::plan::MeasureSource;

use super::plan::AggregatePlan;

/// Smaller `by` first; on equal `by`, the smaller value.
fn is_earlier(candidate: (f64, f64), current: (f64, f64)) -> bool {
    candidate
        .0
        .total_cmp(&current.0)
        .then(candidate.1.total_cmp(&current.1))
        .is_lt()
}

fn keep_earliest(slot: &mut Option<(f64, f64)>, candidate: Option<(f64, f64)>) {
    if let Some(candidate) = candidate
        && slot.is_none_or(|current| is_earlier(candidate, current))
    {
        *slot = Some(candidate);
    }
}

fn keep_latest(slot: &mut Option<(f64, f64)>, candidate: Option<(f64, f64)>) {
    if let Some(candidate) = candidate
        && slot.is_none_or(|current| is_earlier(current, candidate))
    {
        *slot = Some(candidate);
    }
}
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn percentile_of(values: &[f64], percent: f64) -> Option<f64> {
    let last_index = values.len().checked_sub(1)?;
    let position = percent / 100.0 * last_index as f64;
    let lower_index = position.floor() as usize;
    let fraction = position - lower_index as f64;
    let mut selected = values.to_vec();
    let (_, lower, above) = selected.select_nth_unstable_by(lower_index, f64::total_cmp);
    let lower = *lower;
    if fraction == 0.0 {
        return Some(lower);
    }
    // the next value up: the smallest of everything above the lower one
    let upper = above
        .iter()
        .copied()
        .min_by(f64::total_cmp)
        .unwrap_or(lower);
    Some(f64::mul_add(upper - lower, fraction, lower))
}
/// A sum that keeps what f64 rounding drops (Kahan–Babuška / Neumaier), so a small value
/// next to a huge one isn't lost, also when shards are merged.
#[derive(Clone, Copy, Default)]
pub(crate) struct CompensatedSum {
    sum: f64,
    /// what rounding dropped so far, added back at the end
    compensation: f64,
}

impl CompensatedSum {
    pub(crate) fn add(&mut self, value: f64) {
        let new_sum = self.sum + value;
        self.compensation += if self.sum.abs() >= value.abs() {
            (self.sum - new_sum) + value
        } else {
            (value - new_sum) + self.sum
        };
        self.sum = new_sum;
    }

    /// Adds another shard's sum and its compensation.
    pub(crate) fn merge(&mut self, other: Self) {
        self.add(other.sum);
        self.compensation += other.compensation;
    }

    pub(crate) fn value(self) -> f64 {
        self.sum + self.compensation
    }
}
/// One document's values of one measure's field, summed up so a group can take them in.
#[derive(Clone, Copy, Default)]
pub(crate) struct DocumentValues {
    /// does this measure take in the document at all (false when the measure's filter rejects it)
    pub(crate) counted: bool,
    pub(crate) first: Option<f64>,
    pub(crate) minimum: f64,
    pub(crate) maximum: f64,
    pub(crate) value_count: u64,
    pub(crate) ordered: Option<(f64, f64)>,
}

impl DocumentValues {
    pub(crate) fn of(values: impl Iterator<Item = f64>) -> Self {
        let mut summary = Self {
            counted: true,
            first: None,
            minimum: f64::INFINITY,
            maximum: f64::NEG_INFINITY,
            value_count: 0,
            ordered: None,
        };
        for value in values {
            summary.first.get_or_insert(value);
            summary.minimum = summary.minimum.min(value);
            summary.maximum = summary.maximum.max(value);
            summary.value_count += 1;
        }
        summary
    }
}
/// Round 2, per shard: partial measures for one group (sums and counts, so shards add up).
#[derive(Clone, Default)]
pub struct MeasureTotals {
    /// per measure: documents it took in (all of the group's, or only those passing its filter)
    document_counts: Vec<u64>,
    value_counts: Vec<u64>,
    value_sums: Vec<CompensatedSum>,
    minimums: Vec<f64>,
    maximums: Vec<f64>,
    /// per measure: every value, array elements included
    row_counts: Vec<u64>,
    distinct_values: Vec<HashSet<u64>>,
    earliest: Vec<Option<(f64, f64)>>,
    latest: Vec<Option<(f64, f64)>>,
    kept_values: Vec<Vec<f64>>,
}

impl MeasureTotals {
    fn grow_to(&mut self, measure_count: usize) {
        self.document_counts.resize(measure_count, 0);
        self.value_counts.resize(measure_count, 0);
        self.value_sums
            .resize(measure_count, CompensatedSum::default());
        self.minimums.resize(measure_count, f64::INFINITY);
        self.maximums.resize(measure_count, f64::NEG_INFINITY);
        self.row_counts.resize(measure_count, 0);
        self.distinct_values
            .resize_with(measure_count, HashSet::new);
        self.earliest.resize(measure_count, None);
        self.latest.resize(measure_count, None);
    }
    pub(crate) fn add_document(
        &mut self,
        document_values: &[DocumentValues],
        distinct_values: &[Vec<u64>],
        kept_values: &[Vec<f64>],
    ) {
        self.grow_to(document_values.len());
        if self.kept_values.len() < kept_values.len() {
            self.kept_values.resize_with(kept_values.len(), Vec::new);
        }
        for (own_values, document_kept_values) in self.kept_values.iter_mut().zip(kept_values) {
            own_values.extend_from_slice(document_kept_values);
        }
        for (position, values) in document_values.iter().enumerate() {
            if !values.counted {
                continue;
            }
            self.document_counts[position] += 1;
            if let Some(document_distinct_values) = distinct_values.get(position)
                && self.distinct_values[position].len() <= super::MAX_DISTINCT_VALUES
            {
                self.distinct_values[position].extend(document_distinct_values.iter().copied());
            }
            keep_earliest(&mut self.earliest[position], values.ordered);
            keep_latest(&mut self.latest[position], values.ordered);
            let Some(first) = values.first else { continue };
            self.value_counts[position] += 1;
            self.value_sums[position].add(first);
            self.minimums[position] = self.minimums[position].min(values.minimum);
            self.maximums[position] = self.maximums[position].max(values.maximum);
            self.row_counts[position] += values.value_count;
        }
    }

    pub(crate) fn merge(&mut self, mut other: Self) {
        self.grow_to(other.value_counts.len().max(self.value_counts.len()));

        for position in 0..other.value_counts.len() {
            self.value_counts[position] += other.value_counts[position];
            self.value_sums[position].merge(other.value_sums[position]);
            self.minimums[position] = self.minimums[position].min(other.minimums[position]);
            self.maximums[position] = self.maximums[position].max(other.maximums[position]);
            self.row_counts[position] += other.row_counts[position];
            self.document_counts[position] += other.document_counts[position];
            let other_set = std::mem::take(&mut other.distinct_values[position]);
            let own_set = &mut self.distinct_values[position];
            keep_earliest(&mut self.earliest[position], other.earliest[position]);
            keep_latest(&mut self.latest[position], other.latest[position]);
            let smaller = if other_set.len() > own_set.len() {
                std::mem::replace(own_set, other_set)
            } else {
                other_set
            };
            if own_set.len() <= super::MAX_DISTINCT_VALUES {
                own_set.extend(smaller);
            }
        }
        if self.kept_values.len() < other.kept_values.len() {
            self.kept_values
                .resize_with(other.kept_values.len(), Vec::new);
        }
        for (own_values, mut other_values) in self.kept_values.iter_mut().zip(other.kept_values) {
            // add the shorter list to the longer one
            if other_values.len() > own_values.len() {
                std::mem::swap(own_values, &mut other_values);
            }
            own_values.extend_from_slice(&other_values);
        }
    }

    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn finish(&self, plan: &AggregatePlan) -> Vec<MeasureValue> {
        plan.measures
            .iter()
            .enumerate()
            .map(|(measure_position, planned_measure)| {
                let value_count = self
                    .value_counts
                    .get(measure_position)
                    .copied()
                    .unwrap_or(0);
                let value_sum = self
                    .value_sums
                    .get(measure_position)
                    .map_or(0.0, |sum| sum.value());
                let document_count = self
                    .document_counts
                    .get(measure_position)
                    .copied()
                    .unwrap_or(0);
                match (&planned_measure.spec, &planned_measure.source) {
                    (MeasureSpec::Count(_), MeasureSource::Documents) => {
                        MeasureValue::Count(document_count)
                    }
                    (MeasureSpec::Count(_), _) => MeasureValue::Count(value_count),
                    (MeasureSpec::CountRows(_), _) => MeasureValue::Count(
                        self.row_counts.get(measure_position).copied().unwrap_or(0),
                    ),
                    (MeasureSpec::CountMissing(_), _) => {
                        MeasureValue::Count(document_count - value_count)
                    }
                    (MeasureSpec::DistinctCount(_), _) => MeasureValue::Count(
                        self.distinct_values
                            .get(measure_position)
                            .map_or(0, |set| set.len() as u64),
                    ),
                    (MeasureSpec::First(_), _) => self
                        .earliest
                        .get(measure_position)
                        .copied()
                        .flatten()
                        .map_or(MeasureValue::Empty, |(_, value)| {
                            MeasureValue::Number(value)
                        }),
                    (MeasureSpec::Last(_), _) => self
                        .latest
                        .get(measure_position)
                        .copied()
                        .flatten()
                        .map_or(MeasureValue::Empty, |(_, value)| {
                            MeasureValue::Number(value)
                        }),
                    (
                        MeasureSpec::Median(_) | MeasureSpec::Percentile(_),
                        MeasureSource::KeptValues(list),
                    ) => {
                        let percent = match &planned_measure.spec {
                            MeasureSpec::Percentile(PercentileSpec { percent, .. }) => *percent,
                            _ => 50.0,
                        };
                        self.kept_values
                            .get(*list)
                            .and_then(|values| percentile_of(values, percent))
                            .map_or(MeasureValue::Empty, MeasureValue::Number)
                    }
                    _ if value_count == 0 => MeasureValue::Empty, // min, max, sum, avg of an empty group: null
                    (MeasureSpec::Sum(_), _) => MeasureValue::Number(value_sum),
                    (MeasureSpec::Avg(_), _) => {
                        MeasureValue::Number(value_sum / value_count as f64)
                    }
                    (MeasureSpec::Min(_), _) => self
                        .minimums
                        .get(measure_position)
                        .map_or(MeasureValue::Empty, |minimum| {
                            MeasureValue::Number(*minimum)
                        }),
                    (MeasureSpec::Max(_), _) => self
                        .maximums
                        .get(measure_position)
                        .map_or(MeasureValue::Empty, |maximum| {
                            MeasureValue::Number(*maximum)
                        }),

                    (MeasureSpec::Median(_) | MeasureSpec::Percentile(_), _) => MeasureValue::Empty,
                }
            })
            .collect()
    }
    /// How many values median and percentile keep, over every list.
    pub(crate) fn kept_value_count(&self) -> usize {
        self.kept_values.iter().map(Vec::len).sum()
    }
    /// The biggest distinct set of any measure.
    pub(crate) fn largest_distinct_set(&self) -> usize {
        self.distinct_values
            .iter()
            .map(HashSet::len)
            .max()
            .unwrap_or(0)
    }
}
