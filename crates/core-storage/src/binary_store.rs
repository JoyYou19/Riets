//TODO: make the DEFAULT_DOC_CACHE_CAPACITY configurable per database, then persist the locations on

//disk periodically + on shutdown so that we dont have to build it each time + the

//external_id->internal could be saved too, this would massivly improve the speed of startup

//+ check what happens on movies * 10000 + status + search something off about searching

use std::{
    fs::{File, OpenOptions, metadata},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

use crate::{
    document_store::{DocumentStore, StoredDocument},
    id_map::IdMap,
};
use ahash::{HashMap, HashMapExt, HashSet};
use core_index::types::DocId;
use core_protocol::format::Format;
use core_timing::timed;
use moka::sync::Cache;

const MAGIC: &[u8; 8] = b"BANANA_G";
/// The header of a segment written by store compaction. Until the maps file lists it, such a
/// segment is an unfinished install: its documents are copies, and the old segments still hold them.
const COMPACTED_MAGIC: &[u8; 8] = b"BANANA_H";
/// The header of the maps file. A file without it is from before segment end offsets were
/// recorded, and is ignored: the store is scanned instead.
const MAPS_MAGIC: &[u8; 8] = b"CLMAPS03";
const OP_PUT: u8 = 1;
const OP_DELETE: u8 = 2;
/// One shared allocation per external id, held by both `locations` and `internal_to_external`.
pub type ExternalId = Arc<str>;
#[must_use]
#[allow(
    clippy::ptr_arg,
    reason = "moka's weigher is Fn(&K, &V) with K = String"
)]
pub fn doc_cache_weigher(key: &String, value: &StoredDocument) -> u32 {
    let bytes = key.len() + value.external_id.len() + value.source.len();
    u32::try_from(bytes).unwrap_or(u32::MAX)
}

pub const DEFAULT_SEGMENT_SIZE: u64 = 128 * 1024 * 1024;

//JAUNS COMPACTIONS KONCEPTS
const MAPS_EXTENTION: &str = "maps.bin";
pub const MAPS_TMP_EXTENTION: &str = "maps.bin.tmp";
/// Magic, then the checksum of everything after the header.
const MAPS_HEADER_LEN: usize = MAPS_MAGIC.len() + 4;
const MAPS_IO_BUFFER: usize = 1 << 20;
const COMPACTION_IO_BUFFER: usize = 1 << 20;
const COMPACTION_MAX_BYTES_PER_SEC: u64 = 64 * 1024 * 1024;
const MAX_CONCURRENT_COMPACTIONS: usize = 2;

static COMPACTION_SLOTS: (std::sync::Mutex<usize>, std::sync::Condvar) =
    (std::sync::Mutex::new(0), std::sync::Condvar::new());
/// The most memory reserved for a record before its bytes have been read.
const READ_RESERVE: usize = 1 << 20;
/// How far the store was safely on disk at the last sync: segment id, offset and a CRC.
const SYNCED_END_FILE: &str = "synced_end.bin";
fn encode_into(value: impl bincode::Encode, out: &mut impl Write) -> io::Result<()> {
    bincode::encode_into_std_write(value, out, bincode::config::standard())
        .map(drop)
        .map_err(|e| io::Error::other(format!("failed to encode maps: {e}")))
}

fn decode_from<T: bincode::Decode<()>>(reader: &mut impl Read) -> io::Result<T> {
    bincode::decode_from_std_read(reader, bincode::config::standard())
        .map_err(|e| damaged(&format!("maps file: {e}")))
}

/// Keeps the checksum of everything written through it.
struct ChecksumWriter<W> {
    inner: W,
    crc: crc32fast::Hasher,
}

impl<W: Write> Write for ChecksumWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.crc.update(bytes.get(..written).unwrap_or_default());
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
struct CompactionPermit;

impl CompactionPermit {
    fn acquire() -> Self {
        let (lock, available) = &COMPACTION_SLOTS;
        let mut running = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *running >= MAX_CONCURRENT_COMPACTIONS {
            running = available
                .wait(running)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *running += 1;
        Self
    }
}

impl Drop for CompactionPermit {
    fn drop(&mut self) {
        let (lock, available) = &COMPACTION_SLOTS;
        let mut running = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *running = running.saturating_sub(1);
        drop(running);
        available.notify_one();
    }
}

struct Throttle {
    started: std::time::Instant,
    bytes: u64,
    bytes_per_sec: u64,
}

impl Throttle {
    fn new(bytes_per_sec: u64) -> Self {
        Self {
            started: std::time::Instant::now(),
            bytes: 0,
            bytes_per_sec,
        }
    }

    fn consume(&mut self, bytes: u64) {
        self.bytes += bytes;
        // bytes / (bytes per second), in whole milliseconds; integers, so it cannot overflow to
        // infinity (from_secs_f64 panics on that) and `max(1)` rules out dividing by zero
        let due_ms = u128::from(self.bytes) * 1000 / u128::from(self.bytes_per_sec.max(1));
        let due = std::time::Duration::from_millis(u64::try_from(due_ms).unwrap_or(u64::MAX));
        if let Some(wait) = due.checked_sub(self.started.elapsed()) {
            std::thread::sleep(wait);
        }
    }
}
//helpers
fn with_path(err: &io::Error, path: &Path) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {}", path.display(), err))
}
type OpenSegment = (u32, BufReader<File>, u64);

fn open_segment_reader(dir: &Path, segment: u32) -> io::Result<BufReader<File>> {
    let seg_path = dir.join(BinaryDocumentStore::segment_filename(segment));
    let file = File::open(&seg_path).map_err(|e| with_path(&e, &seg_path))?;
    Ok(BufReader::with_capacity(COMPACTION_IO_BUFFER, file))
}

/// How far a reader at `from` must move to be at `to`.
fn seek_delta(from: u64, to: u64) -> io::Result<i64> {
    let to = i64::try_from(to).map_err(io::Error::other)?;
    let from = i64::try_from(from).map_err(io::Error::other)?;
    Ok(to.saturating_sub(from))
}

fn record_len(bytes: u64) -> io::Result<u32> {
    u32::try_from(bytes).map_err(|_overflow| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "document record longer than 4 GiB",
        )
    })
}
//offset now as 4 bytes so a check is needed
fn check_offset(offset: u64) -> io::Result<()> {
    u32::try_from(offset).map(drop).map_err(|_overflow| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "document segment longer than 4 GiB",
        )
    })
}
fn len_u32(len: usize) -> io::Result<u32> {
    u32::try_from(len)
        .map_err(|_overflow| io::Error::new(io::ErrorKind::InvalidInput, "value longer than 4 GiB"))
}

fn dead_fraction(live: u64, total: u64) -> f64 {
    #[allow(
        clippy::cast_precision_loss,
        reason = "segment sizes only feed a ratio compared to a threshold"
    )]
    let ratio = live as f64 / total.max(1) as f64;
    1.0 - ratio
}
pub struct StoreSnapshot {
    dir: PathBuf,
    entries: Vec<DocLocation>,
    highest_id: DocId,
}
impl StoreSnapshot {
    #[must_use]
    pub fn capture(dir: PathBuf, ids: &IdMap, highest_id: DocId) -> Self {
        let mut entries: Vec<DocLocation> = Vec::with_capacity(ids.len());
        ids.for_each(|_, location| entries.push(location));
        entries.sort_unstable_by_key(|location| location.internal_id);

        Self {
            dir,
            entries,
            highest_id,
        }
    }
}
fn read_only() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "store snapshot is read-only")
}
impl DocumentStore for StoreSnapshot {
    fn put(&mut self, _doc: StoredDocument) -> io::Result<()> {
        Err(read_only())
    }

    fn put_batch(&mut self, _docs: Vec<StoredDocument>) -> io::Result<()> {
        Err(read_only())
    }

    fn delete(&mut self, _external_id: &str) -> io::Result<()> {
        Err(read_only())
    }

    fn get(&self, _external_id: &str) -> io::Result<Option<StoredDocument>> {
        Err(read_only())
    }

    fn contains(&self, _external_id: &str) -> io::Result<bool> {
        Err(read_only())
    }

    fn max_internal_id(&self) -> DocId {
        self.highest_id
    }
    fn current_internal_id(&self, _external_id: &str) -> io::Result<Option<DocId>> {
        Err(read_only())
    }

    fn document_count(&self) -> usize {
        self.entries.len()
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }

    fn all_documents(&self) -> io::Result<Vec<StoredDocument>> {
        let mut docs = Vec::with_capacity(self.entries.len());
        self.for_each_document(&mut |doc| {
            docs.push(doc.clone());
            Ok(())
        })?;
        Ok(docs)
    }

    /// Reads exactly the recorded documents, segment by segment in file order.
    fn for_each_document(
        &self,
        f: &mut dyn FnMut(&StoredDocument) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut source: Option<OpenSegment> = None;
        for location in &self.entries {
            let reuse = matches!(&source, Some((segment, _, _)) if *segment == location.segment);
            if !reuse {
                source = Some((
                    location.segment,
                    open_segment_reader(&self.dir, location.segment)?,
                    0,
                ));
            }
            let Some((_, reader, position)) = source.as_mut() else {
                return Err(io::Error::other("segment reader missing"));
            };
            reader.seek_relative(seek_delta(*position, location.offset)?)?;
            let doc = read_document(reader)?;
            *position = location.offset + u64::from(location.len);

            if doc.internal_id != location.internal_id {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "segment {} offset {}: expected document {}, found {} ('{}')",
                        location.segment,
                        location.offset,
                        location.internal_id,
                        doc.internal_id,
                        doc.external_id
                    ),
                ));
            }
            f(&doc)?;
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct BinaryDocumentStore {
    path: PathBuf,
    docs: Cache<String, StoredDocument>,
    ids: Arc<IdMap>,
    current_segment: AtomicU32,
    next_segment_id: AtomicU32,
    unsynced_from: AtomicU32,
    highest_id: AtomicU64,
}
pub struct SegmentCompactionJob {
    pub segment_ids: Vec<u32>,
    pub next_segment_id: u32,
    pub store_dir: PathBuf,
    pub locations_snapshot: Vec<(ExternalId, DocLocation)>, // this segment's live entries at plan time
}
#[derive(Debug)]
pub struct CompletedSegmentCompaction {
    pub old_segment_ids: Vec<u32>,
    pub new_segment_id: u32,
    pub tmp_path: PathBuf,
    pub new_locations: Vec<(ExternalId, DocLocation)>,
}
//TODO: make this persistend and generate on each load
#[derive(Debug, Clone, Copy, bincode::Encode, bincode::Decode)]
pub struct DocLocation {
    pub internal_id: DocId,
    pub offset: u64,
    pub segment: u32,
    pub len: u32,
}

impl BinaryDocumentStore {
    #[timed(database_lifecycle)]
    pub fn open(path: impl AsRef<Path>, doc_cache_budget_bytes: u64) -> io::Result<Self> {
        let docs = Cache::builder()
            .weigher(doc_cache_weigher)
            .max_capacity(doc_cache_budget_bytes)
            .build();
        Self::open_with_maps(path, docs, Arc::new(IdMap::new()))
    }

    /// Creates the directory and the first segment when there is none; returns the segment ids.
    fn prepare_dir(path: &Path) -> io::Result<Vec<u32>> {
        std::fs::create_dir_all(path)?;
        let mut segment_ids = Self::list_segment_ids(path)?;
        if segment_ids.is_empty() {
            let seg_path = path.join(Self::segment_filename(0));
            let mut file = File::create(&seg_path)?;
            file.write_all(MAGIC)?;
            file.sync_all()?;
            File::open(path)?.sync_all()?;
            segment_ids.push(0);
        }
        // a crash while the newest file was being created: its header is written before any document,
        // so a file this short never held one
        if let Some(&newest) = segment_ids.last() {
            let segment_path = path.join(Self::segment_filename(newest));
            if metadata(&segment_path)?.len() < MAGIC.len() as u64 {
                let (synced_segment, synced_length) = read_synced_end(path)?;
                if synced_segment > newest || (synced_segment == newest && synced_length > 0) {
                    return Err(with_path(
                        &damaged("segment is shorter than when it was synced"),
                        &segment_path,
                    ));
                }
                let mut file = File::create(&segment_path)?;
                file.write_all(MAGIC)?;
                file.sync_all()?;
            }
        }
        Ok(segment_ids)
    }

    /// New writes go to the newest append segment, never into a compaction output (`BANANA_D)`:
    /// when the newest file is one, a fresh append segment is started after it.
    fn begin_appending(&self) -> io::Result<()> {
        let newest = Self::list_segment_ids(&self.path)?.last().copied();
        let append_to = match newest {
            Some(id) if segment_magic(&self.path.join(Self::segment_filename(id)))? == *MAGIC => id,
            _ => {
                let id = self.next_segment_id.fetch_add(1, Ordering::AcqRel);
                let seg_path = self.path.join(Self::segment_filename(id));
                let mut file = File::create(&seg_path).map_err(|e| with_path(&e, &seg_path))?;
                file.write_all(MAGIC)?;
                file.sync_all()?;
                File::open(&self.path)?.sync_all()?;
                id
            }
        };
        self.current_segment.store(append_to, Ordering::Relaxed);
        self.unsynced_from.store(append_to, Ordering::Relaxed);
        Ok(())
    }
    #[must_use]
    pub fn segment_filename(id: u32) -> String {
        format!("seg_{id:05}.bin")
    }
    #[timed(database_lifecycle)]
    pub fn list_segment_ids(root: &Path) -> io::Result<Vec<u32>> {
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(rest) = name
                .strip_prefix("seg_")
                .and_then(|r| r.strip_suffix(".bin"))
                && let Ok(id) = rest.parse::<u32>()
            {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }
    pub fn current_segment_path(&self) -> PathBuf {
        let id = self.current_segment.load(Ordering::Relaxed);
        self.path.join(Self::segment_filename(id))
    }

    pub fn open_with_maps(
        path: impl AsRef<Path>,
        docs: Cache<String, StoredDocument>,
        ids: Arc<IdMap>,
    ) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let segment_ids = Self::prepare_dir(&path)?;
        // provisional: replaced by `begin_appending` once the load knows which files are append segments
        let current_segment = segment_ids.last().copied().unwrap_or(0);
        let next_segment_id = segment_ids
            .iter()
            .max()
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        docs.invalidate_all();
        ids.clear();

        let store = Self {
            path,
            current_segment: AtomicU32::new(current_segment),
            next_segment_id: AtomicU32::new(next_segment_id),
            unsynced_from: AtomicU32::new(current_segment),
            docs,
            ids,
            highest_id: AtomicU64::new(0),
        };
        if !store.load_from_maps()? {
            store.ids.clear();
            store.load()?;
        }

        store.begin_appending()?;
        Ok(store)
    }

    fn maybe_rotate_segment(&self) -> io::Result<()> {
        let seg_path = self.current_segment_path();
        let size = metadata(&seg_path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {}", seg_path.display(), e)))?
            .len();
        if size < DEFAULT_SEGMENT_SIZE {
            return Ok(());
        }
        let next_id = self.next_segment_id.fetch_add(1, Ordering::Relaxed);
        let next_path = self.path.join(Self::segment_filename(next_id));
        let mut file = File::create(&next_path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {}", next_path.display(), e)))?;
        file.write_all(MAGIC)?;
        file.sync_all()?;
        File::open(&self.path)?.sync_all()?;
        self.current_segment.store(next_id, Ordering::Relaxed);
        Ok(())
    }

    pub fn plan_compaction(
        &self,
        dead_ratio_threshold: f64,
        target_size: u64,
    ) -> io::Result<Option<SegmentCompactionJob>> {
        let current = self.current_segment.load(Ordering::Acquire);

        let mut live_bytes_by_segment: ahash::AHashMap<u32, u64> = ahash::AHashMap::new();
        self.ids.for_each(|_, location| {
            if location.segment < current {
                *live_bytes_by_segment.entry(location.segment).or_default() +=
                    u64::from(location.len) + 1;
            }
        });

        let mut candidates: Vec<(u32, u64)> = Vec::new();
        for id in Self::list_segment_ids(&self.path)? {
            if id >= current {
                continue;
            }
            let seg_path = self.path.join(Self::segment_filename(id));
            let file_len = match metadata(&seg_path) {
                Ok(meta) => meta.len(),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    continue;
                }
                Err(err) => {
                    return Err(with_path(&err, &seg_path));
                }
            };
            let total = file_len.saturating_sub(MAGIC.len() as u64);
            if total == 0 {
                continue;
            }
            let live = live_bytes_by_segment
                .get(&id)
                .copied()
                .unwrap_or(0)
                .min(total);
            let dead_ratio = dead_fraction(live, total);
            if dead_ratio >= dead_ratio_threshold {
                candidates.push((id, live));
            }
        }

        if candidates.is_empty() {
            return Ok(None);
        }
        candidates.sort_unstable_by_key(|&(_, live)| live);

        let mut selected_ids = Vec::new();
        let mut running_size = 0u64;
        for (id, live) in candidates {
            if !selected_ids.is_empty() && running_size + live > target_size {
                break;
            }
            running_size += live;
            selected_ids.push(id);
            if running_size >= target_size {
                break;
            }
        }

        let selected: ahash::AHashSet<u32> = selected_ids.iter().copied().collect();
        let mut entries: Vec<(ExternalId, DocLocation)> = Vec::new();
        self.ids.for_each(|external_id, location| {
            if selected.contains(&location.segment) {
                entries.push((Arc::from(external_id), location));
            }
        });
        entries.sort_unstable_by_key(|(_, location)| (location.segment, location.offset));

        let new_segment_id = self.next_segment_id.fetch_add(1, Ordering::AcqRel);
        Ok(Some(SegmentCompactionJob {
            segment_ids: selected_ids,
            next_segment_id: new_segment_id,
            store_dir: self.path.clone(),
            locations_snapshot: entries,
        }))
    }

    pub fn install_segment_compaction(
        &mut self,
        completed: CompletedSegmentCompaction,
    ) -> io::Result<bool> {
        if !self.path.with_extension(MAPS_EXTENTION).exists() {
            self.sync()?;
            save_maps(
                &self.path,
                &self.ids,
                self.highest_id.load(Ordering::Relaxed),
            )?;
        }
        let final_path = self
            .path
            .join(Self::segment_filename(completed.new_segment_id));
        std::fs::rename(&completed.tmp_path, &final_path)
            .map_err(|e| with_path(&e, &final_path))?;
        File::open(&self.path)?.sync_all()?;

        let mut installed = 0usize;
        for (external_id, new_location) in completed.new_locations {
            if self
                .ids
                .relocate(&external_id, new_location, &completed.old_segment_ids)
            {
                installed += 1;
            }
        }
        self.sync()?;
        // The persisted map must stop referencing the old segments before they are deleted.
        save_maps(
            &self.path,
            &self.ids,
            self.highest_id.load(Ordering::Relaxed),
        )?;
        for old_id in &completed.old_segment_ids {
            let old_path = self.path.join(Self::segment_filename(*old_id));
            if let Err(err) = std::fs::remove_file(&old_path)
                && err.kind() != io::ErrorKind::NotFound
            {
                return Err(with_path(&err, &old_path));
            }
        }
        File::open(&self.path)?.sync_all()?;
        Ok(installed > 0)
    }

    #[timed(database_lifecycle)]
    /// Builds the maps by reading every segment, oldest first.
    fn load(&self) -> io::Result<()> {
        let mut deleted_versions: HashMap<String, DocId> = HashMap::new();
        for id in Self::list_segment_ids(&self.path)? {
            self.scan_segment(id, None, &mut deleted_versions)?;
        }
        Ok(())
    }

    /// Applies one segment's records to the maps, from `from` (a byte offset just past a
    /// record) or from the start. A record cut short by a crash at the end of the last segment
    /// is cut off, so later appends start on a clean boundary; anywhere else it is an error.
    fn scan_segment(
        &self,
        id: u32,
        from: Option<u64>,
        deleted_versions: &mut HashMap<String, DocId>,
    ) -> io::Result<()> {
        let seg_path = self.path.join(Self::segment_filename(id));
        // only append segments can end in a record cut off by a crash; compaction outputs are
        // written whole and renamed into place, so a short record there is real damage
        let is_append = segment_magic(&seg_path)? == *MAGIC;

        let mut file = File::open(&seg_path).map_err(|e| with_path(&e, &seg_path))?;
        let start = if let Some(offset) = from {
            file.seek(SeekFrom::Start(offset))?;
            offset
        } else {
            let mut magic = [0u8; 8];
            file.read_exact(&mut magic)?;
            if &magic != MAGIC && &magic != COMPACTED_MAGIC {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: bad document store magic", seg_path.display()),
                ));
            }
            MAGIC.len() as u64
        };
        let mut reader = CountingReader::new(BufReader::new(file));
        let mut record_start = start;
        let synced_end = read_synced_end(&self.path)?;
        loop {
            let op = match read_u8(&mut reader) {
                Ok(op) => op,
                Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
                    if is_append && id == synced_end.0 && record_start < synced_end.1 {
                        return Err(with_path(
                            &damaged("segment is shorter than when it was synced"),
                            &seg_path,
                        ));
                    }
                    return Ok(());
                }
                Err(err) => return Err(err),
            };
            let applied = match op {
                OP_PUT => {
                    let doc_offset = start + reader.position();
                    read_document(&mut reader).map(|doc| {
                        let len = u32::try_from(start + reader.position() - doc_offset)
                            .unwrap_or(u32::MAX);
                        self.apply_put(id, &doc, doc_offset, len, deleted_versions);
                    })
                }
                OP_DELETE => read_delete(&mut reader).map(|(external_id, deleted)| {
                    self.apply_delete(&external_id, deleted, deleted_versions);
                }),
                other => Err(damaged(&format!("unknown op {other} at {record_start}"))),
            };
            // written after the last sync: the WAL still has it, so a damaged end is cut off
            let in_wal = is_append && (id, record_start) >= synced_end;
            match applied {
                Ok(()) => record_start = start + reader.position(),
                Err(err)
                    if in_wal
                        && matches!(
                            err.kind(),
                            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData
                        ) =>
                {
                    OpenOptions::new()
                        .write(true)
                        .open(&seg_path)?
                        .set_len(record_start)?;
                    return Ok(());
                }
                Err(err) => return Err(with_path(&err, &seg_path)),
            }
        }
    }

    /// Records a put read from segment `segment`, unless a newer version or a delete wins.
    fn apply_put(
        &self,
        segment: u32,
        doc: &StoredDocument,
        doc_offset: u64,
        len: u32,
        deleted_versions: &HashMap<String, DocId>,
    ) {
        self.highest_id
            .fetch_max(doc.internal_id, Ordering::Relaxed);
        let newer_than_current = self
            .ids
            .location(&doc.external_id)
            .is_none_or(|current| current.internal_id <= doc.internal_id);
        let newer_than_delete = deleted_versions
            .get(&doc.external_id)
            .is_none_or(|&deleted| doc.internal_id > deleted);
        if !(newer_than_current && newer_than_delete) {
            return;
        }
        let external_id: ExternalId = Arc::from(doc.external_id.as_str());
        self.ids.replace(
            external_id,
            DocLocation {
                internal_id: doc.internal_id,
                offset: doc_offset,
                segment,
                len,
            },
        );
        self.docs.invalidate(&doc.external_id);
    }

    /// Records a delete read from a segment, and remembers its version.
    fn apply_delete(
        &self,
        external_id: &str,
        deleted: DocId,
        deleted_versions: &mut HashMap<String, DocId>,
    ) {
        self.highest_id.fetch_max(deleted, Ordering::Relaxed);
        let is_current = self
            .ids
            .location(external_id)
            .is_some_and(|current| current.internal_id <= deleted);
        if is_current {
            self.ids.remove(external_id);
        }
        let entry = deleted_versions
            .entry(external_id.to_owned())
            .or_insert(deleted);
        *entry = (*entry).max(deleted);
        self.docs.invalidate(external_id);
    }

    fn read_maps(&self) -> io::Result<Option<MapsFile>> {
        let file = match File::open(self.path.with_extension(MAPS_EXTENTION)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut reader = BufReader::with_capacity(MAPS_IO_BUFFER, file);
        let mut header = [0u8; MAPS_HEADER_LEN];
        reader
            .read_exact(&mut header)
            .map_err(|_short| damaged("maps file header"))?;
        let stored_crc = header
            .strip_prefix(MAPS_MAGIC.as_slice())
            .and_then(|crc| crc.first_chunk::<4>())
            .ok_or_else(|| damaged("maps file header"))?;
        let mut crc = crc32fast::Hasher::new();
        loop {
            let chunk = reader.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            crc.update(chunk);
            let read = chunk.len();
            reader.consume(read);
        }
        if u32::from_le_bytes(*stored_crc) != crc.finalize() {
            return Err(damaged("maps file checksum mismatch"));
        }

        reader.seek(SeekFrom::Start(MAPS_HEADER_LEN as u64))?;
        let segment_ends: Vec<(u32, u64)> = decode_from(&mut reader)?;
        let count: u64 = decode_from(&mut reader)?;
        let mut in_use = HashSet::default();
        let mut highest_id = 0;
        for _ in 0..count {
            let (external_id, location): (String, DocLocation) = decode_from(&mut reader)?;
            in_use.insert(location.segment);
            highest_id = highest_id.max(location.internal_id);
            self.ids.insert(&Arc::from(external_id), location);
        }
        let saved_highest_id: DocId = decode_from(&mut reader)?;
        Ok(Some(MapsFile {
            segment_ends,
            in_use,
            highest_id: highest_id.max(saved_highest_id),
        }))
    }
    fn load_from_maps(&self) -> io::Result<bool> {
        let saved = match self.read_maps() {
            Ok(Some(saved)) => saved,
            Ok(None) => return self.scan_instead("the maps file is missing"),
            Err(e) => return self.scan_instead(&e.to_string()),
        };
        let ids = Self::list_segment_ids(&self.path)?;

        let mut tails: Vec<(u32, u64)> = Vec::new();
        for &(id, end) in &saved.segment_ends {
            let seg_path = self.path.join(Self::segment_filename(id));
            match metadata(&seg_path) {
                Ok(meta) if meta.len() >= end => tails.push((id, end)),
                // deleted by compaction after the snapshot, and nothing points into it
                Err(e) if e.kind() == io::ErrorKind::NotFound && !saved.in_use.contains(&id) => {}
                _ => return self.scan_instead("a segment doesn't match the maps file"),
            }
        }
        self.highest_id
            .fetch_max(saved.highest_id, Ordering::Relaxed);
        // 4. what was written after the snapshot
        let mut deleted_versions: HashMap<String, DocId> = HashMap::new();
        for (id, end) in tails {
            self.scan_segment(id, Some(end), &mut deleted_versions)?;
        }
        for id in ids {
            if saved.segment_ends.iter().any(|&(known, _)| known == id) {
                continue;
            }
            let seg_path = self.path.join(Self::segment_filename(id));
            if segment_magic(&seg_path)? == *COMPACTED_MAGIC {
                // a compaction output whose install did not finish: the old segments still hold
                // these documents, and the maps never pointed here
                std::fs::remove_file(&seg_path).map_err(|e| with_path(&e, &seg_path))?;
                continue;
            }
            self.scan_segment(id, None, &mut deleted_versions)?;
        }
        Ok(true)
    }

    fn read_document_at(&self, segment_id: u32, offset: u64) -> io::Result<StoredDocument> {
        read_document_at_path(&self.path, segment_id, offset)
    }
    /// The maps file can't be used. A full scan can replace it only while no segment was
    /// compacted: compaction drops DELETE records, so a scan would bring deleted documents back.
    fn scan_instead(&self, reason: &str) -> io::Result<bool> {
        for id in Self::list_segment_ids(&self.path)? {
            if segment_magic(&self.path.join(Self::segment_filename(id)))? == *COMPACTED_MAGIC {
                return Err(damaged(&format!("{reason}; restore a backup")));
            }
        }
        Ok(false)
    }
    #[timed(writing_files)]
    fn append_put(&self, doc: &StoredDocument) -> io::Result<DocLocation> {
        let segment = self.current_segment.load(Ordering::Acquire);
        let seg_path = self.path.join(Self::segment_filename(segment));
        let file = OpenOptions::new()
            .append(true)
            .open(&seg_path)
            .map_err(|e| with_path(&e, &seg_path))?;
        let start = file.metadata()?.len();
        let mut writer = CountingWriter::new(BufWriter::new(file), start);

        write_u8(&mut writer, OP_PUT)?;
        let offset = writer.position();
        check_offset(offset)?;
        write_document(&mut writer, doc)?;
        let len = record_len(writer.position() - offset)?;
        writer.flush()?;
        self.maybe_rotate_segment()?;

        Ok(DocLocation {
            internal_id: doc.internal_id,
            offset,
            segment,
            len,
        })
    }
}

impl DocumentStore for BinaryDocumentStore {
    #[timed(inserting)]
    fn put(&mut self, doc: StoredDocument) -> io::Result<()> {
        let location = self.append_put(&doc)?;
        self.highest_id
            .fetch_max(doc.internal_id, Ordering::Relaxed);
        let external_id: ExternalId = Arc::from(doc.external_id);
        self.docs.invalidate(&*external_id);
        self.ids.replace(external_id, location);
        Ok(())
    }

    #[timed(inserting)]
    fn put_batch(&mut self, docs: Vec<StoredDocument>) -> io::Result<()> {
        let seg_path = self.current_segment_path();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&seg_path)
            .map_err(|e| with_path(&e, &seg_path))?;
        let start = file.metadata()?.len();
        let mut writer = CountingWriter::new(BufWriter::new(file), start);
        let current_segment = self.current_segment.load(Ordering::Relaxed);

        let mut written = Vec::with_capacity(docs.len());
        for doc in docs {
            write_u8(&mut writer, OP_PUT)?;
            let doc_offset = writer.position();
            check_offset(doc_offset)?;
            write_document(&mut writer, &doc)?;
            let len = record_len(writer.position() - doc_offset)?;
            let external_id: ExternalId = Arc::from(doc.external_id);
            written.push((
                external_id,
                DocLocation {
                    internal_id: doc.internal_id,
                    offset: doc_offset,
                    segment: current_segment,
                    len,
                },
            ));
        }
        // readers may follow a location as soon as it is in the map, so the bytes go first
        writer.flush()?;

        for (external_id, location) in written {
            self.highest_id
                .fetch_max(location.internal_id, Ordering::Relaxed);

            // the old internal id stays until `retire_internal_ids`
            self.ids.insert(&Arc::clone(&external_id), location);
            self.docs.invalidate(&*external_id);
        }

        self.maybe_rotate_segment()?;
        Ok(())
    }

    fn contains(&self, external_id: &str) -> io::Result<bool> {
        Ok(self.ids.contains(external_id))
    }

    //either read from ram else read the exact document from the file
    #[timed(retrieve_opps)]
    fn get(&self, external_id: &str) -> io::Result<Option<StoredDocument>> {
        let Some(loc) = self.ids.location(external_id) else {
            return Ok(None);
        };
        if let Some(doc) = self.docs.get(external_id)
            && doc.internal_id == loc.internal_id
        {
            return Ok(Some(doc));
        }

        let doc = self.read_document_at(loc.segment, loc.offset)?;
        self.docs.insert(external_id.to_owned(), doc.clone());
        Ok(Some(doc))
    }

    #[timed(modifying_documents)]
    fn delete(&mut self, external_id: &str) -> io::Result<()> {
        self.delete_batch(&[external_id])
    }
    #[timed(modifying_documents)]
    fn delete_batch(&mut self, external_ids: &[&str]) -> io::Result<()> {
        let seg_path = self.current_segment_path();
        let file = OpenOptions::new()
            .append(true)
            .open(&seg_path)
            .map_err(|e| with_path(&e, &seg_path))?;
        let mut writer = BufWriter::new(file);
        let mut deleted = Vec::with_capacity(external_ids.len());
        for &external_id in external_ids {
            let Some(internal_id) = self.ids.location(external_id).map(|loc| loc.internal_id)
            else {
                continue;
            };
            write_u8(&mut writer, OP_DELETE)?;
            write_delete(&mut writer, external_id, internal_id)?;
            deleted.push((external_id, internal_id));
        }
        writer.flush()?;

        for (external_id, internal_id) in deleted {
            self.highest_id.fetch_max(internal_id, Ordering::Relaxed);
            self.ids.remove(external_id);
            self.docs.invalidate(external_id);
        }
        self.maybe_rotate_segment()
    }
    fn max_internal_id(&self) -> DocId {
        self.highest_id.load(Ordering::Relaxed)
    }
    fn current_internal_id(&self, external_id: &str) -> io::Result<Option<DocId>> {
        Ok(self
            .ids
            .location(external_id)
            .map(|location| location.internal_id))
    }
    fn retire_internal_ids(&mut self, old_ids: &[DocId]) {
        self.ids.retire(old_ids);
    }
    fn document_count(&self) -> usize {
        self.ids.len()
    }

    //INFO: karoc sis ir jauns foreach ko chatins rakstija no clue, bet nu taa kaa vairs viss nestaav
    //ramaa sii funkcija sanaak daudz kompleksaaka, nav ko dariit
    #[timed(reindex)]
    fn for_each_document(
        &self,
        f: &mut dyn FnMut(&StoredDocument) -> io::Result<()>,
    ) -> io::Result<()> {
        for id in Self::list_segment_ids(&self.path)? {
            let seg_path = self.path.join(Self::segment_filename(id));
            let file = File::open(&seg_path)?;
            let mut reader = CountingReader::new(BufReader::new(file));

            let mut magic = [0u8; 8];
            reader.read_exact(&mut magic)?;
            if &magic != MAGIC && &magic != COMPACTED_MAGIC {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bad document store magic",
                ));
            }

            loop {
                match read_u8(&mut reader) {
                    Ok(OP_PUT) => {
                        let doc_offset = reader.position();
                        let doc = read_document(&mut reader)?;
                        let is_current = self
                            .ids
                            .location(&doc.external_id)
                            .is_some_and(|loc| loc.segment == id && loc.offset == doc_offset);
                        if is_current {
                            f(&doc)?;
                        }
                    }
                    Ok(OP_DELETE) => {
                        read_delete(&mut reader)?;
                    }
                    Ok(other) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("unknown document op {other}"),
                        ));
                    }
                    Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
                        break;
                    }
                    Err(err) => {
                        return Err(err);
                    }
                }
            }
        }
        Ok(())
    }

    //WARN: reindex uses this, fills up the RAM again
    #[timed(reindex)]
    fn all_documents(&self) -> io::Result<Vec<StoredDocument>> {
        let mut docs = Vec::new();

        self.for_each_document(
            &mut (|doc| {
                docs.push(doc.clone());
                Ok(())
            }),
        )?;

        Ok(docs)
    }
    fn sync(&self) -> io::Result<()> {
        let from = self.unsynced_from.load(Ordering::Acquire);
        let current = self.current_segment.load(Ordering::Acquire);
        let synced_len = metadata(self.current_segment_path())?.len();
        for id in from..=current {
            let path = self.path.join(Self::segment_filename(id));
            match File::open(&path) {
                Ok(file) => file.sync_data().map_err(|e| with_path(&e, &path))?,
                // Ids in this range can belong to compaction outputs that were
                // already synced and later removed.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(with_path(&e, &path));
                }
            }
        }
        if current != from {
            // A rotation created at least one new file: persist its directory entry.
            File::open(&self.path)?.sync_all()?;
        }
        write_synced_end(&self.path, current, synced_len)?;
        self.unsynced_from.store(current, Ordering::Release);
        Ok(())
    }
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("damaged document store: {what}"),
    )
}

fn body_crc(op: u8, body_len: u32, parts: &[&[u8]]) -> u32 {
    let mut crc = crc32fast::Hasher::new();
    crc.update(&[op]);
    crc.update(&body_len.to_le_bytes());
    for part in parts {
        crc.update(part);
    }
    crc.finalize()
}

/// What follows the op byte of a record: body length, CRC over (op, length, body), body.
fn write_checked(writer: &mut impl Write, op: u8, parts: &[&[u8]]) -> io::Result<()> {
    let body_len = len_u32(parts.iter().map(|part| part.len()).sum())?;
    write_u32(writer, body_len)?;
    write_u32(writer, body_crc(op, body_len, parts))?;
    for part in parts {
        writer.write_all(part)?;
    }
    Ok(())
}

fn read_checked(reader: &mut impl Read, op: u8) -> io::Result<Vec<u8>> {
    let body_len = read_u32(reader)?;
    let stored_crc = read_u32(reader)?;
    let expected_len = body_len as usize;
    // a damaged length must not reserve gigabytes: the buffer grows only as bytes arrive
    let mut body = Vec::with_capacity(expected_len.min(READ_RESERVE));
    reader.take(u64::from(body_len)).read_to_end(&mut body)?;
    if body.len() != expected_len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "record cut short",
        ));
    }
    if body_crc(op, body_len, &[&body]) != stored_crc {
        return Err(damaged("checksum mismatch"));
    }
    Ok(body)
}

fn take_bytes<'a>(fields: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let len = read_u32(fields)? as usize;
    let (value, rest) = fields
        .split_at_checked(len)
        .ok_or_else(|| damaged("field longer than its record"))?;
    *fields = rest;
    Ok(value)
}

fn take_string(fields: &mut &[u8]) -> io::Result<String> {
    String::from_utf8(take_bytes(fields)?.to_vec()).map_err(|_invalid| damaged("invalid utf8 id"))
}

fn write_document(writer: &mut impl Write, doc: &StoredDocument) -> io::Result<()> {
    let mut head = Vec::with_capacity(doc.external_id.len() + 17);
    write_string(&mut head, &doc.external_id)?;
    write_u64(&mut head, doc.internal_id)?;
    write_u8(&mut head, doc.format.into())?;
    write_u32(&mut head, len_u32(doc.source.len())?)?;
    write_checked(writer, OP_PUT, &[&head, &doc.source])
}

fn read_document(reader: &mut impl Read) -> io::Result<StoredDocument> {
    let body = read_checked(reader, OP_PUT)?;
    let mut fields = body.as_slice();
    Ok(StoredDocument {
        external_id: take_string(&mut fields)?,
        internal_id: read_u64(&mut fields)?,
        format: Format::try_from(read_u8(&mut fields)?).map_err(io::Error::from)?,
        source: Arc::from(take_bytes(&mut fields)?),
    })
}

fn write_delete(writer: &mut impl Write, external_id: &str, internal_id: DocId) -> io::Result<()> {
    let mut body = Vec::with_capacity(external_id.len() + 12);
    write_string(&mut body, external_id)?;
    write_u64(&mut body, internal_id)?;
    write_checked(writer, OP_DELETE, &[&body])
}

fn read_delete(reader: &mut impl Read) -> io::Result<(String, DocId)> {
    let body = read_checked(reader, OP_DELETE)?;
    let mut fields = body.as_slice();
    Ok((take_string(&mut fields)?, read_u64(&mut fields)?))
}

fn write_synced_end(dir: &Path, segment: u32, end: u64) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(16);
    write_u32(&mut bytes, segment)?;
    write_u64(&mut bytes, end)?;
    let crc = crc32fast::hash(&bytes);
    write_u32(&mut bytes, crc)?;
    let tmp = dir.join("synced_end.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, dir.join(SYNCED_END_FILE))?;
    File::open(dir)?.sync_all()
}

fn read_synced_end(dir: &Path) -> io::Result<(u32, u64)> {
    let bytes = match std::fs::read(dir.join(SYNCED_END_FILE)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(e),
    };
    let (mut body, mut stored_crc) = bytes
        .split_at_checked(12)
        .ok_or_else(|| damaged(SYNCED_END_FILE))?;
    if read_u32(&mut stored_crc)? != crc32fast::hash(body) {
        return Err(damaged(SYNCED_END_FILE));
    }
    Ok((read_u32(&mut body)?, read_u64(&mut body)?))
}

fn write_string(writer: &mut impl Write, value: &str) -> io::Result<()> {
    let bytes = value.as_bytes();
    write_u32(writer, len_u32(bytes.len())?)?;
    writer.write_all(bytes)
}

fn write_u8(writer: &mut impl Write, value: u8) -> io::Result<()> {
    writer.write_all(&[value])
}

fn read_u8(reader: &mut impl Read) -> io::Result<u8> {
    let mut bytes = [0u8; 1];
    reader.read_exact(&mut bytes)?;
    Ok(bytes[0])
}

fn write_u32(writer: &mut impl Write, value: u32) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn write_u64(writer: &mut impl Write, value: u64) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

fn read_u64(reader: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

pub fn run_segment_compaction(job: SegmentCompactionJob) -> io::Result<CompletedSegmentCompaction> {
    let _permit = CompactionPermit::acquire();
    let mut throttle = Throttle::new(COMPACTION_MAX_BYTES_PER_SEC);

    let tmp_path = job.store_dir.join(format!(
        "{}.tmp",
        BinaryDocumentStore::segment_filename(job.next_segment_id)
    ));
    let file = File::create(&tmp_path).map_err(|e| with_path(&e, &tmp_path))?;
    let mut writer = CountingWriter::new(BufWriter::with_capacity(COMPACTION_IO_BUFFER, file), 0);
    writer.write_all(COMPACTED_MAGIC)?;

    let mut new_locations = Vec::with_capacity(job.locations_snapshot.len());
    let mut record: Vec<u8> = Vec::new();
    let mut source: Option<OpenSegment> = None;

    for (external_id, location) in &job.locations_snapshot {
        let reuse = matches!(&source, Some((segment, _, _)) if *segment == location.segment);
        if !reuse {
            source = Some((
                location.segment,
                open_segment_reader(&job.store_dir, location.segment)?,
                0,
            ));
        }
        let Some((_, reader, position)) = source.as_mut() else {
            return Err(io::Error::other("segment reader missing"));
        };

        if *position != location.offset {
            reader.seek_relative(seek_delta(*position, location.offset)?)?;
            *position = location.offset;
        }
        record.resize(location.len as usize, 0);
        reader.read_exact(&mut record)?;
        *position += u64::from(location.len);

        let stored = read_document(&mut record.as_slice())?;
        if *stored.external_id != **external_id || stored.internal_id != location.internal_id {
            return Err(damaged(&format!(
                "segment {} offset {}: record does not belong to '{external_id}'",
                location.segment, location.offset
            )));
        }

        write_u8(&mut writer, OP_PUT)?;
        let offset = writer.position();
        writer.write_all(&record)?;
        throttle.consume(u64::from(location.len) + 1);

        new_locations.push((
            external_id.clone(),
            DocLocation {
                internal_id: location.internal_id,
                offset,
                segment: job.next_segment_id,
                len: location.len,
            },
        ));
    }

    writer.flush()?;
    writer
        .into_inner()
        .into_inner()
        .map_err(|e| io::Error::other(format!("flush failed: {e}")))?
        .sync_all()?;

    Ok(CompletedSegmentCompaction {
        old_segment_ids: job.segment_ids,
        new_segment_id: job.next_segment_id,
        tmp_path,
        new_locations,
    })
}
//ShardDb
#[timed(disk_io)]
pub fn read_document_at_path(
    dir: &Path,
    segment_id: u32,
    offset: u64,
) -> io::Result<StoredDocument> {
    let seg_path = dir.join(format!("seg_{segment_id:05}.bin"));
    let mut file = File::open(seg_path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::new(file);
    read_document(&mut reader)
}
/// Reads many documents of one store. Each segment file is opened once and read in offset
/// order, so a request for thousands of documents holds one file open at a time instead of
/// one per document. Results are in the order of `locations` (segment id, offset).
#[timed(disk_io)]
pub fn read_documents_at_path(
    dir: &Path,
    locations: &[(u32, u64)],
) -> io::Result<Vec<StoredDocument>> {
    let mut read_order: Vec<usize> = (0..locations.len()).collect();
    read_order.sort_unstable_by_key(|&position| locations.get(position).copied());

    let mut documents: Vec<Option<StoredDocument>> = vec![None; locations.len()];
    let mut open_segment: Option<(u32, BufReader<File>)> = None;
    for position in read_order {
        let Some(&(segment_id, offset)) = locations.get(position) else {
            continue;
        };
        if open_segment
            .as_ref()
            .is_none_or(|(open_segment_id, _)| *open_segment_id != segment_id)
        {
            let segment_file = File::open(dir.join(format!("seg_{segment_id:05}.bin")))?;
            open_segment = Some((segment_id, BufReader::new(segment_file)));
        }
        let Some((_, reader)) = open_segment.as_mut() else {
            continue;
        };
        // forward within the buffer keeps it; anything else is a real seek
        let current_position = reader.stream_position()?;
        match offset
            .checked_sub(current_position)
            .and_then(|distance| i64::try_from(distance).ok())
        {
            Some(distance) => reader.seek_relative(distance)?,
            None => {
                reader.seek(SeekFrom::Start(offset))?;
            }
        }
        if let Some(slot) = documents.get_mut(position) {
            *slot = Some(read_document(reader)?);
        }
    }
    documents
        .into_iter()
        .map(|document| {
            document.ok_or_else(|| io::Error::other("a requested document was not read"))
        })
        .collect()
}

struct MapsFile {
    /// Every segment's length when the maps were saved: anything past it was written later.
    segment_ends: Vec<(u32, u64)>,
    /// The segments that hold at least one document.
    in_use: HashSet<u32>,
    highest_id: DocId,
}
/// Saves the id → location maps with each segment's current length. Call it only while no
/// document is being written, so the lengths and the maps describe the same moment.
#[timed(database_lifecycle)]
pub fn save_maps(path: &Path, ids: &IdMap, highest_id: DocId) -> io::Result<()> {
    let mut segment_ends = Vec::new();
    for id in BinaryDocumentStore::list_segment_ids(path)? {
        let seg_path = path.join(BinaryDocumentStore::segment_filename(id));
        segment_ends.push((
            id,
            metadata(&seg_path)
                .map_err(|e| with_path(&e, &seg_path))?
                .len(),
        ));
    }
    let map_tmp = path.with_extension(MAPS_TMP_EXTENTION);
    let map_dst = path.with_extension(MAPS_EXTENTION);
    let mut file = File::create(&map_tmp).map_err(|e| with_path(&e, &map_tmp))?;
    file.write_all(MAPS_MAGIC)?;
    file.write_all(&[0; 4])?; // the checksum, filled in below
    let mut out = BufWriter::with_capacity(
        MAPS_IO_BUFFER,
        ChecksumWriter {
            inner: file,
            crc: crc32fast::Hasher::new(),
        },
    );
    encode_into(&segment_ends, &mut out)?;
    let count = ids.len() as u64;
    encode_into(count, &mut out)?;
    let mut written = 0u64;
    let mut result = Ok(());
    ids.for_each(|external_id, location| {
        if result.is_ok() {
            result = encode_into((external_id, location), &mut out);
            written += 1;
        }
    });
    result?;
    if written != count {
        return Err(io::Error::other("documents changed while saving the maps"));
    }
    encode_into(highest_id, &mut out)?;
    let ChecksumWriter {
        inner: mut file,
        crc,
    } = out.into_inner().map_err(io::IntoInnerError::into_error)?;
    file.seek(SeekFrom::Start(MAPS_MAGIC.len() as u64))?;
    file.write_all(&crc.finalize().to_le_bytes())?;
    file.sync_all()?;
    std::fs::rename(&map_tmp, &map_dst).map_err(|e| with_path(&e, &map_dst))?;
    if let Some(parent) = map_dst.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

fn segment_magic(seg_path: &Path) -> io::Result<[u8; 8]> {
    let mut magic = [0u8; 8];
    File::open(seg_path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map_err(|e| with_path(&e, seg_path))?;
    Ok(magic)
}

//helper 1
struct CountingReader<R> {
    inner: R,
    pos: u64,
}

impl<R: Read> CountingReader<R> {
    const fn new(inner: R) -> Self {
        Self { inner, pos: 0 }
    }

    const fn position(&self) -> u64 {
        self.pos
    }
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

//helper 2
struct CountingWriter<W> {
    inner: W,
    pos: u64,
}

impl<W: Write> CountingWriter<W> {
    const fn new(inner: W, start: u64) -> Self {
        Self { inner, pos: start }
    }

    const fn position(&self) -> u64 {
        self.pos
    }
    fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
