use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs, io};

use ahash::{HashMap, HashMapExt};
use core_index::disk::reader::DiskSegment;
use core_index::vector::{VectorFile, VectorFileWriter, vector_file_path};

use core_index::analyzer::Analyzer;
use core_index::document::IndexPolicy;
use core_index::lsm::LsmIndex;
use core_index::lsm::index_worker::ReindexProgress;
use core_index::types::{DocId, ShardId, XPathId};
use core_protocol::errors::CorelamoError;
use core_storage::binary_store::StoreSnapshot;
use core_storage::search_database::SearchDatabase;
use core_timing::timed;

use crate::DatabaseOptions;
use crate::metrics::DbStats;

pub struct ReindexParams {
    pub shard_id: ShardId,
    pub shard_root: PathBuf,
    pub policy: IndexPolicy,
    pub options: DatabaseOptions,
    pub wal_watermark: u64,
    pub doc_count: usize,
    pub generation: u64,
}

pub struct CompletedShardReindex {
    pub shard_id: ShardId,
    pub staging_root: PathBuf,
    pub built_through: u64,
    pub generation: u64,
}
pub struct ReindexTask {
    pub params: ReindexParams,
    pub store: StoreSnapshot,
    pub progress: Arc<ReindexProgress>,
    pub stats: Arc<DbStats>,
}
pub(crate) const REINDEX_COMPLETE: &str = "REINDEX_COMPLETE";
fn mark_complete(dir: &Path) -> io::Result<()> {
    fs::File::create(dir.join(REINDEX_COMPLETE))?.sync_all()?;
    fs::File::open(dir)?.sync_all()
}
/// Builds a fresh index into index.new. Reads the shard's document store but
/// touches nothing the shard thread owns.
#[allow(
    clippy::print_stderr,
    reason = "a failed vector carry is only logged: the vectors are embedded again"
)]
#[timed(reindex)]
pub(crate) fn build_staging_index(
    params: &ReindexParams,
    store: StoreSnapshot,
    progress: &ReindexProgress,
    _stats: &DbStats,
) -> Result<CompletedShardReindex, CorelamoError> {
    let staging_root = params.shard_root.join("index.new");
    if staging_root.exists() {
        fs::remove_dir_all(&staging_root)?;
    }
    fs::create_dir_all(&staging_root)?;

    let index = LsmIndex::persistent(&staging_root, params.options.runtime.flush_threshold)?;
    let mut staging = SearchDatabase::with_shard_policy(
        store,
        index,
        Analyzer::new(),
        params.policy.clone(),
        params.shard_id,
    )
    .map_err(|e| CorelamoError::Internal(e.to_string()))?;

    staging
        .reindex_existing_documents(params.options.runtime.indexing_batch_size, progress)
        .map_err(|e| CorelamoError::Internal(e.to_string()))?;

    staging
        .shutdown()
        .map_err(|e| CorelamoError::Internal(e.to_string()))?;
    // vectors are derived data: copying them only saves re-embedding, so a failure is not fatal
    let vector_xpaths = params.policy.vector_xpaths();
    if let Err(e) = carry_vectors(
        &params.shard_root.join("index"),
        &staging_root,
        &vector_xpaths,
    ) {
        eprintln!(
            "[reindex] shard {}: vectors not carried, they will be embedded again: {e}",
            params.shard_id
        );
    }
    mark_complete(&staging_root)?;
    Ok(CompletedShardReindex {
        shard_id: params.shard_id,
        staging_root,
        built_through: params.wal_watermark,
        generation: params.generation,
    })
}
/// Copies the vectors of documents that survive the rebuild from the live index into vector
/// files for the staging segments. Doc ids and xpath ids are the same in both indexes, and the
/// text of a document does not change in a reindex, so the rows stay valid. Only opens live
/// files: the live index may still finish one compaction or embedding round meanwhile.
fn carry_vectors(live_root: &Path, staging_root: &Path, xpaths: &[XPathId]) -> io::Result<usize> {
    if xpaths.is_empty() {
        return Ok(0);
    }
    let live_segments = segment_files(live_root)?;
    let staging_segments = segment_files(staging_root)?;
    let mut carried = 0;
    for &xpath in xpaths {
        let opened: Vec<VectorFile> = live_segments
            .iter()
            .filter_map(|segment| VectorFile::open(vector_file_path(segment, xpath)).ok())
            .collect();
        let Some(model) = dominant_model(&opened) else {
            continue;
        };
        // rows of another model are stale; the background worker re-embeds those documents
        let sources: Vec<VectorFile> = opened
            .into_iter()
            .filter(|file| file.model_id() == model && !file.is_empty())
            .collect();
        let Some(dims) = sources.first().map(VectorFile::dims) else {
            continue;
        };
        let mut rows: HashMap<DocId, (usize, usize)> = HashMap::new();
        for (source, file) in sources.iter().enumerate() {
            for (index, &doc_id) in file.doc_ids().iter().enumerate() {
                rows.insert(doc_id, (source, index));
            }
        }
        for segment in &staging_segments {
            carried += write_carried(segment, xpath, &model, dims, &sources, &rows)?;
        }
    }
    Ok(carried)
}

/// The model id most rows were made with, if any rows exist.
fn dominant_model(files: &[VectorFile]) -> Option<String> {
    let mut rows_per_model: HashMap<&str, usize> = HashMap::new();
    for file in files {
        *rows_per_model.entry(file.model_id()).or_default() += file.len();
    }
    rows_per_model
        .into_iter()
        .filter(|(_, rows)| *rows > 0)
        .max_by_key(|(_, rows)| *rows)
        .map(|(model, _)| model.to_owned())
}

fn write_carried(
    segment: &Path,
    xpath: XPathId,
    model: &str,
    dims: usize,
    sources: &[VectorFile],
    rows: &HashMap<DocId, (usize, usize)>,
) -> io::Result<usize> {
    let disk = DiskSegment::open(segment)?;
    let mut docs: Vec<DocId> = disk
        .doc_lengths()
        .iter()
        .filter(|((_, field), _)| *field == xpath)
        .map(|((doc_id, _), _)| doc_id)
        .filter(|doc_id| rows.contains_key(doc_id))
        .collect();
    docs.sort_unstable();
    docs.dedup();
    if docs.is_empty() {
        return Ok(0);
    }
    let mut writer = VectorFileWriter::create(vector_file_path(segment, xpath), model, dims)?;
    for doc_id in &docs {
        let Some(&(source, index)) = rows.get(doc_id) else {
            continue;
        };
        let Some(file) = sources.get(source) else {
            continue;
        };
        writer.push(*doc_id, file.original(index))?;
    }
    writer.finish()?;
    Ok(docs.len())
}

/// `segment-N.idx` files of an index directory, by name.
fn segment_files(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let is_segment = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.starts_with("segment-")
                    && Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("idx"))
            });
        if is_segment {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}
