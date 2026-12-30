//! The relationship graph, built from the documents' `relationships` arrays.
//!
//! In this first version the documents are the graph's only source of truth: the graph is
//! rebuilt from them when the database starts, and kept in step on every write. There is no
//! graph WAL, snapshot or `link` command yet; those come later (CHA-503).

use std::sync::Arc;

use core_graph::{EmbeddedEdge, GraphError, GraphStore};
use core_protocol::errors::CorelamoError;
use core_storage::{
    binary_store::{read_document_at_path, read_documents_at_path},
    search_database::DocumentInput,
};
use simd_json::{OwnedValue, prelude::*};

use crate::shared_state::SharedShardState;

/// The document field that lists a document's relationships.
pub const RELATIONSHIPS_FIELD: &str = "relationships";

/// One entry of a document's `relationships`, owned so it outlives the parsed document.
#[derive(Debug, Clone)]
pub struct Relationship {
    pub target: String,
    pub relation: String,
    pub edge_key: Option<String>,
    pub props: Option<Box<[u8]>>,
}

/// What a document says about its relationships.
#[derive(Debug, Clone)]
pub enum RelationshipsField {
    /// No `relationships` field: the document's edges stay as they are.
    Absent,
    /// The field is there: the document's embedded edges become exactly this list.
    Listed(Vec<Relationship>),
}

/// Reads `relationships` from a document. Each entry needs `target` and `type` as text;
/// `key` (text) and `props` (any JSON) are optional.
pub fn read_relationships(
    document_id: &str,
    document: &OwnedValue,
    max_relationships_per_document: usize,
) -> Result<RelationshipsField, String> {
    let Some(field) = document.get(RELATIONSHIPS_FIELD) else {
        return Ok(RelationshipsField::Absent);
    };
    let Some(entries) = field.as_array() else {
        return Err(format!(
            "document '{document_id}': '{RELATIONSHIPS_FIELD}' must be an array"
        ));
    };
    if entries.len() > max_relationships_per_document {
        return Err(format!(
            "document '{document_id}': {} relationships, more than the {max_relationships_per_document} \
             allowed per document (max_relationships_per_document in the database config)",
            entries.len()
        ));
    }
    let mut relationships = Vec::with_capacity(entries.len());
    for (position, entry) in entries.iter().enumerate() {
        let text_of = |name: &str| {
            entry
                .get(name)
                .and_then(|value| value.as_str())
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        };
        let (Some(target), Some(relation)) = (text_of("target"), text_of("type")) else {
            return Err(format!(
                "document '{document_id}': relationship {position} needs 'target' and 'type' as non-empty text"
            ));
        };
        if target == document_id {
            return Err(format!(
                "document '{document_id}': relationship {position} points at the document itself"
            ));
        }
        let props = entry
            .get("props")
            .map(simd_json::to_vec)
            .transpose()
            .map_err(|error| {
                format!("document '{document_id}': relationship {position}: props: {error}")
            })?
            .map(Vec::into_boxed_slice);
        relationships.push(Relationship {
            target,
            relation,
            edge_key: text_of("key"),
            props,
        });
    }
    Ok(RelationshipsField::Listed(relationships))
}

/// Makes the graph match what one document says about its relationships.
pub fn apply_relationships(
    graph: &mut GraphStore,
    document_id: &str,
    field: &RelationshipsField,
) -> Result<(), GraphError> {
    match field {
        RelationshipsField::Absent => Ok(()),
        RelationshipsField::Listed(relationships) => {
            let embedded_edges = relationships
                .iter()
                .map(|relationship| EmbeddedEdge {
                    target: &relationship.target,
                    relation: &relationship.relation,
                    edge_key: relationship.edge_key.as_deref(),
                    props: relationship.props.clone(),
                })
                .collect();
            graph.set_embedded(document_id, embedded_edges)
        }
    }
}

/// A deleted document's own edges are removed. Edges from other documents to it stay, and
/// connect again if a document with that id comes back.
pub fn remove_relationships(graph: &mut GraphStore, document_id: &str) -> Result<(), GraphError> {
    graph.set_embedded(document_id, Vec::new())
}

/// Documents read per batch by `load_shard`, so memory stays bounded on a large shard.
const LOAD_BATCH_DOCUMENTS: usize = 10_000;

/// Adds the relationships of every stored document of one shard to the graph.
/// Returns how many documents were skipped because they couldn't be read or were invalid.
///
/// Documents are read in batches, each segment file once and in offset order. A document
/// whose bytes don't contain `relationships` is not parsed at all, so a database that doesn't
/// use the graph costs one sequential read of its documents.
pub fn load_shard(graph: &mut GraphStore, shared: &SharedShardState) -> usize {
    let documents_directory = shared.root.join("documents");
    let mut located_documents = Vec::with_capacity(shared.ids.len());
    shared.ids.for_each(|external_id, location| {
        located_documents.push((Arc::from(external_id), location));
    });
    located_documents.sort_unstable_by_key(|(_, location)| (location.segment, location.offset));
    let field_name = RELATIONSHIPS_FIELD.as_bytes();
    let mut skipped_documents = 0;
    for batch in located_documents.chunks(LOAD_BATCH_DOCUMENTS) {
        let batch_locations: Vec<(u32, u64)> = batch
            .iter()
            .map(|(_, location)| (location.segment, location.offset))
            .collect();
        let stored_documents: Vec<std::io::Result<_>> =
            match read_documents_at_path(&documents_directory, &batch_locations) {
                Ok(stored_documents) => stored_documents.into_iter().map(Ok).collect(),
                // one unreadable document: read this batch one by one so only it is skipped
                Err(_batch_error) => batch
                    .iter()
                    .map(|(_, location)| {
                        read_document_at_path(
                            &documents_directory,
                            location.segment,
                            location.offset,
                        )
                    })
                    .collect::<Vec<_>>(),
            };
        for ((document_id, _), stored) in batch.iter().zip(stored_documents) {
            let Ok(stored) = stored else {
                skipped_documents += 1;
                continue;
            };
            if !stored
                .source
                .windows(field_name.len())
                .any(|window| window == field_name)
            {
                continue; // no relationships: nothing to add
            }
            if !apply_stored_relationships(graph, document_id, &stored.source) {
                skipped_documents += 1;
            }
        }
    }
    skipped_documents
}

/// Parses one stored document and adds its relationships. False when it can't be used.
fn apply_stored_relationships(graph: &mut GraphStore, document_id: &str, source: &[u8]) -> bool {
    let mut source = source.to_vec();
    let Ok(document) = simd_json::to_owned_value(&mut source) else {
        return false;
    };
    read_relationships(document_id, &document, usize::MAX)
        .is_ok_and(|field| apply_relationships(graph, document_id, &field).is_ok())
}
/// The `relationships` of each document about to be written, in request order. A bad list
/// fails the whole request before anything is stored.
pub fn relationships_of_inputs(
    inputs: &[DocumentInput],
    max_relationships_per_document: usize,
) -> Result<Vec<RelationshipsField>, CorelamoError> {
    let field_name = RELATIONSHIPS_FIELD.as_bytes();
    inputs
        .iter()
        .map(|input| {
            let mentions_field = input
                .source
                .windows(field_name.len())
                .any(|window| window == field_name);
            if !mentions_field {
                return Ok(RelationshipsField::Absent);
            }
            let mut source = input.source.clone();
            let document = simd_json::to_owned_value(&mut source)
                .map_err(|error| CorelamoError::InvalidData(error.to_string()))?;
            read_relationships(
                &input.external_id,
                &document,
                max_relationships_per_document,
            )
            .map_err(CorelamoError::InvalidData)
        })
        .collect()
}
