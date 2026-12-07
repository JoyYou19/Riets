use std::collections::hash_map::Entry;

use ahash::{HashMap, HashMapExt};
use core_graph::{GraphStore, NodeKey};
use core_index::types::DocId;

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
    /// `shard_of`: the shard an external id lives on.
    /// `document_of`: the current document of an external id on that shard, if it exists.
    pub fn build(
        graph: &GraphStore,
        relation: &str,
        shard_count: usize,
        shard_of: impl Fn(&str) -> usize,
        document_of: impl Fn(usize, &str) -> Option<DocId>,
    ) -> Self {
        let mut pairs_by_shard: Vec<Vec<(DocId, i64)>> = vec![Vec::new(); shard_count];
        let mut targets_by_shard: Vec<Vec<(DocId, i64)>> = vec![Vec::new(); shard_count];
        let Some(relation_id) = graph.relation_id(relation) else {
            // no edge of this type exists yet
            return Self {
                pairs_by_shard,
                targets_by_shard,
            };
        };

        let mut number_of_target: HashMap<NodeKey, i64> = HashMap::new();
        for edge_key in graph.edges_of_relation(relation_id) {
            let Some(edge) = graph.edge(*edge_key) else {
                continue;
            };
            let (Some(source_node), Some(target_node)) =
                (graph.node(edge.from), graph.node(edge.to))
            else {
                continue;
            };
            let source_shard = shard_of(&source_node.external_id);
            let Some(source_document) = document_of(source_shard, &source_node.external_id) else {
                // the source is a placeholder: nothing to aggregate it as
                continue;
            };

            let next_number = i64::try_from(number_of_target.len()).unwrap_or(i64::MAX);
            let target_number = match number_of_target.entry(edge.to) {
                Entry::Occupied(existing) => *existing.get(),
                Entry::Vacant(slot) => {
                    let target_shard = shard_of(&target_node.external_id);
                    if let Some(target_document) =
                        document_of(target_shard, &target_node.external_id)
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
        }
        for shard_pairs in &mut pairs_by_shard {
            shard_pairs.sort_unstable();
        }
        Self {
            pairs_by_shard,
            targets_by_shard,
        }
    }
}
