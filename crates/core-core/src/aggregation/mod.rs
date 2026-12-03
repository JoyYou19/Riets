use ahash::{HashMap, HashMapExt};
use core_index::{
    analyzer::Analyzer,
    lsm::IndexSnapshot,
    search::{SearchIndex, SearchStats},
};
use core_protocol::command_reponse_definitions::AggregateResponse;
use core_query::QueryExecutor;
use roaring::RoaringTreemap;

use plan::Filters;

pub use bucket_setup::{Dimensions, LinkCache, dimension_part};
pub use group_scan::{FactPart, fact_part};
pub use plan::AggregatePlan;

use crate::aggregation::measure_totals::MeasureTotals;
pub mod calendar;
pub mod bucket_setup;
pub mod group_scan;
pub mod measure_totals;
pub mod plan;
type Key = Vec<Option<String>>;
pub fn finish(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    parts: Vec<FactPart>,
) -> AggregateResponse {
    let mut groups: HashMap<u64, MeasureTotals> = HashMap::new();
    let mut total = MeasureTotals::default();
    for part in parts {
        for (code, acc) in part.groups {
            groups.entry(code).or_default().merge(acc);
        }
        total.merge(part.total);
    }
    let mut groups: Vec<(u64, MeasureTotals)> = groups.into_iter().collect();
    groups.sort_by_cached_key(|(code, _)| dimensions.sort_key(*code));
    AggregateResponse {
        group_by: plan.group_by.clone(),
        measures: plan.names.clone(),
        groups: groups
            .into_iter()
            .map(|(code, acc)| (dimensions.decode(code), acc.finish(plan)))
            .collect(),
        total: total.finish(plan),
    }
}
fn docs_or_all(s: &IndexSnapshot, a: &Analyzer, f: Option<&Filters>) -> RoaringTreemap {
    f.and_then(|f| QueryExecutor::new(s, a).filter_doc_ids(f))
        .or_else(|| s.live_doc_ids())
        .unwrap_or_else(|| {
            s.doc_range().map_or_else(RoaringTreemap::new, |(lo, hi)| {
                (lo..=hi).filter(|d| !s.is_deleted(*d)).collect()
            })
        })
}
