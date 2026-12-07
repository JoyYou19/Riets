//! The graph in a search: `graph.restrict` (before ranking), graph boosts (their ranks) and
//! `graph.expand` (after the page).

use std::sync::Arc;

use ahash::{HashMap, HashMapExt};
use core_index::types::DocId;
use core_protocol::command_response_definitions::{GraphExpandSpec, GraphWalkSpec, SearchGraph, TraversedNode};
use core_protocol::document_out::DocumentOut;
use core_protocol::errors::CorelamoError;
use roaring::RoaringTreemap;

use crate::shard_manager::ShardManager;
use crate::shard_manager::graph_reads::{Walk, document_location, unique_in_request_order, walk_breadth_first};

/// What a search's `graph` block adds before ranking.
pub(super) struct SearchGraphParts {
    /// `restrict`: per shard, the only documents the search may return.
    pub(super) allowed: Option<Arc<Vec<RoaringTreemap>>>,
    /// The `restrict` walk stopped at max_nodes: some connected documents were not searched.
    pub(super) truncated: bool,
}

impl ShardManager {
    /// Runs one walk for a search. Start documents are included, at depth 0.
    async fn walk_for_search(&self, spec: &GraphWalkSpec) -> Result<(Vec<TraversedNode>, bool), CorelamoError> {
        for shard in &self.shards {
            shard.ensure_readable()?;
        }
        let start_ids = unique_in_request_order(&spec.from);
        let walk = Walk {
            direction: spec.direction,
            relation_types: spec.types.clone(),
            max_depth: spec.max_depth(),
            max_nodes: spec.max_nodes(),
        };
        let graph = Arc::clone(&self.graph);
        let shards = self.shards.clone();
        tokio::task::spawn_blocking(move || walk_breadth_first(&graph.read(), &shards, &start_ids, &walk, None))
            .await
            .map_err(|error| CorelamoError::Internal(format!("search graph walk panicked: {error}")))
    }

    /// `graph.restrict`: the documents the walk reached (not the start), per shard.
    pub(super) async fn search_graph_parts(
        &self,
        search_graph: Option<&SearchGraph>,
    ) -> Result<SearchGraphParts, CorelamoError> {
        let mut parts = SearchGraphParts { allowed: None, truncated: false };
        let Some(restrict) = search_graph.and_then(|search_graph| search_graph.restrict.as_ref()) else {
            return Ok(parts);
        };
        let (reached, truncated) = self.walk_for_search(restrict).await?;
        let mut allowed = vec![RoaringTreemap::new(); self.shards.len()];
        for node in reached.iter().filter(|node| node.depth > 0) {
            if let Some((shard_index, internal_id)) = document_location(&self.shards, &node.id)
                && let Some(shard_allowed) = allowed.get_mut(shard_index)
            {
                shard_allowed.insert(internal_id);
            }
        }
        parts.allowed = Some(Arc::new(allowed));
        parts.truncated = truncated;
        Ok(parts)
    }

    /// A graph boost's ranks: documents at the same depth share a rank, the number of
    /// documents nearer than them. Start documents rank 0.
    pub(super) async fn graph_boost_ranks(&self, spec: &GraphWalkSpec) -> Result<HashMap<DocId, usize>, CorelamoError> {
        let (reached, _) = self.walk_for_search(spec).await?;
        let mut boost_ranks = HashMap::with_capacity(reached.len());
        let (mut current_depth, mut rank_of_depth) = (0, 0);
        for (position, node) in reached.iter().enumerate() {
            if node.depth != current_depth {
                current_depth = node.depth;
                rank_of_depth = position;
            }
            if let Some((_, internal_id)) = document_location(&self.shards, &node.id) {
                boost_ranks.insert(internal_id, rank_of_depth);
            }
        }
        Ok(boost_ranks)
    }

    /// `graph.expand`: for each hit, in order, the documents connected to it (not the hit).
    pub async fn expand_hits(
        &self,
        hit_ids: Vec<String>,
        spec: &GraphExpandSpec,
    ) -> Result<(Vec<Vec<TraversedNode>>, Vec<(String, DocumentOut)>), CorelamoError> {
        let walk = Walk {
            direction: spec.direction,
            relation_types: spec.types.clone(),
            max_depth: spec.max_depth(),
            max_nodes: spec.max_per_hit(),
        };
        let graph = Arc::clone(&self.graph);
        let shards = self.shards.clone();
        let expansions = tokio::task::spawn_blocking(move || {
            let graph = graph.read();
            hit_ids
                .iter()
                .map(|hit_id| {
                    let (reached, _) = walk_breadth_first(&graph, &shards, std::slice::from_ref(hit_id), &walk, None);
                    reached.into_iter().filter(|node| node.depth > 0).collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| CorelamoError::Internal(format!("search expand panicked: {error}")))?;

        let nodes = if spec.with_documents {
            let connected_ids = unique_in_request_order(expansions.iter().flatten().map(|node| &node.id));
            self.graph_documents(connected_ids, spec.return_fields.as_ref()).await?
        } else {
            Vec::new()
        };
        Ok((expansions, nodes))
    }
}