use std::collections::hash_map::Entry;

use ahash::{HashMap, HashMapExt};
use core_graph::{GraphStore, NodeKey, RelationId};
use core_index::types::DocId;
use core_protocol::{command_response_definitions::EdgeDirection, errors::CorelamoError};

use crate::aggregation::plan::PlannedStep;
const MAX_PROJECTED_PAIRS: usize = 20_000_000;
/// The edges of one relationship type, split by shard, taken from the graph once per query
/// so both aggregation rounds see the same edges.
pub struct EdgeProjection {
    /// Per shard: (source document, target number), sorted by source document.
    pub(crate) pairs_by_shard: Vec<Vec<(DocId, i64)>>,
    /// Per shard: (target document, target number) of the targets stored on that shard.
    /// A placeholder target (no document yet) has a number but is not listed here.
    pub(crate) targets_by_shard: Vec<Vec<(DocId, i64)>>,
}

impl EdgeProjection {
    /// Follows `steps` from every document and keeps (source document, document at the end).
    /// `shard_of`: the shard an external id lives on.
    /// `document_of`: the current document of an external id on that shard, if it exists.
    pub(crate) fn build(
        graph: &GraphStore,
        steps: &[PlannedStep],
        shard_count: usize,
        shard_of: impl Fn(&str) -> usize,
        document_of: impl Fn(usize, &str) -> Option<DocId>,
    ) -> Result<Self, CorelamoError> {
        let mut pairs_by_shard: Vec<Vec<(DocId, i64)>> = vec![Vec::new(); shard_count];
        let mut targets_by_shard: Vec<Vec<(DocId, i64)>> = vec![Vec::new(); shard_count];

        // a type with no edge yet: no document can get to the end of the path
        let mut step_relations: Vec<(RelationId, EdgeDirection)> = Vec::with_capacity(steps.len());
        for step in steps {
            let Some(relation_id) = graph.relation_id(&step.relation) else {
                return Ok(Self {
                    pairs_by_shard,
                    targets_by_shard,
                });
            };
            step_relations.push((relation_id, step.direction));
        }
        let Some(&(first_relation, first_direction)) = step_relations.first() else {
            return Ok(Self {
                pairs_by_shard,
                targets_by_shard,
            });
        };

        let document_of_node = |node_key: NodeKey| -> Option<(usize, DocId)> {
            let node = graph.node(node_key)?;
            let shard_index = shard_of(&node.external_id);
            document_of(shard_index, &node.external_id).map(|document| (shard_index, document))
        };
        let mut path_walker = PathWalker {
            graph,
            step_relations: &step_relations,
            is_document: |node_key| document_of_node(node_key).is_some(),
            final_nodes_cache: HashMap::new(),
        };

        let mut number_of_target: HashMap<NodeKey, i64> = HashMap::new();
        let mut pair_count: usize = 0;
        for edge_key in graph.edges_of_relation(first_relation) {
            let Some(edge) = graph.edge(*edge_key) else {
                continue;
            };
            // (source, node one step away), once for each way this edge is followed
            let mut first_steps: [Option<(NodeKey, NodeKey)>; 2] = [None, None];
            if matches!(first_direction, EdgeDirection::Out | EdgeDirection::Both) {
                first_steps[0] = Some((edge.from, edge.to));
            }
            if matches!(first_direction, EdgeDirection::In | EdgeDirection::Both) {
                first_steps[1] = Some((edge.to, edge.from));
            }
            for (source_node, next_node) in first_steps.into_iter().flatten() {
                let Some((source_shard, source_document)) = document_of_node(source_node) else {
                    continue; // the source is a placeholder: nothing to aggregate it as
                };
                for target_node in path_walker.final_nodes(1, next_node) {
                    if target_node == source_node {
                        continue; // a path back to the source is not a connection to something else
                    }
                    let next_number = i64::try_from(number_of_target.len()).unwrap_or(i64::MAX);
                    let target_number = match number_of_target.entry(target_node) {
                        Entry::Occupied(existing) => *existing.get(),
                        Entry::Vacant(slot) => {
                            if let Some((target_shard, target_document)) =
                                document_of_node(target_node)
                                && let Some(shard_targets) = targets_by_shard.get_mut(target_shard)
                            {
                                shard_targets.push((target_document, next_number));
                            }
                            *slot.insert(next_number)
                        }
                    };
                    if let Some(shard_pairs) = pairs_by_shard.get_mut(source_shard) {
                        shard_pairs.push((source_document, target_number));
                    }
                    pair_count += 1;
                    if pair_count > MAX_PROJECTED_PAIRS {
                        return Err(CorelamoError::InvalidData(format!(
                            "an edge path reaches more than {MAX_PROJECTED_PAIRS} document pairs; \
                             use fewer steps or narrower types"
                        )));
                    }
                }
            }
        }
        for shard_pairs in &mut pairs_by_shard {
            shard_pairs.sort_unstable();
            shard_pairs.dedup(); // two routes, or parallel edges, to one target count once
        }
        Ok(Self {
            pairs_by_shard,
            targets_by_shard,
        })
    }
}

/// Follows the steps after the first and remembers where each node leads, so a node many
/// paths pass through (a hub) is walked once per step, not once per path.
struct PathWalker<'graph, IsDocument: Fn(NodeKey) -> bool> {
    graph: &'graph GraphStore,
    step_relations: &'graph [(RelationId, EdgeDirection)],
    is_document: IsDocument,
    final_nodes_cache: HashMap<(usize, NodeKey), Vec<NodeKey>>,
}

impl<IsDocument: Fn(NodeKey) -> bool> PathWalker<'_, IsDocument> {
    /// The nodes at the end of the path from `node_key`, which the step before `step_index`
    /// reached. A placeholder before the last step leads nowhere: it is never walked through.
    fn final_nodes(&mut self, step_index: usize, node_key: NodeKey) -> Vec<NodeKey> {
        let Some(&(relation, direction)) = self.step_relations.get(step_index) else {
            return vec![node_key]; // no steps left: this node is the end of the path
        };
        if let Some(known) = self.final_nodes_cache.get(&(step_index, node_key)) {
            return known.clone();
        }
        let graph = self.graph;
        let mut next_nodes: Vec<NodeKey> = Vec::new();
        if (self.is_document)(node_key)
            && let Some(node) = graph.node(node_key)
        {
            if matches!(direction, EdgeDirection::Out | EdgeDirection::Both) {
                next_nodes.extend(
                    node.outgoing
                        .iter()
                        .filter(|adjacent| adjacent.relation == relation)
                        .map(|adjacent| adjacent.other_node),
                );
            }
            if matches!(direction, EdgeDirection::In | EdgeDirection::Both) {
                next_nodes.extend(
                    node.incoming
                        .iter()
                        .filter(|adjacent| adjacent.relation == relation)
                        .map(|adjacent| adjacent.other_node),
                );
            }
        }
        let mut final_nodes = Vec::new();
        for next_node in next_nodes {
            final_nodes.extend(self.final_nodes(step_index + 1, next_node));
        }
        final_nodes.sort_unstable();
        final_nodes.dedup();
        self.final_nodes_cache
            .insert((step_index, node_key), final_nodes.clone());
        final_nodes
    }
}
