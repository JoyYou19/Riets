//! Relationships between documents: typed, directed edges kept beside the document shards.
//! A node is a document id. Internal keys are in-memory handles only, never stored or shown.

use std::sync::Arc;

mod error;

pub use error::GraphError;
mod relation_table;

pub use relation_table::{RelationId, RelationTable};
/// A document id, the only identity the graph shares with the document shards.
pub type ExternalId = Arc<str>;
mod store;

pub use store::{Adjacent, EdgeKey, EdgeOrigin, EdgeView, EmbeddedEdge, GraphEdge, GraphNode, GraphStore, NodeKey};