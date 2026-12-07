use ahash::{HashMap, HashMapExt};
use core_index::{
    analyzer::Analyzer,
    lsm::IndexSnapshot,
    search::{SearchIndex, SearchStats},
};
use core_protocol::command_response_definitions::AggregateResponse;
use core_query::QueryExecutor;
use roaring::RoaringTreemap;

use plan::Filters;

pub use bucket_setup::{Dimensions, LabelCache, dimension_part};
pub use edge_projection::EdgeProjection;
pub use group_scan::{FactPart, fact_part};
pub use plan::AggregatePlan;

use crate::aggregation::measure_totals::MeasureTotals;

pub mod bucket_setup;
pub mod calendar;
pub mod edge_projection;
pub mod group_scan;
pub mod measure_totals;
pub mod plan;
type Key = Vec<Option<String>>;
pub fn finish(
    plan: &AggregatePlan,
    dimensions: &Dimensions,
    parts: Vec<FactPart>,
) -> AggregateResponse {
    let mut totals_by_group: HashMap<u64, MeasureTotals> = HashMap::new();
    let mut total = MeasureTotals::default();
    for part in parts {
        for (group_code, group_totals) in part.groups {
            totals_by_group
                .entry(group_code)
                .or_default()
                .merge(group_totals);
        }
        total.merge(part.total);
    }
    let mut sorted_groups: Vec<(u64, MeasureTotals)> = totals_by_group.into_iter().collect();
    sorted_groups.sort_by_cached_key(|(group_code, _)| dimensions.sort_key(*group_code));
    AggregateResponse {
        group_by: plan.group_by.clone(),
        measures: plan.names.clone(),
        groups: sorted_groups
            .into_iter()
            .map(|(group_code, group_totals)| {
                (dimensions.decode(group_code), group_totals.finish(plan))
            })
            .collect(),
        total: total.finish(plan),
    }
}

/// Documents passing `filters`, or every live document when there are no filters.
pub(crate) fn docs_or_all(
    snapshot: &IndexSnapshot,
    analyzer: &Analyzer,
    filters: Option<&Filters>,
) -> RoaringTreemap {
    filters
        .and_then(|filters| QueryExecutor::new(snapshot, analyzer).filter_doc_ids(filters))
        .or_else(|| snapshot.live_doc_ids())
        .unwrap_or_else(|| {
            snapshot.doc_range().map_or_else(
                RoaringTreemap::new,
                |(first_document, last_document)| {
                    (first_document..=last_document)
                        .filter(|document| !snapshot.is_deleted(*document))
                        .collect()
                },
            )
        })
}
