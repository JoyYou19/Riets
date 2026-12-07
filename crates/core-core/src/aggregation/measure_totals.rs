use core_protocol::command_response_definitions::{MeasureSpec, MeasureValue};

use super::plan::AggregatePlan;

/// Round 2, per shard: partial measures for one group (sums and counts, so shards add up).
#[derive(Clone, Default)]
pub struct MeasureTotals {
    documents: u64,
    value_counts: Vec<u64>,
    value_sums: Vec<f64>,
}

impl MeasureTotals {
    pub(crate) fn add_document(&mut self, measure_values: &[Option<f64>]) {
        self.value_counts.resize(measure_values.len(), 0);
        self.value_sums.resize(measure_values.len(), 0.0);
        self.documents += 1;
        for ((value_count, value_sum), measure_value) in self
            .value_counts
            .iter_mut()
            .zip(&mut self.value_sums)
            .zip(measure_values)
        {
            if let Some(measure_value) = measure_value {
                *value_count += 1;
                *value_sum += measure_value;
            }
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        let measure_count = other.value_counts.len().max(self.value_counts.len());
        self.value_counts.resize(measure_count, 0);
        self.value_sums.resize(measure_count, 0.0);
        self.documents += other.documents;
        for ((value_count, value_sum), (other_count, other_sum)) in self
            .value_counts
            .iter_mut()
            .zip(&mut self.value_sums)
            .zip(other.value_counts.into_iter().zip(other.value_sums))
        {
            *value_count += other_count;
            *value_sum += other_sum;
        }
    }

    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn finish(&self, plan: &AggregatePlan) -> Vec<MeasureValue> {
        plan.measures
            .iter()
            .enumerate()
            .map(|(measure_position, (spec, field))| {
                let value_count = self
                    .value_counts
                    .get(measure_position)
                    .copied()
                    .unwrap_or(0);
                let value_sum = self
                    .value_sums
                    .get(measure_position)
                    .copied()
                    .unwrap_or(0.0);
                match (spec, field) {
                    (MeasureSpec::Count(_), None) => MeasureValue::Count(self.documents),
                    (MeasureSpec::Count(_), Some(_)) => MeasureValue::Count(value_count),
                    _ if value_count == 0 => MeasureValue::Empty,
                    (MeasureSpec::Sum(_), _) => MeasureValue::Number(value_sum),
                    (MeasureSpec::Avg(_), _) => {
                        MeasureValue::Number(value_sum / value_count as f64)
                    }
                }
            })
            .collect()
    }
}
