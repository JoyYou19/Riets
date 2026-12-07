
use crate::command_response_definitions::search_command_def::TotalHits;
use crate::command_response_definitions::{Command, ResponseData, parse_json_command};
use crate::document_out::DocumentOut;
use crate::errors::CorelamoError;
use indexmap::IndexMap;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use simd_json::{OwnedValue, json};
use simd_json::owned::Object;





#[derive(Debug,Clone,Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkEdge{
    pub from:String,
    pub to:String,
    #[serde(rename="type")]
    pub relation:String,
    //Tells apart several edges of the same type between
    pub key: Option<String>,
    pub props:Option<OwnedValue>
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
            return Err(CorelamoError::InvalidData("the request needs at least one edge".into()));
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
            return invalid(format!("graph/edges takes at most {} ids, got {}", Self::MAX_IDS, command.ids.len()));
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
        if command.types.as_ref().is_some_and(|types| types.is_empty() || types.iter().any(String::is_empty)) {
            return invalid("graph/edges: types must list at least one non-empty type".to_owned());
        }
        if command.return_fields.is_some() && !command.with_documents {
            return invalid("graph/edges: return_fields needs \"with_documents\": true".to_owned());
        }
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

impl ResponseData for GraphEdgesResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let edges: Vec<OwnedValue> = self
            .edges
            .iter()
            .map(|edge| {
                let mut edge_object = Object::new();
                edge_object.insert("from".into(), OwnedValue::from(edge.from.clone()));
                edge_object.insert("to".into(), OwnedValue::from(edge.to.clone()));
                edge_object.insert("type".into(), OwnedValue::from(edge.relation.clone()));
                edge_object.insert("key".into(), edge.key.clone().map_or_else(|| OwnedValue::from(()), OwnedValue::from));
                edge_object.insert("props".into(), edge.props.clone().unwrap_or_else(|| OwnedValue::from(())));
                edge_object.insert("source".into(), OwnedValue::from(edge.source));
                OwnedValue::from(edge_object)
            })
            .collect();
        let mut reply = Object::new();
        reply.insert("edges".into(), OwnedValue::from(edges));
        if self.with_documents {
            let mut nodes = Object::new();
            for (document_id, document) in &self.nodes {
                nodes.insert(document_id.clone(), document.value()?.into_owned());
            }
            reply.insert("nodes".into(), OwnedValue::from(nodes));
        }
        let truncated: Vec<OwnedValue> = self.truncated.iter().cloned().map(OwnedValue::from).collect();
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


