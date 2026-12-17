//! Reading the graph. `graph/edges`: the edges of a set of documents, one step out, in or both
//! ways, with the documents at the other ends
use std::collections::HashMap as StdHashMap;
use std::collections::HashSet;
use std::sync::Arc;

use ahash::{HashMap, HashMapExt};
use core_graph::{EdgeOrigin, EdgeView, GraphStore};
use core_protocol::command_response_definitions::{
    EdgeDirection, GraphEdgeOut, GraphEdgesCommand, GraphEdgesResponse, GraphShortestPathCommand,
    GraphShortestPathResponse, GraphTraverseCommand, GraphTraverseResponse, LookupCommand,
    TotalHits, TraversedNode,
};
use core_protocol::document_out::DocumentOut;
use core_protocol::errors::CorelamoError;
use core_query::resolver::{FieldQuery, resolve_filters};
use indexmap::IndexMap;

use parking_lot::RwLock;
use roaring::RoaringTreemap;
use simd_json::OwnedValue;

use crate::aggregation::docs_or_all;
use crate::shard_for;
use crate::shard_worker::ShardHandle;

use super::ShardManager;

/// One edge copied out of the graph, so the graph's lock isn't held while it is filtered.
struct FoundEdge {
    from: String,
    to: String,
    relation: String,
    edge_key: Option<String>,
    origin: EdgeOrigin,
    props: Option<Box<[u8]>>,
    /// The document at the far end from the requested one.
    other_id: String,
}

/// One requested document's edges after `where`, sorting and paging.
struct DocumentEdges {
    page: Vec<FoundEdge>,
    /// Edges that passed the filters, before paging.
    matching_count: usize,
    /// More edges after this page.
    has_more: bool,
}

impl ShardManager {
    /// `graph/edges`: per requested document, its edges in `direction`, filtered by type and by
    /// `where` on the document at the other end, sorted by type, other end and key, and paged
    /// per document so one hub can't fill the whole reply.
    pub async fn graph_edges(
        &self,
        command: &GraphEdgesCommand,
    ) -> Result<GraphEdgesResponse, CorelamoError> {
        for shard in &self.shards {
            shard.ensure_readable()?;
        }
        let target_filters = self.graph_where_filters(command.where_filters.as_ref())?;
        let requested_ids = unique_in_request_order(&command.ids);

        let graph = Arc::clone(&self.graph);
        let shards = self.shards.clone();
        let ids_for_task = requested_ids.clone();
        let direction = command.direction;
        let relation_types = command.types.clone();
        let offset = command.offset.unwrap_or(0);
        let limit_per_document = command.limit_per_document();
        let edges_per_document = tokio::task::spawn_blocking(move || {
            let found_per_document =
                copy_edges(&graph, &ids_for_task, direction, relation_types.as_deref());
            let mut target_filter = target_filters
                .as_ref()
                .map(|filters| TargetFilter::new(filters, &shards));
            found_per_document
                .into_iter()
                .map(|found_edges| {
                    page_edges(
                        found_edges,
                        target_filter.as_mut(),
                        offset,
                        limit_per_document,
                    )
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| CorelamoError::Internal(format!("graph edges panicked: {error}")))?;

        let mut edges = Vec::new();
        let mut truncated = Vec::new();
        let mut matching_total: usize = 0;
        let mut already_listed = HashSet::new();
        for (document_id, document_edges) in requested_ids.iter().zip(edges_per_document) {
            matching_total = matching_total.saturating_add(document_edges.matching_count);
            if document_edges.has_more {
                truncated.push(document_id.clone());
            }
            for found_edge in document_edges.page {
                // found from both ends when both are requested, or with direction "both"
                let identity = (
                    found_edge.from.clone(),
                    found_edge.to.clone(),
                    found_edge.relation.clone(),
                    found_edge.edge_key.clone(),
                    origin_order(found_edge.origin),
                );
                if already_listed.insert(identity) {
                    edges.push(edge_out(found_edge));
                }
            }
        }

        let nodes = if command.with_documents {
            let node_ids = unique_in_request_order(
                requested_ids
                    .iter()
                    .chain(edges.iter().flat_map(|edge| [&edge.from, &edge.to])),
            );
            self.graph_documents(node_ids, command.return_fields.as_ref())
                .await?
        } else {
            Vec::new()
        };

        let more = !truncated.is_empty();
        Ok(GraphEdgesResponse {
            edges,
            nodes,
            with_documents: command.with_documents,
            truncated,
            total_hits: TotalHits {
                value: matching_total,
                more,
            },
        })
    }
    /// `where` of a graph read
    fn graph_where_filters(
        &self,
        where_filters: Option<&IndexMap<String, OwnedValue>>,
    ) -> Result<Option<StdHashMap<String, FieldQuery>>, CorelamoError> {
        match where_filters {
            Some(where_filters) if !where_filters.is_empty() => {
                let policy = self.policy.read().clone();
                Ok(Some(resolve_filters(
                    where_filters,
                    &self.analyzer_set.read(),
                    &policy,
                    true,
                )?))
            }
            _ => Ok(None),
        }
    }
    /// The documents of `ids` for a graph reply. A placeholder has none and is left out.
    pub(super) async fn graph_documents(
        &self,
        ids: Vec<String>,
        return_fields: Option<&IndexMap<String, bool>>,
    ) -> Result<Vec<(String, DocumentOut)>, CorelamoError> {
        let lookup_command = LookupCommand {
            ids,
            return_fields: return_fields.cloned(),
        };
        Ok(self.lookup(&lookup_command).await?.docs)
    }
    /// `graph/traverse`: walks breadth first from the start documents, up to `max_depth` steps
    /// and `max_nodes` documents. Each document is listed once, at the depth it was first
    /// reached, with the edge it was reached by.
    pub async fn graph_traverse(
        &self,
        command: &GraphTraverseCommand,
    ) -> Result<GraphTraverseResponse, CorelamoError> {
        for shard in &self.shards {
            shard.ensure_readable()?;
        }
        let target_filters = self.graph_where_filters(command.where_filters.as_ref())?;
        let start_ids = unique_in_request_order(&command.from);
        let walk = Walk {
            direction: command.direction,
            relation_types: command.types.clone(),
            max_depth: command.max_depth(),
            max_nodes: command.max_nodes(),
        };
        let graph = Arc::clone(&self.graph);
        let shards = self.shards.clone();
        let (reached, truncated) = tokio::task::spawn_blocking(move || {
            let mut target_filter = target_filters
                .as_ref()
                .map(|filters| TargetFilter::new(filters, &shards));
            walk_breadth_first(
                &graph.read(),
                &shards,
                &start_ids,
                &walk,
                target_filter.as_mut(),
            )
        })
        .await
        .map_err(|error| CorelamoError::Internal(format!("graph traverse panicked: {error}")))?;

        let nodes = if command.with_documents {
            let reached_ids = reached.iter().map(|node| node.id.clone()).collect();
            self.graph_documents(reached_ids, command.return_fields.as_ref())
                .await?
        } else {
            Vec::new()
        };
        Ok(GraphTraverseResponse {
            reached,
            nodes,
            with_documents: command.with_documents,
            truncated,
        })
    }
    /// `graph/shortest_path`: the shortest path from `from` to `to`, counted in edges, searched
    /// from both ends at once. Several equally short paths: one of them, the same one each time
    /// while the graph doesn't change.
    pub async fn graph_shortest_path(
        &self,
        command: &GraphShortestPathCommand,
    ) -> Result<GraphShortestPathResponse, CorelamoError> {
        for shard in &self.shards {
            shard.ensure_readable()?;
        }
        let search = PathSearch {
            from: command.from.clone(),
            to: command.to.clone(),
            direction: command.direction,
            relation_types: command.types.clone(),
            max_depth: command.max_depth(),
        };
        let graph = Arc::clone(&self.graph);
        let shards = self.shards.clone();
        let (found_path, complete) = tokio::task::spawn_blocking(move || {
            find_shortest_path(&graph.read(), &shards, &search)
        })
        .await
        .map_err(|error| {
            CorelamoError::Internal(format!("graph shortest path panicked: {error}"))
        })?;

        let (path, edges) = match found_path {
            Some((path_ids, path_edges)) => (
                Some(path_ids),
                path_edges.into_iter().map(edge_out).collect(),
            ),
            None => (None, Vec::new()),
        };
        let nodes = match (&path, command.with_documents) {
            (Some(path_ids), true) => {
                self.graph_documents(path_ids.clone(), command.return_fields.as_ref())
                    .await?
            }
            _ => Vec::new(),
        };
        Ok(GraphShortestPathResponse {
            path,
            edges,
            nodes,
            with_documents: command.with_documents,
            complete,
        })
    }
}
/// What `graph/traverse` follows, and how far.
pub(crate) struct Walk {
    pub(crate) direction: EdgeDirection,
    pub(crate) relation_types: Option<Vec<String>>,
    pub(crate) max_depth: usize,
    pub(crate) max_nodes: usize,
}

/// Breadth first from `start_ids`. Returns the documents reached (start documents first, at
/// depth 0) and whether `max_nodes` cut the walk short.
pub(super) fn walk_breadth_first(
    graph: &GraphStore,
    shards: &[ShardHandle],
    start_ids: &[String],
    walk: &Walk,
    mut target_filter: Option<&mut TargetFilter<'_>>,
) -> (Vec<TraversedNode>, bool) {
    let mut reached: Vec<TraversedNode> = start_ids
        .iter()
        .map(|start_id| TraversedNode {
            id: start_id.clone(),
            depth: 0,
            via: None,
        })
        .collect();
    let mut visited: HashSet<String> = start_ids.iter().cloned().collect();
    let mut frontier: Vec<String> = start_ids.to_vec();
    let mut reached_count: usize = 0;

    for depth in 1..=walk.max_depth {
        let mut next_frontier = Vec::new();
        for node_id in &frontier {
            // a placeholder reached on the way is listed but not walked through; start
            // documents are always expanded, since they were asked for
            if depth > 1 && !document_exists(shards, node_id) {
                continue;
            }
            let mut edges = edges_of(
                graph,
                node_id,
                walk.direction,
                walk.relation_types.as_deref(),
            );
            sort_edges(&mut edges);
            for edge in edges {
                if visited.contains(&edge.other_id) {
                    continue;
                }
                if let Some(filter) = target_filter.as_mut()
                    && !filter.passes(&edge.other_id)
                {
                    continue;
                }
                if reached_count >= walk.max_nodes {
                    return (reached, true);
                }
                let other_id = edge.other_id.clone();
                visited.insert(other_id.clone());
                next_frontier.push(other_id.clone());
                reached.push(TraversedNode {
                    id: other_id,
                    depth,
                    via: Some(edge_out(edge)),
                });
                reached_count += 1;
            }
        }
        if next_frontier.is_empty() {
            break;
        }
        frontier = next_frontier;
    }
    (reached, false)
}
/// What `graph/shortest_path` looks for.
struct PathSearch {
    from: String,
    to: String,
    direction: EdgeDirection,
    relation_types: Option<Vec<String>>,
    max_depth: usize,
}

/// One end of a two-ended search: every node it reached, with its distance from this end and
/// the node and edge it was reached from.
struct SearchSide {
    origin: String,
    direction: EdgeDirection,
    reached: HashMap<String, (usize, Option<(String, FoundEdge)>)>,
    frontier: Vec<String>,
    depth: usize,
}

impl SearchSide {
    fn new(origin: &str, direction: EdgeDirection) -> Self {
        let mut reached = HashMap::new();
        reached.insert(origin.to_owned(), (0, None));
        Self {
            origin: origin.to_owned(),
            direction,
            reached,
            frontier: vec![origin.to_owned()],
            depth: 0,
        }
    }

    fn distance_to(&self, node_id: &str) -> usize {
        self.reached
            .get(node_id)
            .map_or(usize::MAX, |(distance, _)| *distance)
    }
}

/// Searches from both ends, always growing the smaller frontier by one whole level. Returns
/// the path (ids and edges) or None, and whether the search was complete: false when it gave
/// up at `MAX_VISITED_NODES`, so None doesn't prove there is no path.
type ShortestPath = (Option<(Vec<String>, Vec<FoundEdge>)>, bool);
fn find_shortest_path(
    graph: &GraphStore,
    shards: &[ShardHandle],
    search: &PathSearch,
) -> ShortestPath {
    if search.from == search.to {
        return (Some((vec![search.from.clone()], Vec::new())), true);
    }
    if graph.node_key(&search.from).is_none() || graph.node_key(&search.to).is_none() {
        return (None, true); // one end has no edges at all
    }
    let mut forward = SearchSide::new(&search.from, search.direction);
    let mut backward = SearchSide::new(&search.to, reversed(search.direction));
    let mut visited_count: usize = 2;

    while forward.depth + backward.depth < search.max_depth {
        let grow_forward = forward.frontier.len() <= backward.frontier.len();
        let (growing, other_side) = if grow_forward {
            (&mut forward, &backward)
        } else {
            (&mut backward, &forward)
        };
        growing.depth += 1;
        let mut next_frontier = Vec::new();
        let mut meeting_nodes = Vec::new();
        for node_id in std::mem::take(&mut growing.frontier) {
            if node_id != growing.origin && !document_exists(shards, &node_id) {
                continue; // never walk through a placeholder
            }
            let mut edges = edges_of(
                graph,
                &node_id,
                growing.direction,
                search.relation_types.as_deref(),
            );
            sort_edges(&mut edges);
            for edge in edges {
                if growing.reached.contains_key(&edge.other_id) {
                    continue;
                }
                let other_id = edge.other_id.clone();
                if other_side.reached.contains_key(&other_id)
                    && (other_id == other_side.origin || document_exists(shards, &other_id))
                {
                    meeting_nodes.push(other_id.clone());
                }
                growing.reached.insert(
                    other_id.clone(),
                    (growing.depth, Some((node_id.clone(), edge))),
                );
                next_frontier.push(other_id);
                visited_count += 1;
            }
            if visited_count > GraphShortestPathCommand::MAX_VISITED_NODES {
                return (None, false);
            }
        }
        // finish the whole level first: of the meetings found in it, the shortest one wins
        let best_meeting = meeting_nodes.into_iter().min_by_key(|meeting| {
            forward
                .distance_to(meeting)
                .saturating_add(backward.distance_to(meeting))
        });
        if let Some(meeting) = best_meeting {
            return (Some(join_path(forward, backward, &meeting)), true);
        }
        if next_frontier.is_empty() {
            return (None, true); // this end can't reach anything new: there is no path
        }
        let growing = if grow_forward {
            &mut forward
        } else {
            &mut backward
        };
        growing.frontier = next_frontier;
    }
    (None, true)
}

/// The path through `meeting`: back from it to `from` on the forward side, then on from it to
/// `to` on the backward side. Every edge keeps its real direction.
fn join_path(
    mut forward: SearchSide,
    mut backward: SearchSide,
    meeting: &str,
) -> (Vec<String>, Vec<FoundEdge>) {
    let mut path_ids = vec![meeting.to_owned()];
    let mut path_edges = Vec::new();
    let mut current = meeting.to_owned();
    while let Some((_, Some((previous, edge)))) = forward.reached.remove(&current) {
        path_ids.push(previous.clone());
        path_edges.push(edge);
        current = previous;
    }
    path_ids.reverse();
    path_edges.reverse();
    let mut current = meeting.to_owned();
    while let Some((_, Some((next, edge)))) = backward.reached.remove(&current) {
        path_ids.push(next.clone());
        path_edges.push(edge);
        current = next;
    }
    (path_ids, path_edges)
}

/// The direction the search from the `to` end follows: edges walked backwards.
const fn reversed(direction: EdgeDirection) -> EdgeDirection {
    match direction {
        EdgeDirection::Out => EdgeDirection::In,
        EdgeDirection::In => EdgeDirection::Out,
        EdgeDirection::Both => EdgeDirection::Both,
    }
}
/// `where` on the document at the far end of an edge. E ach shard's passing documents are read
/// once, from one snapshot, the first time a document on that shard is checked.
pub(super) struct TargetFilter<'a> {
    filters: &'a StdHashMap<String, FieldQuery>,
    shards: &'a [ShardHandle],
    passing_by_shard: HashMap<usize, RoaringTreemap>,
}

impl<'a> TargetFilter<'a> {
    fn new(filters: &'a StdHashMap<String, FieldQuery>, shards: &'a [ShardHandle]) -> Self {
        Self {
            filters,
            shards,
            passing_by_shard: HashMap::new(),
        }
    }

    /// False for a placeholder: there is no document to match.
    fn passes(&mut self, document_id: &str) -> bool {
        let Some((shard_index, internal_id)) = document_location(self.shards, document_id) else {
            return false;
        };
        let Some(shard) = self.shards.get(shard_index) else {
            return false;
        };
        let filters = self.filters;
        self.passing_by_shard
            .entry(shard_index)
            .or_insert_with(|| {
                docs_or_all(
                    &shard.shared().snapshot.get(),
                    shard.query_analyzer(),
                    Some(filters),
                )
            })
            .contains(internal_id)
    }
}

pub(super) fn document_location(shards: &[ShardHandle], document_id: &str) -> Option<(usize, u64)> {
    let shard_count = u16::try_from(shards.len()).unwrap_or(u16::MAX);
    let shard_index = usize::from(shard_for(document_id, shard_count));
    let internal_id = shards
        .get(shard_index)?
        .shared()
        .locations
        .get(document_id)
        .map(|location| location.internal_id)?;
    Some((shard_index, internal_id))
}
fn document_exists(shards: &[ShardHandle], document_id: &str) -> bool {
    document_location(shards, document_id).is_some()
}
fn copy_edges(
    graph: &RwLock<GraphStore>,
    requested_ids: &[String],
    direction: EdgeDirection,
    relation_types: Option<&[String]>,
) -> Vec<Vec<FoundEdge>> {
    let graph = graph.read();
    requested_ids
        .iter()
        .map(|document_id| edges_of(&graph, document_id, direction, relation_types))
        .collect()
}

/// One document's edges in `direction`, of the wanted types, copied out of the graph.
fn edges_of(
    graph: &GraphStore,
    document_id: &str,
    direction: EdgeDirection,
    relation_types: Option<&[String]>,
) -> Vec<FoundEdge> {
    let mut found_edges = Vec::new();
    if matches!(direction, EdgeDirection::Out | EdgeDirection::Both) {
        found_edges.extend(
            graph
                .outgoing(document_id, None)
                .iter()
                .filter(|edge| is_wanted_type(edge.relation, relation_types))
                .map(|edge| found_edge(edge, document_id, edge.other_id)),
        );
    }
    if matches!(direction, EdgeDirection::In | EdgeDirection::Both) {
        found_edges.extend(
            graph
                .incoming(document_id, None)
                .iter()
                .filter(|edge| is_wanted_type(edge.relation, relation_types))
                .map(|edge| found_edge(edge, edge.other_id, document_id)),
        );
    }
    found_edges
}

fn found_edge(edge: &EdgeView<'_>, from: &str, to: &str) -> FoundEdge {
    FoundEdge {
        from: from.to_owned(),
        to: to.to_owned(),
        relation: edge.relation.to_owned(),
        edge_key: edge.edge_key.map(str::to_owned),
        origin: edge.origin,
        props: edge.props.map(Box::from),
        other_id: edge.other_id.to_owned(),
    }
}

fn is_wanted_type(relation: &str, relation_types: Option<&[String]>) -> bool {
    relation_types.is_none_or(|wanted_types| {
        wanted_types
            .iter()
            .any(|wanted_type| wanted_type == relation)
    })
}

/// Filters one document's edges by `where`, sorts them (type, other end, key, embedded before
/// explicit) so pages are stable, and cuts the page.
fn page_edges(
    mut found_edges: Vec<FoundEdge>,
    target_filter: Option<&mut TargetFilter<'_>>,
    offset: usize,
    limit_per_document: usize,
) -> DocumentEdges {
    if let Some(target_filter) = target_filter {
        found_edges.retain(|edge| target_filter.passes(&edge.other_id));
    }
    sort_edges(&mut found_edges);
    let matching_count = found_edges.len();
    let page = found_edges
        .into_iter()
        .skip(offset)
        .take(limit_per_document)
        .collect();
    DocumentEdges {
        page,
        matching_count,
        has_more: matching_count > offset.saturating_add(limit_per_document),
    }
}
fn sort_edges(edges: &mut [FoundEdge]) {
    edges.sort_by(|left, right| {
        (
            left.relation.as_str(),
            left.other_id.as_str(),
            left.edge_key.as_deref(),
            origin_order(left.origin),
        )
            .cmp(&(
                right.relation.as_str(),
                right.other_id.as_str(),
                right.edge_key.as_deref(),
                origin_order(right.origin),
            ))
    });
}
fn edge_out(found_edge: FoundEdge) -> GraphEdgeOut {
    // stored as the JSON text it was written with, so it parses back
    let props = found_edge.props.and_then(|props_bytes| {
        let mut props_bytes = props_bytes.into_vec();
        simd_json::to_owned_value(&mut props_bytes).ok()
    });
    GraphEdgeOut {
        from: found_edge.from,
        to: found_edge.to,
        relation: found_edge.relation,
        key: found_edge.edge_key,
        props,
        source: match found_edge.origin {
            EdgeOrigin::Embedded => "embedded",
            EdgeOrigin::Explicit => "explicit",
        },
    }
}

const fn origin_order(origin: EdgeOrigin) -> u8 {
    match origin {
        EdgeOrigin::Embedded => 0,
        EdgeOrigin::Explicit => 1,
    }
}

pub(super) fn unique_in_request_order<'a>(
    ids: impl IntoIterator<Item = &'a String>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .filter(|id| seen.insert(id.as_str()))
        .cloned()
        .collect()
}
