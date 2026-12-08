//! `aggregate`: groups and measures over all shards, in two rounds.

use std::sync::Arc;

use core_protocol::command_response_definitions::{AggregateCommand, AggregateResponse, GraphWalkSpec};
use core_protocol::errors::CorelamoError;
use roaring::RoaringTreemap;
use tokio::task::JoinSet;

use crate::aggregation::{self, AggregatePlan, Dimensions, EdgeProjection, LabelCache};
use crate::shard_manager::graph_reads::document_location;

use super::ShardManager;

impl ShardManager {
    pub async fn aggregate(
        &self,
        cmd: &AggregateCommand,
    ) -> Result<AggregateResponse, CorelamoError> {
        if self.label_caches.len() != self.shards.len() {
            return Err(CorelamoError::Internal(format!(
                "label caches: {} for {} shards",
                self.label_caches.len(),
                self.shards.len()
            )));
        }
        let policy = self.policy.read().clone();
        let plan = Arc::new(AggregatePlan::compile(
            cmd,
            &policy,
            &self.analyzer_set.read(),
        )?);
        let restrict_allowed:Option<Arc<Vec<RoaringTreemap>>> = match &cmd.restrict{
            Some(restrict) =>{
                restrict.check("restrict")?;
                let (allowed, truncated) = self.allowed_by_walk(restrict).await?;
                if truncated{
                    return Err(CorelamoError::InvalidData(format!(
                        "restrict: the walk reaches more than max_nodes ({}) documents, so the
                         counts would be too low; raise max_nodes or narrow the walk",
                        restrict.max_nodes()
                    )));
                }
                Some(Arc::new(allowed))
            }
            None => None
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
        for (shard_index, (shard, cache)) in self.shards.iter().zip(&self.label_caches).enumerate()
        {
            shard.ensure_readable()?;
            let (shard, plan, cache, projections) = (
                shard.clone(),
                Arc::clone(&plan),
                Arc::clone(cache),
                Arc::clone(&projections),
               
            );
            round_one.spawn_blocking(move || {
                let snapshot = shard.shared().snapshot.get();
                let part = aggregation::dimension_part(
                    &plan,
                    &snapshot,
                    shard.query_analyzer(),
                    shard.shared(),
                    &cache,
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
        let mut round_two = JoinSet::new();
        for (shard_index, shard, snapshot) in pinned {
            let (plan, dimensions, projections, restrict_allowed) = (
                Arc::clone(&plan),
                Arc::clone(&dimensions),
                Arc::clone(&projections),
                 restrict_allowed.clone()
            );
            round_two.spawn_blocking(move || {
                aggregation::fact_part(
                    &plan,
                    &dimensions,
                    &snapshot,
                    shard.query_analyzer(),
                    &projections,
                    shard_index,
                     restrict_allowed.as_deref().and_then(|per_shard| per_shard.get(shard_index))
                )
            });
        }
        let mut fact_parts = Vec::with_capacity(self.shards.len());
        while let Some(joined) = round_two.join_next().await {
            fact_parts.push(joined.map_err(err)?);
        }
        Ok(aggregation::finish(&plan, &dimensions, fact_parts))
    }

    pub(super) fn clear_label_caches(&self) {
        for cache in &self.label_caches {
            *cache.lock() = LabelCache::default();
        }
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
