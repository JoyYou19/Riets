//! Writing and reading documents, and the list of every field name seen (`all_fields`).

use std::collections::BTreeSet;

use ahash::{HashMap, HashMapExt};
use core_index::document::policy::FieldKind;
use core_protocol::command_response_definitions::{LookupCommand, LookupResponse};
use core_protocol::errors::CorelamoError;
use core_storage::document_projections::id_path_to_strip;
use core_storage::document_store::StoredDocument;
use core_storage::search_database::{DeleteReport, DocumentInput, InsertReport, ReplaceReport};
use core_timing::timed;
use simd_json::OwnedValue;
use tokio::task::JoinSet;

use crate::graph_relationships::{
    apply_relationships, read_relationships, relationships_of_inputs, remove_relationships,
};
use crate::shard_manager_helpers::WriteReport;

use super::ShardManager;

impl ShardManager {
    // --- writes ---

    #[timed(inserting)]
    pub async fn insert(
        &self,
        inputs: Vec<DocumentInput>,
        user: String,
    ) -> Result<InsertReport, CorelamoError> {
        let started = std::time::Instant::now();
        let total_bytes: u64 = inputs
            .iter()
            .map(|document| document.source.len() as u64)
            .sum();
        self.update_all_fields_for(&inputs)?;
        // read before the write, so a bad `relationships` list rejects the request with nothing stored
        let max_relationships_per_document = self.options.read().max_relationships_per_document;
        let relationships = relationships_of_inputs(&inputs, max_relationships_per_document)?;
        let ids: Vec<String> = inputs
            .iter()
            .map(|input| input.external_id.clone())
            .collect();
        let mut report = self
            .fan_out_all_shards(
                inputs,
                |document| document.external_id.as_str(),
                |shard, batch| {
                    let user = user.clone();
                    async move { shard.insert(batch, user).await }
                },
            )
            .await?;
        self.update_graph_after_write(&mut report, &ids, |graph, position, id| {
            relationships
                .get(position)
                .map_or(Ok(()), |field| apply_relationships(graph, id, field))
        });
        core_timing::add_bytes("inserting", "insert", file!(), total_bytes);
        self.db_stats.record_indexing(false, started.elapsed());
        Ok(report)
    }

    #[timed(shard_manager_doc_modifying)]
    pub async fn upsert(
        &self,
        inputs: Vec<DocumentInput>,
        user: String,
    ) -> Result<InsertReport, CorelamoError> {
        self.update_all_fields_for(&inputs)?;
        // read before the write, so a bad `relationships` list rejects the request with nothing stored
        let max_relationships_per_document = self.options.read().max_relationships_per_document;
        let relationships = relationships_of_inputs(&inputs, max_relationships_per_document)?;
        let ids: Vec<String> = inputs
            .iter()
            .map(|input| input.external_id.clone())
            .collect();
        let mut report = self
            .fan_out_all_shards(
                inputs,
                |document| document.external_id.as_str(),
                |shard, batch| {
                    let user = user.clone();
                    async move { shard.upsert(batch, user).await }
                },
            )
            .await?;
        self.update_graph_after_write(&mut report, &ids, |graph, position, id| {
            relationships
                .get(position)
                .map_or(Ok(()), |field| apply_relationships(graph, id, field))
        });
        Ok(report)
    }

    #[timed(shard_manager_doc_modifying)]
    pub async fn replace(
        &self,
        inputs: Vec<DocumentInput>,
        user: String,
    ) -> Result<ReplaceReport, CorelamoError> {
        self.update_all_fields_for(&inputs)?;
        // read before the write, so a bad `relationships` list rejects the request with nothing stored
        let max_relationships_per_document = self.options.read().max_relationships_per_document;
        let relationships = relationships_of_inputs(&inputs, max_relationships_per_document)?;
        let ids: Vec<String> = inputs
            .iter()
            .map(|input| input.external_id.clone())
            .collect();
        let mut report = self
            .fan_out_all_shards(
                inputs,
                |document| document.external_id.as_str(),
                |shard, batch| {
                    let user = user.clone();
                    async move { shard.replace(batch, user).await }
                },
            )
            .await?;
        self.update_graph_after_write(&mut report, &ids, |graph, position, id| {
            relationships
                .get(position)
                .map_or(Ok(()), |field| apply_relationships(graph, id, field))
        });
        Ok(report)
    }

    #[timed(shard_manager_doc_modifying)]
    pub async fn partial_replace(
        &self,
        items: Vec<(String, OwnedValue)>,
        user: String,
    ) -> Result<ReplaceReport, CorelamoError> {
        let ids: Vec<String> = items.iter().map(|(id, _)| id.clone()).collect();
        // a patch without `relationships` leaves the document's edges as they are
        let max_relationships_per_document = self.options.read().max_relationships_per_document;
        let relationships = items
            .iter()
            .map(|(id, patch)| {
                read_relationships(id, patch, max_relationships_per_document)
                    .map_err(CorelamoError::InvalidData)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut report = self
            .fan_out_all_shards(
                items,
                |(id, _)| id.as_str(),
                |shard, batch| {
                    let user = user.clone();
                    async move { shard.partial_replace(batch, user).await }
                },
            )
            .await?;
        self.update_graph_after_write(&mut report, &ids, |graph, position, id| {
            relationships
                .get(position)
                .map_or(Ok(()), |field| apply_relationships(graph, id, field))
        });
        Ok(report)
    }

    #[timed(shard_manager_doc_modifying)]
    pub async fn delete(
        &self,
        ids: Vec<String>,
        user: String,
    ) -> Result<DeleteReport, CorelamoError> {
        if ids.is_empty() {
            return Ok(DeleteReport::empty());
        }
        let deleted_ids = ids.clone();
        let mut report = self
            .fan_out_all_shards(
                ids,
                |id| id.as_str(),
                |shard, batch| {
                    let user = user.clone();
                    async move { shard.delete(batch, user).await }
                },
            )
            .await?;
        // the deleted documents' own edges go; edges from other documents to them stay as placeholders
        self.update_graph_after_write(&mut report, &deleted_ids, |graph, _, id| {
            remove_relationships(graph, id)
        });
        Ok(report)
    }

    // --- reads ---

    #[timed(retrieve_opps)]
    pub async fn retrieve_one(&self, id: &str) -> Result<Option<StoredDocument>, CorelamoError> {
        let shard_idx = self.shard_index_for(id);
        let docs = self.shards[shard_idx]
            .get_document_direct(&[id.to_owned()])
            .await?;
        Ok(docs.into_iter().next().and_then(|(_, doc)| doc))
    }

    #[timed(retrieve_opps)]
    pub async fn retrieve(
        &self,
        ids: Vec<String>,
    ) -> Result<Vec<(String, Option<StoredDocument>)>, CorelamoError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut position: HashMap<String, usize> = HashMap::new();
        for (i, id) in ids.iter().enumerate() {
            position.entry(id.clone()).or_insert(i);
        }
        let mut by_shard: HashMap<usize, Vec<String>> = HashMap::new();
        for id in ids {
            by_shard
                .entry(self.shard_index_for(&id))
                .or_default()
                .push(id);
        }

        //paralel 3000
        let mut set = JoinSet::new();
        for (idx, batch) in by_shard {
            let handle = self.shards[idx].clone();
            set.spawn(async move { handle.get_document_direct(&batch).await });
        }

        let mut out = Vec::with_capacity(position.len());
        while let Some(res) = set.join_next().await {
            let docs = res
                .map_err(|je| CorelamoError::Internal(format!("retrieve task panicked: {je}")))??;
            out.extend(docs);
        }
        out.sort_by_key(|(id, _)| position.get(id).copied().unwrap_or(usize::MAX));
        Ok(out)
    }

    #[timed(retrieve_opps)]
    pub async fn lookup(&self, command: &LookupCommand) -> Result<LookupResponse, CorelamoError> {
        let by_shard = self.group_by_shard(&command.ids);
        let policy = self.policy.read().clone();
        let strip_id = id_path_to_strip(
            policy.id_field().map(|f| f.name.as_str()),
            command.return_fields.as_ref(),
        )
        .map(String::from);

        let mut position: HashMap<String, usize> = HashMap::new();
        for (i, id) in command.ids.iter().enumerate() {
            position.entry(id.clone()).or_insert(i);
        }

        let mut handles = Vec::new();
        for (idx, shard_ids) in by_shard {
            let ids: Vec<String> = shard_ids.iter().map(|s| (*s).clone()).collect();
            let return_fields = command.return_fields.clone();
            let policy = policy.clone();
            let shard = self.shards[idx].clone();

            handles.push(tokio::spawn(async move {
                shard
                    .lookup_direct(&ids, return_fields.as_ref(), &policy)
                    .await
            }));
        }

        let mut all_docs = Vec::new();
        let mut all_not_found = Vec::new();
        for handle in handles {
            let response = handle
                .await
                .map_err(|e| CorelamoError::Internal(format!("shard lookup task failed: {e}")))??;
            all_docs.extend(response.docs);
            all_not_found.extend(response.not_found);
        }

        //for users own happieness we return the found/not_found in the same oder as
        //he/she/they/them asked
        all_docs.sort_by_key(|(external_id, _)| {
            position.get(external_id).copied().unwrap_or(usize::MAX)
        });
        all_not_found.sort_by_key(|id| position.get(id).copied().unwrap_or(usize::MAX));

        Ok(LookupResponse::new(all_docs, all_not_found, strip_id))
    }

    // --- all fields ---

    fn update_all_fields_for(&self, inputs: &[DocumentInput]) -> Result<(), CorelamoError> {
        let mut names: BTreeSet<String> = BTreeSet::new();
        for input in inputs {
            collect_raw_field_names(&input.source, &mut names)?;
        }
        self.update_all_fields_from_fields(&names)
    }

    //peak name ik
    #[timed(shard_manager_doc_modifying)]
    fn update_all_fields_from_fields(
        &self,
        fields: &BTreeSet<String>,
    ) -> Result<(), CorelamoError> {
        if fields.is_empty() {
            return Ok(());
        }

        let wanted: Vec<(String, FieldKind)> = {
            let policy = self.policy.read();
            fields
                .iter()
                .map(|xpath| {
                    let kind = policy
                        .field_by_path(xpath)
                        .map_or(FieldKind::None, |f| f.kind);
                    (xpath.clone(), kind)
                })
                .collect()
        };
        {
            let current = self.all_fields.read();
            if wanted
                .iter()
                .all(|(xpath, kind)| current.get_fields().get(xpath) == Some(kind))
            {
                return Ok(());
            }
        }

        let mut guard = self.all_fields.write();
        let mut updated = guard.clone();
        let mut changed = false;
        for (xpath, kind) in wanted {
            if updated.get_fields().get(&xpath) != Some(&kind) {
                updated.get_fields_mut().insert(xpath, kind);
                changed = true;
            }
        }
        if changed {
            updated.save(&self.root)?;
            *guard = updated;
        }
        drop(guard);
        Ok(())
    }

    pub(super) fn update_all_fields_from_policy(&self) -> Result<(), CorelamoError> {
        let policy = self.policy.read().clone();
        let mut all_fields = self.all_fields.read().clone();
        let mut changed = false;

        for (xpath, kind) in all_fields.get_fields_mut().iter_mut() {
            if let Some(field) = policy.fields.iter().find(|f| f.name == *xpath)
                && *kind != field.kind
            {
                *kind = field.kind;
                changed = true;
            }
        }

        if changed {
            all_fields.save(&self.root)?;
            *self.all_fields.write() = all_fields;
        }

        Ok(())
    }
}

//all-fields helpers
fn collect_raw_field_names(source: &[u8], out: &mut BTreeSet<String>) -> Result<(), CorelamoError> {
    let mut buf = source.to_vec();
    let value: OwnedValue = simd_json::to_owned_value(&mut buf).map_err(CorelamoError::from)?;
    walk_raw_fields(&value, "", out);
    Ok(())
}

fn walk_raw_fields(value: &OwnedValue, prefix: &str, out: &mut BTreeSet<String>) {
    match value {
        OwnedValue::Object(obj) => {
            for (name, v) in obj.iter() {
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                out.insert(path.clone());
                walk_raw_fields(v, &path, out);
            }
        }
        OwnedValue::Array(items) => {
            for item in items.iter() {
                walk_raw_fields(item, prefix, out);
            }
        }
        _ => {}
    }
}
