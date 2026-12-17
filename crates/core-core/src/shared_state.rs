use std::io;
use std::{path::PathBuf, sync::Arc, sync::atomic::AtomicBool};

use core_storage::binary_store::{
    DocLocation, ExternalId, doc_cache_weigher, read_document_at_path, read_documents_at_path,
};
use core_timing::timed;
use dashmap::DashMap;

use core_index::lsm::snapshot::SharedIndexSnapshot;
use core_index::types::DocId;
use core_storage::document_store::StoredDocument;
use moka::sync::Cache;
use tokio::task;
//how ofter a read starts over bacasue compaction deleted file
const MAX_READ_RETRIES:u32=3;
pub struct SharedShardState {
    pub snapshot: SharedIndexSnapshot,
    pub docs: Cache<String, StoredDocument>,
    pub locations: Arc<DashMap<ExternalId, DocLocation>>,
    pub internal_to_external: Arc<DashMap<DocId, ExternalId>>,
    pub is_running: AtomicBool,
    pub is_clearing: AtomicBool,
    pub is_backing_up: AtomicBool,
    pub is_restoring: AtomicBool,

    pub root: PathBuf,
}

impl SharedShardState {
    pub fn new(root: PathBuf, doc_cache_size: u64) -> Self {
        Self {
            snapshot: SharedIndexSnapshot::empty(),
            docs: Cache::builder()
                .weigher(doc_cache_weigher)
                .max_capacity(doc_cache_size)
                .build(),
            locations: Arc::new(DashMap::new()),
            internal_to_external: Arc::new(DashMap::new()),
            is_running: AtomicBool::new(false),
            is_clearing: AtomicBool::new(false),
            is_backing_up: AtomicBool::new(false),
            is_restoring: AtomicBool::new(false),

            root,
        }
    }

    #[timed(database_lifecycle)]
    pub fn release(&self) {
        //INFO: release EVERYTHING RAAAH: -Normunds nevis Kristians
        self.snapshot.clear();

        self.docs.invalidate_all();
        self.docs.run_pending_tasks();

        self.locations.clear();
        self.locations.shrink_to_fit();

        self.internal_to_external.clear();
        self.internal_to_external.shrink_to_fit();
    }

   
    /// Several documents at once, in the order of `external_ids`; None = no such document.
    /// Cached ones come from the cache; every miss is read in one blocking task that opens each
    /// segment file once. Use this rather than many `get_document` calls: those open one file
    /// per document at the same time and can run out of file handles.
    #[timed(retrieve_opps)]
    pub async fn get_documents(
        &self,
        external_ids: Vec<String>,
    ) -> io::Result<Vec<Option<StoredDocument>>> {
        let mut retries_left = MAX_READ_RETRIES;
        loop {
            let (mut documents, misses) = self.cached_documents(&external_ids);
            if misses.is_empty() {
                return Ok(documents);
            }

            let path = self.root.join("documents");
            let locations: Vec<(u32, u64)> = misses.iter().map(|(_, location)| *location).collect();
            let read_result =
                task::spawn_blocking(move || read_documents_at_path(&path, &locations))
                    .await
                    .map_err(|e| io::Error::other(format!("disk read task panicked: {e}")))?;
            let read_documents = match read_result {
                Ok(read_documents) => read_documents,
                // store compaction moved the documents and deleted the old file after their
                // locations were read: the new locations are already in the map
                Err(e) if e.kind() == io::ErrorKind::NotFound && retries_left > 0 => {
                    retries_left -= 1;
                    continue;
                }
                Err(e) => return Err(e),
            };

            for ((position, _), document) in misses.into_iter().zip(read_documents) {
                if let Some(external_id) = external_ids.get(position)
                    && self.is_current(external_id, document.internal_id)
                {
                    self.docs.insert(external_id.clone(), document.clone());
                }
                if let Some(slot) = documents.get_mut(position) {
                    *slot = Some(document);
                }
            }
            return Ok(documents);
        }
    }

    /// The documents found in the cache, and for the others their position in `external_ids`
    /// with the segment and offset to read. An id that doesn't exist is in neither.

     #[timed(retrieve_opps)]
    fn cached_documents(
        &self,
        external_ids: &[String],
    ) -> (Vec<Option<StoredDocument>>, Vec<(usize, (u32, u64))>) {
        let mut documents = vec![None; external_ids.len()];
        let mut misses = Vec::new();
        for (position, external_id) in external_ids.iter().enumerate() {
            let Some(location) = self
                .locations
                .get(external_id.as_str())
                .map(|entry| *entry.value())
            else {
                continue;
            };
            if let Some(cached) = self.docs.get(external_id)
                && cached.internal_id == location.internal_id
            {
                if let Some(slot) = documents.get_mut(position) {
                    *slot = Some(cached);
                }
                continue;
            }
            misses.push((position, (location.segment, location.offset)));
        }
        (documents, misses)
    }

    /// False when the document was updated or deleted after it was read.
    fn is_current(&self, external_id: &str, internal_id: DocId) -> bool {
        self.locations
            .get(external_id)
            .is_some_and(|location| location.internal_id == internal_id)
    }

    ///VECTOR THINGS
    /// Synchronous read by internal id for background work. Unlike `get_document` it does not
    /// fill the document cache, so bulk reads do not evict documents that searches use.
    /// Ok(None) means the document is gone (deleted, or moved by store compaction).
    pub fn read_document_by_doc_id(&self, doc_id: DocId) -> io::Result<Option<StoredDocument>> {
        let Some(external_id) = self
            .internal_to_external
            .get(&doc_id)
            .map(|entry| entry.value().clone())
        else {
            return Ok(None);
        };
        let Some(loc) = self.locations.get(&external_id).map(|entry| *entry.value()) else {
            return Ok(None);
        };
        // a replaced version: its id stays known for a while, but the document has a newer one
        if loc.internal_id != doc_id {
            return Ok(None);
        }
        if let Some(doc) = self.docs.get(&*external_id)
            && doc.internal_id == doc_id
        {
            return Ok(Some(doc));
        }
        match read_document_at_path(&self.root.join("documents"), loc.segment, loc.offset) {
            Ok(doc) => Ok(Some(doc)),
            // The store may have compacted that file away since the location was read.
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}
