//! The graph in memory: nodes (documents, by id), typed directed edges between them, and the
//! lists that make following an edge a direct lookup.
//!
//! Every edge also remembers where it sits in the three lists that hold it (its source's
//! outgoing list, its target's incoming list, and the list of all edges of its type). Removing
//! an edge then moves the last entry of each list into its place, which takes the same time for
//! a node with 3 edges as for one with 3 million.

use std::collections::HashSet;
use std::sync::Arc;

use ahash::HashMap;
use slotmap::{SlotMap, new_key_type};

use crate::{ExternalId, GraphError, RelationId, RelationTable};

new_key_type! {
    /// In-memory handle of a node. Never stored on disk or shown in the API.
    pub struct NodeKey;
    /// In-memory handle of an edge. Never stored on disk or shown in the API.
    pub struct EdgeKey;
}

/// One entry of a node's outgoing or incoming list. It holds the edge's type and the node on the
/// other end, so following edges of one type never has to load the edge itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adjacent {
    pub relation: RelationId,
    /// The target for an outgoing entry, the source for an incoming entry.
    pub other_node: NodeKey,
    pub edge: EdgeKey,
}

#[derive(Debug)]
pub struct GraphNode {
    pub external_id: ExternalId,
    pub outgoing: Vec<Adjacent>,
    pub incoming: Vec<Adjacent>,
}

/// Where an edge came from. Embedded and explicit edges are kept apart: replacing a document's
/// embedded edges never touches an edge that was created with `link`, even between the same
/// two documents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeOrigin {
    /// Listed in the source document's `relationships`.
    Embedded,
    /// Created with `link`.
    Explicit,
}

#[derive(Debug)]
pub struct GraphEdge {
    pub from: NodeKey,
    pub to: NodeKey,
    pub relation: RelationId,
    /// Tells apart several edges of the same type between the same two documents,
    /// e.g. two roles of one actor in one movie. `None` for the usual single edge.
    pub edge_key: Option<Box<str>>,
    pub origin: EdgeOrigin,
    /// The edge's properties as raw JSON bytes. The graph stores them and never parses them.
    pub props: Option<Box<[u8]>>,
    position_in_outgoing: u32,
    position_in_incoming: u32,
    position_in_relation: u32,
}

/// One entry of a document's `relationships` list, as given to `set_embedded`.
#[derive(Debug, Clone)]
pub struct EmbeddedEdge<'a> {
    pub target: &'a str,
    pub relation: &'a str,
    pub edge_key: Option<&'a str>,
    pub props: Option<Box<[u8]>>,
}

/// One edge as seen from a node: its type, the document on the other end, and its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeView<'a> {
    pub relation: &'a str,
    pub other_id: &'a str,
    pub edge_key: Option<&'a str>,
    pub origin: EdgeOrigin,
    pub props: Option<&'a [u8]>,
}

#[derive(Debug, Default)]
pub struct GraphStore {
    nodes: SlotMap<NodeKey, GraphNode>,
    edges: SlotMap<EdgeKey, GraphEdge>,
    node_by_id: HashMap<ExternalId, NodeKey>,
    /// Index = relation id: every edge of that type. Lets a query visit only one type.
    edges_by_relation: Vec<Vec<EdgeKey>>,
    relations: RelationTable,
}

/// One explicit edge with its ends and type by name, as the snapshot writes it.
/// Borrowed from the store, so listing every explicit edge copies nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExplicitEdgeView<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub relation: &'a str,
    pub edge_key: Option<&'a str>,
    pub props: Option<&'a [u8]>,
}
/// Largest list a position fits in.
const MAXIMUM_LIST_LENGTH: usize = u32::MAX as usize;

/// The position a new entry gets at the end of a list.
fn next_position(list_length: usize) -> Result<u32, GraphError> {
    u32::try_from(list_length)
        .ok()
        .ok_or(GraphError::TooManyEdges {
            maximum: MAXIMUM_LIST_LENGTH,
        })
}

/// Removes the entry at `position` by moving the last entry into its place.
/// Returns the entry that was moved, so its stored position can be updated.
fn swap_remove_at<Entry: Copy>(list: &mut Vec<Entry>, position: u32) -> Option<Entry> {
    let index = usize::try_from(position).ok()?;
    if index >= list.len() {
        return None;
    }
    list.swap_remove(index);
    list.get(index).copied()
}

impl GraphStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates or updates an explicit edge. Missing documents become placeholder nodes.
    /// Writing the same edge again only replaces its properties.
    pub fn link(
        &mut self,
        from: &str,
        to: &str,
        relation: &str,
        edge_key: Option<&str>,
        props: Option<Box<[u8]>>,
    ) -> Result<EdgeKey, GraphError> {
        Self::check_endpoints(from, to)?;
        let relation_id = self.relations.id_or_insert(relation)?;
        self.upsert_edge(from, to, relation_id, edge_key, EdgeOrigin::Explicit, props)
    }

    /// Removes an explicit edge. Returns `false` when there was no such edge.
    pub fn unlink(&mut self, from: &str, to: &str, relation: &str, edge_key: Option<&str>) -> bool {
        let (Some(from_node), Some(to_node), Some(relation_id)) = (
            self.node_key(from),
            self.node_key(to),
            self.relations.id_of(relation),
        ) else {
            return false;
        };
        match self.find_outgoing(
            from_node,
            to_node,
            relation_id,
            edge_key,
            EdgeOrigin::Explicit,
        ) {
            Some(edge) => {
                self.remove_edge(edge);
                true
            }
            None => false,
        }
    }

    /// Makes `from`'s embedded edges exactly `edges`: missing ones are added, ones not in the
    /// list are removed, and ones in both get the new properties. Explicit edges are untouched.
    /// Everything is checked first, so on an error nothing has changed.
    pub fn set_embedded(
        &mut self,
        from: &str,
        edges: Vec<EmbeddedEdge<'_>>,
    ) -> Result<(), GraphError> {
        if from.is_empty() {
            return Err(GraphError::EmptyDocumentId);
        }
        // check every entry and resolve its type before changing anything
        let mut wanted = Vec::with_capacity(edges.len());
        for edge in edges {
            Self::check_endpoints(from, edge.target)?;
            let relation_id = self.relations.id_or_insert(edge.relation)?;
            wanted.push((relation_id, edge));
        }
        let wanted_identities: HashSet<(RelationId, &str, Option<&str>)> = wanted
            .iter()
            .map(|(relation_id, edge)| (*relation_id, edge.target, edge.edge_key))
            .collect();

        // remove the embedded edges that are no longer listed
        if let Some(from_node) = self.node_key(from) {
            let to_remove: Vec<EdgeKey> = self
                .nodes
                .get(from_node)
                .map(|node| {
                    node.outgoing
                        .iter()
                        .filter_map(|adjacent| {
                            let edge = self.edges.get(adjacent.edge)?;
                            if edge.origin != EdgeOrigin::Embedded {
                                return None;
                            }
                            let target_id =
                                self.nodes.get(adjacent.other_node)?.external_id.as_ref();
                            let identity = (adjacent.relation, target_id, edge.edge_key.as_deref());
                            (!wanted_identities.contains(&identity)).then_some(adjacent.edge)
                        })
                        .collect()
                })
                .unwrap_or_default();
            for edge in to_remove {
                self.remove_edge(edge);
            }
        }

        // add or update the listed ones; a repeated entry counts once (the last one wins)
        for (relation_id, edge) in wanted {
            self.upsert_edge(
                from,
                edge.target,
                relation_id,
                edge.edge_key,
                EdgeOrigin::Embedded,
                edge.props,
            )?;
        }
        Ok(())
    }

    /// Removes a document's node and every edge to or from it (a cascading delete).
    /// Returns `false` when the graph had no node for it.
    pub fn remove_node(&mut self, external_id: &str) -> bool {
        let Some(node_key) = self.node_key(external_id) else {
            return false;
        };
        let edges: Vec<EdgeKey> = self
            .nodes
            .get(node_key)
            .map(|node| {
                node.outgoing
                    .iter()
                    .chain(&node.incoming)
                    .map(|adjacent| adjacent.edge)
                    .collect()
            })
            .unwrap_or_default();
        for edge in edges {
            self.remove_edge(edge);
        }
        // removing its last edge already removed the node; this covers a node without edges
        self.remove_node_entry(node_key);
        true
    }

    /// The in-memory handle of a document's node, if the graph knows it.
    pub fn node_key(&self, external_id: &str) -> Option<NodeKey> {
        self.node_by_id.get(external_id).copied()
    }

    /// The number of a relation type, if any edge has ever used it.
    pub fn relation_id(&self, relation: &str) -> Option<RelationId> {
        self.relations.id_of(relation)
    }

    pub fn node(&self, node_key: NodeKey) -> Option<&GraphNode> {
        self.nodes.get(node_key)
    }

    pub fn edge(&self, edge_key: EdgeKey) -> Option<&GraphEdge> {
        self.edges.get(edge_key)
    }

    /// Every edge of one type. Empty for an unknown type.
    pub fn edges_of_relation(&self, relation_id: RelationId) -> &[EdgeKey] {
        self.edges_by_relation
            .get(usize::from(relation_id))
            .map_or(&[], Vec::as_slice)
    }

    /// A document's outgoing edges, optionally of one type only.
    pub fn outgoing(&self, external_id: &str, relation: Option<&str>) -> Vec<EdgeView<'_>> {
        self.node_key(external_id)
            .and_then(|node_key| self.nodes.get(node_key))
            .map(|node| self.views(&node.outgoing, relation))
            .unwrap_or_default()
    }

    /// A document's incoming edges, optionally of one type only.
    pub fn incoming(&self, external_id: &str, relation: Option<&str>) -> Vec<EdgeView<'_>> {
        self.node_key(external_id)
            .and_then(|node_key| self.nodes.get(node_key))
            .map(|node| self.views(&node.incoming, relation))
            .unwrap_or_default()
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }
    /// Every explicit edge (created with `link`), for writing a snapshot. Embedded edges are
    /// left out: they are rebuilt from the documents. Edges to placeholder nodes are included,
    /// because the edge outlives the missing document. The order is not meaningful.
    pub fn explicit_edges(&self) -> impl Iterator<Item = ExplicitEdgeView<'_>> {
        self.edges
            .values()
            .filter(|edge| edge.origin == EdgeOrigin::Explicit)
            .filter_map(|edge| {
                // an edge's nodes and type exist as long as the edge does; skip rather than panic
                Some(ExplicitEdgeView {
                    from: self.nodes.get(edge.from)?.external_id.as_ref(),
                    to: self.nodes.get(edge.to)?.external_id.as_ref(),
                    relation: self.relations.name_of(edge.relation)?,
                    edge_key: edge.edge_key.as_deref(),
                    props: edge.props.as_deref(),
                })
            })
    }
    pub fn edge_identities(
        &self,
        origin: EdgeOrigin,
    ) -> impl Iterator<Item = (&str, &str, &str, Option<&str>)> + '_ {
        self.edges
            .values()
            .filter(move |edge| edge.origin == origin)
            .filter_map(|edge| {
                Some((
                    self.nodes.get(edge.from)?.external_id.as_ref(),
                    self.nodes.get(edge.to)?.external_id.as_ref(),
                    self.relations.name_of(edge.relation)?,
                    edge.edge_key.as_deref(),
                ))
            })
    }

    fn check_endpoints(from: &str, to: &str) -> Result<(), GraphError> {
        if from.is_empty() || to.is_empty() {
            return Err(GraphError::EmptyDocumentId);
        }
        if from == to {
            return Err(GraphError::SelfLink(from.to_owned()));
        }
        Ok(())
    }

    fn views<'store>(
        &'store self,
        list: &'store [Adjacent],
        relation: Option<&str>,
    ) -> Vec<EdgeView<'store>> {
        let relation_filter = match relation {
            None => None,
            Some(name) => match self.relations.id_of(name) {
                Some(relation_id) => Some(relation_id),
                None => return Vec::new(), // no edge has this type
            },
        };
        list.iter()
            .filter(|adjacent| {
                relation_filter.is_none_or(|relation_id| adjacent.relation == relation_id)
            })
            .filter_map(|adjacent| self.view(adjacent))
            .collect()
    }

    fn view(&self, adjacent: &Adjacent) -> Option<EdgeView<'_>> {
        let edge = self.edges.get(adjacent.edge)?;
        Some(EdgeView {
            relation: self.relations.name_of(adjacent.relation)?,
            other_id: self.nodes.get(adjacent.other_node)?.external_id.as_ref(),
            edge_key: edge.edge_key.as_deref(),
            origin: edge.origin,
            props: edge.props.as_deref(),
        })
    }

    /// The node of `external_id`, created as a placeholder if the graph doesn't know it yet.
    fn node_or_placeholder(&mut self, external_id: &str) -> NodeKey {
        if let Some(existing) = self.node_key(external_id) {
            return existing;
        }
        let shared_id: ExternalId = Arc::from(external_id);
        let node_key = self.nodes.insert(GraphNode {
            external_id: Arc::clone(&shared_id),
            outgoing: Vec::new(),
            incoming: Vec::new(),
        });
        self.node_by_id.insert(shared_id, node_key);
        node_key
    }

    /// The edge from `from` to `to` with this type, key and origin, if it exists.
    /// A scan of `from`'s outgoing list, which is short for almost every node.
    fn find_outgoing(
        &self,
        from: NodeKey,
        to: NodeKey,
        relation_id: RelationId,
        edge_key: Option<&str>,
        origin: EdgeOrigin,
    ) -> Option<EdgeKey> {
        self.nodes
            .get(from)?
            .outgoing
            .iter()
            .filter(|adjacent| adjacent.relation == relation_id && adjacent.other_node == to)
            .find(|adjacent| {
                self.edges.get(adjacent.edge).is_some_and(|edge| {
                    edge.origin == origin && edge.edge_key.as_deref() == edge_key
                })
            })
            .map(|adjacent| adjacent.edge)
    }

    fn upsert_edge(
        &mut self,
        from: &str,
        to: &str,
        relation_id: RelationId,
        edge_key: Option<&str>,
        origin: EdgeOrigin,
        props: Option<Box<[u8]>>,
    ) -> Result<EdgeKey, GraphError> {
        // check list capacities before creating nodes, so an error leaves nothing behind
        let from_node = self.node_key(from);
        let to_node = self.node_key(to);
        if let (Some(from_node), Some(to_node)) = (from_node, to_node)
            && let Some(existing) =
                self.find_outgoing(from_node, to_node, relation_id, edge_key, origin)
        {
            if let Some(edge) = self.edges.get_mut(existing) {
                edge.props = props;
            }
            return Ok(existing);
        }
        let outgoing_length = from_node
            .and_then(|key| self.nodes.get(key))
            .map_or(0, |node| node.outgoing.len());
        let incoming_length = to_node
            .and_then(|key| self.nodes.get(key))
            .map_or(0, |node| node.incoming.len());
        let relation_length = self
            .edges_by_relation
            .get(usize::from(relation_id))
            .map_or(0, Vec::len);
        let position_in_outgoing = next_position(outgoing_length)?;
        let position_in_incoming = next_position(incoming_length)?;
        let position_in_relation = next_position(relation_length)?;

        let from_node = self.node_or_placeholder(from);
        let to_node = self.node_or_placeholder(to);
        let new_edge = self.edges.insert(GraphEdge {
            from: from_node,
            to: to_node,
            relation: relation_id,
            edge_key: edge_key.map(Box::from),
            origin,
            props,
            position_in_outgoing,
            position_in_incoming,
            position_in_relation,
        });
        if let Some(node) = self.nodes.get_mut(from_node) {
            node.outgoing.push(Adjacent {
                relation: relation_id,
                other_node: to_node,
                edge: new_edge,
            });
        }
        if let Some(node) = self.nodes.get_mut(to_node) {
            node.incoming.push(Adjacent {
                relation: relation_id,
                other_node: from_node,
                edge: new_edge,
            });
        }
        let relation_index = usize::from(relation_id);
        if self.edges_by_relation.len() <= relation_index {
            self.edges_by_relation
                .resize_with(relation_index + 1, Vec::new);
        }
        if let Some(relation_edges) = self.edges_by_relation.get_mut(relation_index) {
            relation_edges.push(new_edge);
        }
        Ok(new_edge)
    }

    /// Removes an edge from all three lists, then removes either end that has no edges left.
    fn remove_edge(&mut self, edge_key: EdgeKey) {
        let Some(removed) = self.edges.remove(edge_key) else {
            return;
        };

        if let Some(from_node) = self.nodes.get_mut(removed.from)
            && let Some(moved) =
                swap_remove_at(&mut from_node.outgoing, removed.position_in_outgoing)
            && let Some(moved_edge) = self.edges.get_mut(moved.edge)
        {
            moved_edge.position_in_outgoing = removed.position_in_outgoing;
        }
        if let Some(to_node) = self.nodes.get_mut(removed.to)
            && let Some(moved) = swap_remove_at(&mut to_node.incoming, removed.position_in_incoming)
            && let Some(moved_edge) = self.edges.get_mut(moved.edge)
        {
            moved_edge.position_in_incoming = removed.position_in_incoming;
        }
        if let Some(relation_edges) = self
            .edges_by_relation
            .get_mut(usize::from(removed.relation))
            && let Some(moved) = swap_remove_at(relation_edges, removed.position_in_relation)
            && let Some(moved_edge) = self.edges.get_mut(moved)
        {
            moved_edge.position_in_relation = removed.position_in_relation;
        }

        // the graph doesn't know whether a document exists, so a node without edges is useless;
        // the next edge to or from it creates it again
        for node_key in [removed.from, removed.to] {
            if self
                .nodes
                .get(node_key)
                .is_some_and(|node| node.outgoing.is_empty() && node.incoming.is_empty())
            {
                self.remove_node_entry(node_key);
            }
        }
    }

    fn remove_node_entry(&mut self, node_key: NodeKey) {
        if let Some(node) = self.nodes.remove(node_key) {
            self.node_by_id.remove(node.external_id.as_ref());
        }
    }
}
