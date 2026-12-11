use crate::command_response_definitions::search_command_def::TotalHits;
use crate::command_response_definitions::{Command, ResponseData, parse_json_command};
use crate::document_out::DocumentOut;
use crate::errors::CorelamoError;
use indexmap::IndexMap;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use simd_json::owned::Object;
use simd_json::{OwnedValue, json};
fn edges_json(edges: &[GraphEdgeOut]) -> OwnedValue {
    OwnedValue::from(edges.iter().map(GraphEdgeOut::to_json).collect::<Vec<_>>())
}

/// `{ id: document }` for the `nodes` part of a graph reply.
pub(super) fn documents_json(
    documents: &[(String, DocumentOut)],
) -> Result<OwnedValue, CorelamoError> {
    let mut nodes = Object::new();
    for (document_id, document) in documents {
        nodes.insert(document_id.clone(), document.value()?.into_owned());
    }
    Ok(OwnedValue::from(nodes))
}
pub(crate) fn check_graph_read_options(
    command_name: &str,
    types: Option<&Vec<String>>,
    return_fields: Option<&IndexMap<String, bool>>,
    with_documents: bool,
) -> Result<(), CorelamoError> {
    if types.is_some_and(|types| types.is_empty() || types.iter().any(String::is_empty)) {
        return Err(CorelamoError::InvalidData(format!(
            "{command_name}: types must list at least one non-empty type"
        )));
    }
    if return_fields.is_some() && !with_documents {
        return Err(CorelamoError::InvalidData(format!(
            "{command_name}: return_fields needs \"with_documents\": true"
        )));
    }
    Ok(())
}
pub(crate) fn traversed_nodes_json(nodes: &[TraversedNode]) -> OwnedValue {
    let nodes_json: Vec<OwnedValue> = nodes
        .iter()
        .map(|node| {
            let mut node_object = Object::new();
            node_object.insert("id".into(), OwnedValue::from(node.id.clone()));
            node_object.insert(
                "depth".into(),
                OwnedValue::from(u64::try_from(node.depth).unwrap_or(u64::MAX)),
            );
            node_object.insert(
                "via".into(),
                node.via
                    .as_ref()
                    .map_or_else(|| OwnedValue::from(()), GraphEdgeOut::to_json),
            );
            OwnedValue::from(node_object)
        })
        .collect();
    OwnedValue::from(nodes_json)
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkEdge {
    pub from: String,
    pub to: String,
    #[serde(rename = "type")]
    pub relation: String,
    //Tells apart several edges of the same type between
    pub key: Option<String>,
    pub props: Option<OwnedValue>,
}

/// A request body that is a JSON array of edges, at least one: `graph/link` and `graph/unlink`.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct EdgeList<Edge> {
    pub edges: Vec<Edge>,
}

impl<Edge: DeserializeOwned> Command for EdgeList<Edge> {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        let command: Self = parse_json_command(body)?;
        if command.edges.is_empty() {
            return Err(CorelamoError::InvalidData(
                "the request needs at least one edge".into(),
            ));
        }
        Ok(command)
    }
}

/// `graph/link`: explicit edges to create, or whose props to replace.
pub type LinkCommand = EdgeList<LinkEdge>;

/// One explicit edge to remove. `key` must match the key it was linked with.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnlinkEdge {
    pub from: String,
    pub to: String,
    #[serde(rename = "type")]
    pub relation: String,
    pub key: Option<String>,
}

/// `graph/unlink`: explicit edges to remove.
pub type UnlinkCommand = EdgeList<UnlinkEdge>;

/// Which way `graph/edges` follows edges from each requested document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeDirection {
    /// Edges going out of the document (the default).
    #[default]
    Out,
    /// Edges pointing at the document.
    In,
    Both,
}

/// `graph/edges`: the edges of a set of documents, one step, with the documents at the other
/// ends. Embedded and explicit edges together, as aggregations see them.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphEdgesCommand {
    pub ids: Vec<String>,
    #[serde(default)]
    pub direction: EdgeDirection,
    /// Only edges of these types. None: every type.
    pub types: Option<Vec<String>>,
    /// Filter on the document at the other end, in the same grammar as `filters`.
    #[serde(rename = "where")]
    pub where_filters: Option<IndexMap<String, OwnedValue>>,
    /// Edges per requested document, after `offset`.
    pub limit: Option<usize>,
    /// Edges skipped per requested document.
    pub offset: Option<usize>,
    /// Also return the documents at both ends of the listed edges.
    #[serde(default)]
    pub with_documents: bool,
    pub return_fields: Option<IndexMap<String, bool>>,
}

impl GraphEdgesCommand {
    pub const MAX_IDS: usize = 1_000;
    pub const DEFAULT_LIMIT_PER_DOCUMENT: usize = 100;
    pub const MAX_LIMIT_PER_DOCUMENT: usize = 1_000;
    /// ids × limit: the most edges one reply can hold.
    pub const MAX_EDGES_PER_REPLY: usize = 10_000;

    #[must_use]
    pub fn limit_per_document(&self) -> usize {
        self.limit.unwrap_or(Self::DEFAULT_LIMIT_PER_DOCUMENT)
    }
}

impl Command for GraphEdgesCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        let command: Self = parse_json_command(body)?;
        let invalid = |message: String| Err(CorelamoError::InvalidData(message));
        if command.ids.is_empty() {
            return invalid("graph/edges requires at least one id".to_owned());
        }
        if command.ids.len() > Self::MAX_IDS {
            return invalid(format!(
                "graph/edges takes at most {} ids, got {}",
                Self::MAX_IDS,
                command.ids.len()
            ));
        }
        if command.ids.iter().any(String::is_empty) {
            return invalid("graph/edges: an id is empty".to_owned());
        }
        let limit_per_document = command.limit_per_document();
        if limit_per_document == 0 || limit_per_document > Self::MAX_LIMIT_PER_DOCUMENT {
            return invalid(format!(
                "graph/edges: limit must be 1 to {}, got {limit_per_document}",
                Self::MAX_LIMIT_PER_DOCUMENT
            ));
        }
        if command.ids.len().saturating_mul(limit_per_document) > Self::MAX_EDGES_PER_REPLY {
            return invalid(format!(
                "graph/edges: ids × limit may be at most {}, got {} × {limit_per_document}; use a smaller limit",
                Self::MAX_EDGES_PER_REPLY,
                command.ids.len()
            ));
        }
        check_graph_read_options(
            "graph/edges",
            command.types.as_ref(),
            command.return_fields.as_ref(),
            command.with_documents,
        )?;
        Ok(command)
    }
}

/// One edge in a `graph/edges` reply.
pub struct GraphEdgeOut {
    pub from: String,
    pub to: String,
    pub relation: String,
    pub key: Option<String>,
    pub props: Option<OwnedValue>,
    /// "embedded" or "explicit". Only explicit edges can be unlinked.
    pub source: &'static str,
}

pub struct GraphEdgesResponse {
    pub edges: Vec<GraphEdgeOut>,
    /// Documents at both ends of the listed edges. A placeholder has none, so it is missing.
    pub nodes: Vec<(String, DocumentOut)>,
    pub with_documents: bool,
    /// Requested ids that have more edges after this page.
    pub truncated: Vec<String>,
    /// value: edges that passed the filters, over all requested ids, before paging.
    pub total_hits: TotalHits,
}

impl GraphEdgeOut {
    fn to_json(&self) -> OwnedValue {
        let mut edge_object = Object::new();
        edge_object.insert("from".into(), OwnedValue::from(self.from.clone()));
        edge_object.insert("to".into(), OwnedValue::from(self.to.clone()));
        edge_object.insert("type".into(), OwnedValue::from(self.relation.clone()));
        edge_object.insert(
            "key".into(),
            self.key
                .clone()
                .map_or_else(|| OwnedValue::from(()), OwnedValue::from),
        );
        edge_object.insert(
            "props".into(),
            self.props.clone().unwrap_or_else(|| OwnedValue::from(())),
        );
        edge_object.insert("source".into(), OwnedValue::from(self.source));
        OwnedValue::from(edge_object)
    }
}

impl ResponseData for GraphEdgesResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let mut reply = Object::new();
        reply.insert("edges".into(), edges_json(&self.edges));
        if self.with_documents {
            reply.insert("nodes".into(), documents_json(&self.nodes)?);
        }
        let truncated: Vec<OwnedValue> = self
            .truncated
            .iter()
            .cloned()
            .map(OwnedValue::from)
            .collect();
        reply.insert("truncated".into(), OwnedValue::from(truncated));
        Ok(OwnedValue::from(reply))
    }

    fn extra_fields(&self) -> Vec<(String, OwnedValue)> {
        vec![(
            "total_hits".to_owned(),
            json!({ "value": self.total_hits.value, "more": self.total_hits.more }),
        )]
    }
}

/// `graph/traverse`: a breadth-first walk from a set of documents, up to `max_depth` steps.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphTraverseCommand {
    pub from: Vec<String>,
    #[serde(default)]
    pub direction: EdgeDirection,
    /// Only follow edges of these types. None: every type.
    pub types: Option<Vec<String>>,
    pub max_depth: Option<usize>,
    /// Filter on every document reached. One that fails is not returned and not walked
    /// through. The start documents are not filtered.
    #[serde(rename = "where")]
    pub where_filters: Option<IndexMap<String, OwnedValue>>,
    /// Most documents to reach, start documents not counted.
    pub max_nodes: Option<usize>,
    #[serde(default)]
    pub with_documents: bool,
    pub return_fields: Option<IndexMap<String, bool>>,
}

impl GraphTraverseCommand {
    pub const MAX_START_IDS: usize = 1_000;
    pub const DEFAULT_MAX_DEPTH: usize = 2;
    pub const MAX_DEPTH: usize = 5;
    pub const DEFAULT_MAX_NODES: usize = 1_000;
    pub const MAX_NODES: usize = 10_000;

    #[must_use]
    pub fn max_depth(&self) -> usize {
        self.max_depth.unwrap_or(Self::DEFAULT_MAX_DEPTH)
    }

    #[must_use]
    pub fn max_nodes(&self) -> usize {
        self.max_nodes.unwrap_or(Self::DEFAULT_MAX_NODES)
    }
}

impl Command for GraphTraverseCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        let command: Self = parse_json_command(body)?;
        let invalid = |message: String| Err(CorelamoError::InvalidData(message));
        if command.from.is_empty() || command.from.iter().any(String::is_empty) {
            return invalid("graph/traverse: from must list at least one non-empty id".to_owned());
        }
        if command.from.len() > Self::MAX_START_IDS {
            return invalid(format!(
                "graph/traverse: from takes at most {} ids, got {}",
                Self::MAX_START_IDS,
                command.from.len()
            ));
        }
        if command.max_depth() == 0 || command.max_depth() > Self::MAX_DEPTH {
            return invalid(format!(
                "graph/traverse: max_depth must be 1 to {}, got {}",
                Self::MAX_DEPTH,
                command.max_depth()
            ));
        }
        if command.max_nodes() == 0 || command.max_nodes() > Self::MAX_NODES {
            return invalid(format!(
                "graph/traverse: max_nodes must be 1 to {}, got {}",
                Self::MAX_NODES,
                command.max_nodes()
            ));
        }
        check_graph_read_options(
            "graph/traverse",
            command.types.as_ref(),
            command.return_fields.as_ref(),
            command.with_documents,
        )?;
        Ok(command)
    }
}

/// One document a traversal reached.
pub struct TraversedNode {
    pub id: String,
    /// Steps from the nearest start document. Start documents have depth 0.
    pub depth: usize,
    /// The edge it was first reached by. None for start documents.
    pub via: Option<GraphEdgeOut>,
}

pub struct GraphTraverseResponse {
    /// Start documents first, then by depth, in the order they were reached.
    pub reached: Vec<TraversedNode>,
    pub nodes: Vec<(String, DocumentOut)>,
    pub with_documents: bool,
    /// The walk stopped at `max_nodes`: more documents are reachable within `max_depth`.
    pub truncated: bool,
}

impl ResponseData for GraphTraverseResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let _reached: Vec<OwnedValue> = self
            .reached
            .iter()
            .map(|node| {
                let mut node_object = Object::new();
                node_object.insert("id".into(), OwnedValue::from(node.id.clone()));
                node_object.insert(
                    "depth".into(),
                    OwnedValue::from(u64::try_from(node.depth).unwrap_or(u64::MAX)),
                );
                node_object.insert(
                    "via".into(),
                    node.via
                        .as_ref()
                        .map_or_else(|| OwnedValue::from(()), GraphEdgeOut::to_json),
                );
                OwnedValue::from(node_object)
            })
            .collect();
        let mut reply = Object::new();
        reply.insert("reached".into(), traversed_nodes_json(&self.reached));
        if self.with_documents {
            reply.insert("nodes".into(), documents_json(&self.nodes)?);
        }
        reply.insert("truncated".into(), OwnedValue::from(self.truncated));
        Ok(OwnedValue::from(reply))
    }

    fn extra_fields(&self) -> Vec<(String, OwnedValue)> {
        vec![(
            "total_hits".to_owned(),
            json!({ "value": self.reached.len(), "more": self.truncated }),
        )]
    }
}

/// `graph/shortest_path`: the shortest path between two documents, counted in edges.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphShortestPathCommand {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub direction: EdgeDirection,
    /// Only follow edges of these types. None: every type.
    pub types: Option<Vec<String>>,
    /// Longest path looked for, in edges.
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub with_documents: bool,
    pub return_fields: Option<IndexMap<String, bool>>,
}

impl GraphShortestPathCommand {
    pub const DEFAULT_MAX_DEPTH: usize = 6;
    pub const MAX_DEPTH: usize = 10;
    /// The search gives up after visiting this many documents (both ends together).
    pub const MAX_VISITED_NODES: usize = 100_000;

    #[must_use]
    pub fn max_depth(&self) -> usize {
        self.max_depth.unwrap_or(Self::DEFAULT_MAX_DEPTH)
    }
}

impl Command for GraphShortestPathCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        let command: Self = parse_json_command(body)?;
        if command.from.is_empty() || command.to.is_empty() {
            return Err(CorelamoError::InvalidData(
                "graph/shortest_path: from and to must not be empty".to_owned(),
            ));
        }
        if command.max_depth() == 0 || command.max_depth() > Self::MAX_DEPTH {
            return Err(CorelamoError::InvalidData(format!(
                "graph/shortest_path: max_depth must be 1 to {}, got {}",
                Self::MAX_DEPTH,
                command.max_depth()
            )));
        }
        check_graph_read_options(
            "graph/shortest_path",
            command.types.as_ref(),
            command.return_fields.as_ref(),
            command.with_documents,
        )?;
        Ok(command)
    }
}

pub struct GraphShortestPathResponse {
    /// The ids along the path, `from` first and `to` last. None: no path within `max_depth`.
    pub path: Option<Vec<String>>,
    /// The edges between them, in path order, each with its real direction.
    pub edges: Vec<GraphEdgeOut>,
    pub nodes: Vec<(String, DocumentOut)>,
    pub with_documents: bool,
    /// False when the search stopped at `MAX_VISITED_NODES`, so `path: null` proves nothing.
    pub complete: bool,
}

impl ResponseData for GraphShortestPathResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let mut reply = Object::new();
        let path = self.path.as_ref().map_or_else(
            || OwnedValue::from(()),
            |path| {
                OwnedValue::from(
                    path.iter()
                        .cloned()
                        .map(OwnedValue::from)
                        .collect::<Vec<_>>(),
                )
            },
        );
        reply.insert("path".into(), path);
        reply.insert("edges".into(), edges_json(&self.edges));
        if self.with_documents {
            reply.insert("nodes".into(), documents_json(&self.nodes)?);
        }
        reply.insert("complete".into(), OwnedValue::from(self.complete));
        Ok(OwnedValue::from(reply))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchGraph {
    //search only documents walk reaches
    pub restrict: Option<GraphWalkSpec>,
    //Rank documents closer to these documents higher
    // pub boost: Option<GraphWalk>,
    pub expand: Option<GraphExpandSpec>,
}

impl SearchGraph {
    pub fn check(&self) -> Result<(), CorelamoError> {
        if self.restrict.is_none() && self.expand.is_none() {
            return Err(CorelamoError::InvalidData(
                "graph: give restrict or expand".to_owned(),
            ));
        }
        if let Some(restrict) = &self.restrict {
            restrict.check("graph.restrict")?;
        }
        if let Some(expand) = &self.expand {
            expand.check()?;
        }
        Ok(())
    }
}
/// A walk for `restrict` or `boost`: from these documents, these types, this far.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphWalkSpec {
    pub from: Vec<String>,
    #[serde(default)]
    pub direction: EdgeDirection,
    pub types: Option<Vec<String>>,
    pub max_depth: Option<usize>,
    pub max_nodes: Option<usize>,
}

impl GraphWalkSpec {
    pub const MAX_START_IDS: usize = 1_000;
    pub const DEFAULT_MAX_DEPTH: usize = 1;
    pub const MAX_DEPTH: usize = 5;
    pub const DEFAULT_MAX_NODES: usize = 10_000;
    /// More than traverse allows: these documents are not returned, only searched in.
    pub const MAX_NODES: usize = 100_000;

    #[must_use]
    pub fn max_depth(&self) -> usize {
        self.max_depth.unwrap_or(Self::DEFAULT_MAX_DEPTH)
    }

    #[must_use]
    pub fn max_nodes(&self) -> usize {
        self.max_nodes.unwrap_or(Self::DEFAULT_MAX_NODES)
    }

    pub fn check(&self, name: &str) -> Result<(), CorelamoError> {
        let invalid = |message: String| Err(CorelamoError::InvalidData(message));
        if self.from.is_empty() || self.from.iter().any(String::is_empty) {
            return invalid(format!("{name}: from must list at least one non-empty id"));
        }
        if self.from.len() > Self::MAX_START_IDS {
            return invalid(format!(
                "{name}: from takes at most {} ids",
                Self::MAX_START_IDS
            ));
        }
        if self.max_depth() == 0 || self.max_depth() > Self::MAX_DEPTH {
            return invalid(format!(
                "{name}: max_depth must be 1 to {}",
                Self::MAX_DEPTH
            ));
        }
        if self.max_nodes() == 0 || self.max_nodes() > Self::MAX_NODES {
            return invalid(format!(
                "{name}: max_nodes must be 1 to {}",
                Self::MAX_NODES
            ));
        }
        check_graph_read_options(name, self.types.as_ref(), None, false)
    }
}

/// `expand`: for each hit on the page, the documents connected to it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphExpandSpec {
    #[serde(default)]
    pub direction: EdgeDirection,
    pub types: Option<Vec<String>>,
    pub max_depth: Option<usize>,
    /// Most connected documents per hit.
    pub max_per_hit: Option<usize>,
    #[serde(default)]
    pub with_documents: bool,
    pub return_fields: Option<IndexMap<String, bool>>,
}

impl GraphExpandSpec {
    pub const DEFAULT_MAX_DEPTH: usize = 1;
    pub const MAX_DEPTH: usize = 3;
    pub const DEFAULT_MAX_PER_HIT: usize = 20;
    pub const MAX_PER_HIT: usize = 1_000;

    #[must_use]
    pub fn max_depth(&self) -> usize {
        self.max_depth.unwrap_or(Self::DEFAULT_MAX_DEPTH)
    }

    #[must_use]
    pub fn max_per_hit(&self) -> usize {
        self.max_per_hit.unwrap_or(Self::DEFAULT_MAX_PER_HIT)
    }

    fn check(&self) -> Result<(), CorelamoError> {
        if self.max_depth() == 0 || self.max_depth() > Self::MAX_DEPTH {
            return Err(CorelamoError::InvalidData(format!(
                "graph.expand: max_depth must be 1 to {}",
                Self::MAX_DEPTH
            )));
        }
        if self.max_per_hit() == 0 || self.max_per_hit() > Self::MAX_PER_HIT {
            return Err(CorelamoError::InvalidData(format!(
                "graph.expand: max_per_hit must be 1 to {}",
                Self::MAX_PER_HIT
            )));
        }
        check_graph_read_options(
            "graph.expand",
            self.types.as_ref(),
            self.return_fields.as_ref(),
            self.with_documents,
        )
    }
}
/// One entry of `boost` in a search: documents matching it rank higher.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoostSpec {
    /// Documents matching this filter (same syntax as `filters`) all rank as first.
    #[serde(rename = "where")]
    pub where_filters: Option<IndexMap<String, OwnedValue>>,
    /// Documents nearer the walk's start rank higher.
    pub graph: Option<GraphWalkSpec>,
    pub weight: Option<f32>,
}

impl BoostSpec {
    pub const MAX_BOOSTS: usize = 10;
    pub const DEFAULT_WEIGHT: f32 = 1.0;
    pub const MAX_WEIGHT: f32 = 10.0;

    #[must_use]
    pub fn weight(&self) -> f32 {
        self.weight.unwrap_or(Self::DEFAULT_WEIGHT)
    }

    pub fn check_all(boosts: &[Self]) -> Result<(), CorelamoError> {
        if boosts.len() > Self::MAX_BOOSTS {
            return Err(CorelamoError::InvalidData(format!(
                "boost: at most {} entries",
                Self::MAX_BOOSTS
            )));
        }
        for (position, boost) in boosts.iter().enumerate() {
            let name = format!("boost[{position}]");
            match (&boost.where_filters, &boost.graph) {
                (Some(where_filters), None) if !where_filters.is_empty() => {}
                (None, Some(graph_walk)) => graph_walk.check(&name)?,
                _ => {
                    return Err(CorelamoError::InvalidData(format!(
                        "{name}: give exactly one of a non-empty \"where\" or \"graph\""
                    )));
                }
            }
            if !(boost.weight() > 0.0 && boost.weight() <= Self::MAX_WEIGHT) {
                return Err(CorelamoError::InvalidData(format!(
                    "{name}: weight must be above 0 and at most {}",
                    Self::MAX_WEIGHT
                )));
            }
        }
        Ok(())
    }
}

//graph verification
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphVerifyCommand {
    #[serde(default)]
    pub repair: bool,
}
impl Command for GraphVerifyCommand {}
/// Differences between the live graph and what it's built from, for one kind of edge.
#[derive(Debug, Default)]
pub struct GraphDrift {
    pub missing_from_graph: usize,
    pub extra_in_graph: usize,
    /// up to 20 of each, as "from -TYPE-> to" (with "#key" when set)
    pub missing_examples: Vec<String>,
    pub extra_examples: Vec<String>,
}

impl GraphDrift {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.missing_from_graph == 0 && self.extra_in_graph == 0
    }
}

pub struct GraphVerifyResponse {
    pub embedded: GraphDrift,
    pub explicit: GraphDrift,
    pub repaired: bool,
}
/// One kind of edge's differences as JSON.
fn drift_json(drift: &GraphDrift) -> OwnedValue {
    let texts = |examples: &[String]| {
        OwnedValue::from(
            examples
                .iter()
                .cloned()
                .map(OwnedValue::from)
                .collect::<Vec<_>>(),
        )
    };
    let mut reply = Object::new();
    reply.insert(
        "missing_from_graph".into(),
        OwnedValue::from(drift.missing_from_graph as u64),
    );
    reply.insert(
        "extra_in_graph".into(),
        OwnedValue::from(drift.extra_in_graph as u64),
    );
    reply.insert("missing".into(), texts(&drift.missing_examples));
    reply.insert("extra".into(), texts(&drift.extra_examples));
    OwnedValue::from(reply)
}

impl ResponseData for GraphVerifyResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let mut reply = Object::new();
        reply.insert(
            "consistent".into(),
            OwnedValue::from(self.embedded.is_empty() && self.explicit.is_empty()),
        );
        reply.insert("repaired".into(), OwnedValue::from(self.repaired));
        reply.insert("embedded".into(), drift_json(&self.embedded));
        reply.insert("explicit".into(), drift_json(&self.explicit));
        Ok(OwnedValue::from(reply))
    }
}
