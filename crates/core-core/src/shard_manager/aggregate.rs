//! `aggregate`: groups and measures over all shards, in two rounds.

use std::sync::Arc;

use core_protocol::command_response_definitions::{
    AggregateCommand, AggregateResponse, GraphWalkSpec,
};
use core_protocol::errors::CorelamoError;
use roaring::RoaringTreemap;
use tokio::task::JoinSet;

use crate::aggregation::time_scan::TimeScanSetup;
use crate::aggregation::{self, AggregatePlan, Dimensions, EdgeProjection, FactPart};
use crate::shard_manager::graph_reads::document_location;

use super::ShardManager;

impl ShardManager {
    pub async fn aggregate(
        &self,
        cmd: &AggregateCommand,
    ) -> Result<AggregateResponse, CorelamoError> {
        let policy = self.policy.read().clone();
        let plan = Arc::new(AggregatePlan::compile(
            cmd,
            &policy,
            &self.analyzer_set.read(),
        )?);
        let restrict_allowed: Option<Arc<Vec<RoaringTreemap>>> = match &cmd.restrict {
            Some(restrict) => {
                restrict.check("restrict")?;
                let (allowed, truncated) = self.allowed_by_walk(restrict).await?;
                if truncated {
                    return Err(CorelamoError::InvalidData(format!(
                        "restrict: the walk reaches more than max_nodes ({}) documents, so the
                         counts would be too low; raise max_nodes or narrow the walk",
                        restrict.max_nodes()
                    )));
                }
                Some(Arc::new(allowed))
            }
            None => None,
        };
        let err = |e: tokio::task::JoinError| CorelamoError::Internal(e.to_string());

        // edges of every relation the request follows, taken under one short read lock
        let projections: Arc<Vec<EdgeProjection>> = {
            let graph = self.graph.read();
            Arc::new(
                plan.relations
                    .iter()
                    .map(|planned_relation| {
                        EdgeProjection::build(
                            &graph,
                            &planned_relation.steps,
                            self.shards.len(),
                            |external_id| self.shard_index_for(external_id),
                            |shard_index, external_id| {
                                self.shards
                                    .get(shard_index)?
                                    .shared()
                                    .locations
                                    .get(external_id)
                                    .map(|location| location.internal_id)
                            },
                        )
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            )
        };

        // round 1: pin snapshots, read bounds, labels and allowed targets
        let mut round_one = JoinSet::new();
        for (shard_index, shard) in self.shards.iter().enumerate() {
            shard.ensure_readable()?;
            let (shard, plan, projections) =
                (shard.clone(), Arc::clone(&plan), Arc::clone(&projections));
            round_one.spawn_blocking(move || {
                let snapshot = shard.shared().snapshot.get();
                let part = aggregation::dimension_part(
                    &plan,
                    &snapshot,
                    shard.query_analyzer(),
                    &projections,
                    shard_index,
                );
                (shard_index, shard, snapshot, part)
            });
        }
        let mut pinned = Vec::with_capacity(self.shards.len());
        let mut dimension_parts = Vec::with_capacity(self.shards.len());
        while let Some(joined) = round_one.join_next().await {
            let (shard_index, shard, snapshot, part) = joined.map_err(err)?;
            pinned.push((shard_index, shard, snapshot));
            dimension_parts.push(part?);
        }
        let dimensions = Arc::new(Dimensions::merge(&plan, dimension_parts)?);
        dimensions.check()?;

        // round 2: groups and measures, on the same snapshots and the same edges
        let round_two =
            async |time_scan: Option<Arc<TimeScanSetup>>| -> Result<Vec<FactPart>, CorelamoError> {
                let mut shard_scans = JoinSet::new();
                for (shard_index, shard, snapshot) in &pinned {
                    let (shard_index, shard, snapshot) =
                        (*shard_index, shard.clone(), Arc::clone(snapshot));
                    let (plan, dimensions, projections, restrict_allowed, time_scan) = (
                        Arc::clone(&plan),
                        Arc::clone(&dimensions),
                        Arc::clone(&projections),
                        restrict_allowed.clone(),
                        time_scan.clone(),
                    );
                    shard_scans.spawn_blocking(move || {
                        aggregation::fact_part(
                            &plan,
                            &dimensions,
                            &snapshot,
                            shard.query_analyzer(),
                            &projections,
                            shard_index,
                            restrict_allowed
                                .as_deref()
                                .and_then(|per_shard| per_shard.get(shard_index)),
                            time_scan.as_deref(),
                        )
                    });
                }
                let mut fact_parts = Vec::with_capacity(pinned.len());
                while let Some(joined) = shard_scans.join_next().await {
                    fact_parts.push(joined.map_err(err)?);
                }
                Ok(fact_parts)
            };
        let fact_parts = round_two(None).await?;
        // one entry per plan.time_scans; None where the scan has nothing to read
        let mut time_parts = Vec::with_capacity(plan.time_scans.len());
        for setup in aggregation::time_scan::scan_setups(&plan, &dimensions) {
            time_parts.push(match setup {
                Some(setup) => Some(round_two(Some(Arc::new(setup))).await?),
                None => None,
            });
        }
        aggregation::finish(&plan, &dimensions, fact_parts, time_parts)
    }

    //restrict max nodes so the walk is not massive for search
    pub(in crate::shard_manager) async fn allowed_by_walk(
        &self,
        spec: &GraphWalkSpec,
    ) -> Result<(Vec<RoaringTreemap>, bool), CorelamoError> {
        let (reached, truncated) = self.walk_for_search(spec).await?;
        let mut allowed = vec![RoaringTreemap::new(); self.shards.len()];
        for node in reached.iter().filter(|node| node.depth > 0) {
            if let Some((shard_index, internal_id)) = document_location(&self.shards, &node.id)
                && let Some(shard_allowed) = allowed.get_mut(shard_index)
            {
                shard_allowed.insert(internal_id);
            }
        }
        Ok((allowed, truncated))
    }
}
