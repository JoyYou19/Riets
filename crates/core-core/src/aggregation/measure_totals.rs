use core_protocol::command_reponse_definitions::{MeasureSpec, MeasureValue};

use super::plan::AggregatePlan;

// ── round 2, per shard: groups + partial measures (sum and count, so shards add) ──
#[derive(Clone, Default)]
pub struct MeasureTotals { documents: u64, value_counts: Vec<u64>, value_sums: Vec<f64> }
impl MeasureTotals {
    pub(crate) fn add_document(&mut self, values: &[Option<f64>]) {
        self.value_counts.resize(values.len(), 0); self.value_sums.resize(values.len(), 0.0);
        self.documents += 1;
        for ((counts, sums), v) in self.value_counts.iter_mut().zip(&mut self.value_sums).zip(values) {
            if let Some(v) = v { *counts += 1; *sums += v; }
        }
    }
    pub(crate) fn merge(&mut self, other: Self) {
        self.value_counts.resize(other.value_counts.len().max(self.value_counts.len()), 0); self.value_sums.resize(self.value_counts.len(), 0.0);
        self.documents += other.documents;
        for ((count, sums), (other_count, other_sums)) in self.value_counts.iter_mut().zip(&mut self.value_sums).zip(other.value_counts.into_iter().zip(other.value_sums)) { *count += other_count; *sums += other_sums; }
    }
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn finish(&self, plan: &AggregatePlan) -> Vec<MeasureValue> {
        plan.measures.iter().enumerate().map(|(i, (spec, x))| {
            let (count, sums) = (self.value_counts.get(i).copied().unwrap_or(0), self.value_sums.get(i).copied().unwrap_or(0.0));
            match (spec, x) {
                (MeasureSpec::Count(_), None) => MeasureValue::Count(self.documents),
                (MeasureSpec::Count(_), Some(_)) => MeasureValue::Count(count),
                _ if count == 0 => MeasureValue::Empty,
                (MeasureSpec::Sum(_), _) => MeasureValue::Number(sums),
                (MeasureSpec::Avg(_), _) => MeasureValue::Number(sums / count as f64),
            }
        }).collect()
    }
}