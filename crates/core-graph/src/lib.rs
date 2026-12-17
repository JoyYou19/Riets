//! Relationships between documents: typed, directed edges kept beside the document shards.
//! A node is a document id. Internal keys are in-memory handles only, never stored or shown.

use std::sync::Arc;
mod error;
pub use error::GraphError;
// pub use
pub mod record;
mod relation_table;
pub use record::GraphRecord;
pub use relation_table::{RelationId, RelationTable};
/// A document id, the only identity the graph shares with the document shards.
pub type ExternalId = Arc<str>;
mod snapshot;
mod store;
pub use snapshot::{
    LoadedSnapshot, decode_snapshot, encode_snapshot, read_snapshot_file, write_snapshot_file,
};
pub use store::{
    Adjacent, EdgeKey, EdgeOrigin, EdgeView, EmbeddedEdge, ExplicitEdgeView, GraphEdge, GraphNode,
    GraphStore, NodeKey,
};
