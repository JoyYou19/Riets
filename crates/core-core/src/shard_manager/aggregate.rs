//! `aggregate`: groups and measures over all shards, in two rounds.

use std::sync::Arc;

use core_protocol::command_response_definitions::{AggregateCommand, AggregateResponse};
use core_protocol::errors::CorelamoError;
use tokio::task::JoinSet;

use crate::aggregation::{self, AggregatePlan, Dimensions, EdgeProjection, LabelCache};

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
            let (plan, dimensions, projections) = (
                Arc::clone(&plan),
                Arc::clone(&dimensions),
                Arc::clone(&projections),
            );
            round_two.spawn_blocking(move || {
                aggregation::fact_part(
                    &plan,
                    &dimensions,
                    &snapshot,
                    shard.query_analyzer(),
                    &projections,
                    shard_index,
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
}
