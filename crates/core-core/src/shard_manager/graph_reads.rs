//! Reading the graph. `graph/edges`: the edges of a set of documents, one step out, in or both
//! ways, with the documents at the other ends 
use std::collections::HashMap as StdHashMap;
use std::collections::HashSet;
use std::sync::Arc;

use ahash::{HashMap, HashMapExt};
use core_graph::{EdgeOrigin, EdgeView, GraphStore};
use core_index::document::policy;
use core_protocol::command_response_definitions::{
    EdgeDirection, GraphEdgeOut, GraphEdgesCommand, GraphEdgesResponse, LookupCommand, TotalHits,
};
use core_protocol::document_out::DocumentOut;
use core_protocol::errors::CorelamoError;
use core_query::resolver::{FieldQuery, resolve_filters};
use indexmap::IndexMap;
use moka::ops::compute::Op;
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
    pub async fn graph_edges(&self, command: &GraphEdgesCommand) -> Result<GraphEdgesResponse, CorelamoError> {
        for shard in &self.shards {
            shard.ensure_readable()?;
        }
        let target_filters =self.graph_where_filters(command.where_filters.as_ref())?;
        let requested_ids = unique_in_request_order(&command.ids);

        let graph = Arc::clone(&self.graph);
        let shards = self.shards.clone();
        let ids_for_task = requested_ids.clone();
        let direction = command.direction;
        let relation_types = command.types.clone();
        let offset = command.offset.unwrap_or(0);
        let limit_per_document = command.limit_per_document();
        let edges_per_document = tokio::task::spawn_blocking(move || {
            let found_per_document = copy_edges(&graph, &ids_for_task, direction, relation_types.as_deref());
            let mut target_filter = target_filters
                .as_ref()
                .map(|filters| TargetFilter::new(filters, &shards));
            found_per_document
                .into_iter()
                .map(|found_edges| page_edges(found_edges, target_filter.as_mut(), offset, limit_per_document))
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
            self.graph_documents(node_ids, command.return_fields.as_ref()).await?
            
        } else {
            Vec::new()
        };

        let more = !truncated.is_empty();
        Ok(GraphEdgesResponse {
            edges,
            nodes,
            with_documents: command.with_documents,
            truncated,
            total_hits: TotalHits { value: matching_total, more },
        })
    }
    /// `where` of a graph read
    fn graph_where_filters(
        &self,
        where_filters:Option<&IndexMap<String, OwnedValue>>
    )-> Result<Option<StdHashMap<String , FieldQuery>>, CorelamoError>{
        match where_filters{
            Some(where_filters) if !where_filters.is_empty() => {
                let policy = self.policy.read().clone();
                Ok(Some(resolve_filters(where_filters, &self.analyzer_set.read(), &policy, true)?))
            }
            _ => Ok(None)
        }
    }
      /// The documents of `ids` for a graph reply. A placeholder has none and is left out.
    async fn graph_documents(
        &self,
        ids: Vec<String>,
        return_fields: Option<&IndexMap<String, bool>>,
    ) -> Result<Vec<(String, DocumentOut)>, CorelamoError> {
        let lookup_command = LookupCommand { ids, return_fields: return_fields.cloned() };
        Ok(self.lookup(&lookup_command).await?.docs)
    }
}

/// `where` on the document at the far end of an edge. E ach shard's passing documents are read
/// once, from one snapshot, the first time a document on that shard is checked.
struct TargetFilter<'a> {
    filters: &'a StdHashMap<String, FieldQuery>,
    shards: &'a [ShardHandle],
    passing_by_shard: HashMap<usize, RoaringTreemap>,
}

impl<'a> TargetFilter<'a> {
    fn new(filters: &'a StdHashMap<String, FieldQuery>, shards: &'a [ShardHandle]) -> Self {
        Self { filters, shards, passing_by_shard: HashMap::new() }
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
            .or_insert_with(|| docs_or_all(&shard.shared().snapshot.get(), shard.query_analyzer(), Some(filters)))
            .contains(internal_id)
    }
}

fn document_location(shards: &[ShardHandle], document_id: &str) -> Option<(usize, u64)>{
    let shard_count =u16::try_from(shards.len()).unwrap_or(u16::MAX);
    let shard_index = usize::from(shard_for(document_id, shard_count));
    let internal_id = shards
            .get(shard_index)?
            .shared()
            .locations
            .get(document_id)
            .map(|location| location.internal_id)?;
        Some((shard_index, internal_id))
}
fn document_exists(shards: &[ShardHandle], document_id: &str) -> bool{
    document_location(shards, document_id).is_some()
}
fn copy_edges(graph: &RwLock<GraphStore>, requested_ids: &[String], direction: EdgeDirection,
              relation_types: Option<&[String]>) -> Vec<Vec<FoundEdge>> {
    let graph = graph.read();
    requested_ids.iter().map(|document_id| edges_of(&graph, document_id, direction, relation_types)).collect()
}

/// One document's edges in `direction`, of the wanted types, copied out of the graph.
fn edges_of(graph: &GraphStore, document_id: &str, direction: EdgeDirection,
            relation_types: Option<&[String]>) -> Vec<FoundEdge> {
    let mut found_edges = Vec::new();
    if matches!(direction, EdgeDirection::Out | EdgeDirection::Both) {
        found_edges.extend(graph.outgoing(document_id, None).iter()
            .filter(|edge| is_wanted_type(edge.relation, relation_types))
            .map(|edge| found_edge(edge, document_id, edge.other_id)));
    }
    if matches!(direction, EdgeDirection::In | EdgeDirection::Both) {
        found_edges.extend(graph.incoming(document_id, None).iter()
            .filter(|edge| is_wanted_type(edge.relation, relation_types))
            .map(|edge| found_edge(edge, edge.other_id, document_id)));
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
    relation_types.is_none_or(|wanted_types| wanted_types.iter().any(|wanted_type| wanted_type == relation))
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
    let page = found_edges.into_iter().skip(offset).take(limit_per_document).collect();
    DocumentEdges {
        page,
        matching_count,
        has_more: matching_count > offset.saturating_add(limit_per_document),
    }
}
fn sort_edges(edges:&mut [FoundEdge]){
    edges.sort_by(|left,right|{
        (left.relation.as_str(), left.other_id.as_str(), left.edge_key.as_deref(), origin_order(left.origin)).cmp(&(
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

fn unique_in_request_order<'a>(ids: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.into_iter().filter(|id| seen.insert(id.as_str())).cloned().collect()
}