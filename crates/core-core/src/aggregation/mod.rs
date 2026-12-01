use ahash::{HashMap, HashMapExt};
use core_index::{analyzer::Analyzer, lsm::IndexSnapshot, search::{SearchIndex, SearchStats}};
use core_protocol::command_reponse_definitions::AggregateResponse;
use core_query::QueryExecutor;
use roaring::RoaringTreemap;


use plan::Filters;

pub use group_scan::{FactPart, fact_part};
pub use link_targets::{Dimensions, LinkCache, dimension_part};
pub use plan::AggregatePlan;

use crate::aggregation::measure_totals::MeasureTotals;

pub mod measure_totals;
pub mod group_scan;
pub mod link_targets;
pub mod plan;
type Key = Vec<Option<String>>;
pub fn finish(plan: &AggregatePlan, dimensions: &Dimensions, parts: Vec<FactPart>) -> AggregateResponse {
    let mut groups: HashMap<u64, MeasureTotals> = HashMap::new();
    let mut total = MeasureTotals::default();
    for part in parts {
        for (code, acc) in part.groups { groups.entry(code).or_default().merge(acc); }
        total.merge(part.total);
    }
    let mut groups: Vec<(Key, MeasureTotals)> = groups.into_iter()
        .map(|(code, acc)| (dimensions.decode(code), acc))
        .collect();
    groups.sort_by_key(|(k, _)| k.iter().map(|l| (l.is_none(), l.clone())).collect::<Vec<_>>()); // blank last
    AggregateResponse {
        group_by: plan.group_by.clone(),
        measures: plan.names.clone(),
        groups: groups.into_iter().map(|(k, acc)| (k, acc.finish(plan))).collect(),
        total: total.finish(plan),
    }
}
fn docs_or_all(s: &IndexSnapshot, a: &Analyzer, f: Option<&Filters>) -> RoaringTreemap {
    f.and_then(|f| QueryExecutor::new(s, a).filter_doc_ids(f))
        .or_else(|| s.live_doc_ids())
        .unwrap_or_else(|| s.doc_range().map_or_else(RoaringTreemap::new,
            |(lo, hi)| (lo..=hi).filter(|d| !s.is_deleted(*d)).collect()))
}