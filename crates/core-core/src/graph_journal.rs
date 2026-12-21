//! Keeps the graph's explicit edges on disk: a WAL of `GraphRecord`s plus a snapshot, in
//! `<database root>/graph/`. Embedded edges are not written here; they are rebuilt from the
//! documents at start.
//!
//! Locking: write records while holding the graph's write lock, so the WAL order is the order
//! the changes were applied in. `take_snapshot` takes the graph's read lock itself.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use core_graph::{
    GraphRecord, GraphStore, encode_snapshot, read_snapshot_file, write_snapshot_file,
};
use core_storage::wal::{SyncMode, Wal};
use parking_lot::{Mutex, RwLock};

/// Take a snapshot once this many records were written since the last one, so a start
/// replays at most about this many records.
pub const SNAPSHOT_EVERY_RECORDS: u64 = 100_000;

/// The graph folder's name inside the database folder.
pub const GRAPH_FOLDER_NAME: &str = "graph";
const WAL_FOLDER_NAME: &str = "wal";
const SNAPSHOT_FILE_NAME: &str = "snapshot.bin";
/// The backup's explicit edges, copied in and checked, waiting for the shards to be ready.
const RESTORE_PREPARED_FILE_NAME: &str = "restore.prepared.bin";
/// The explicit edges of a restore that was decided; made the snapshot by `finish_restore`.
const RESTORE_COMMITTED_FILE_NAME: &str = "restore.committed.bin";
/// The file holding the explicit edges inside `<backup folder>/graph/`.
pub const BACKUP_FILE_NAME: &str = "explicit_edges.bin";
pub struct GraphJournal {
    folder: PathBuf,
    wal: Wal,
    /// Records written since the last snapshot, to decide when the next one is due.
    records_since_snapshot: AtomicU64,
    /// Held for a whole snapshot and for `clear`, so a slow snapshot can never write its file
    /// after a newer snapshot or after a clear.
    snapshot_lock: Mutex<()>,
}

impl GraphJournal {
    /// Opens `<database_root>/graph/`, creating it when needed. A record torn by a crash at
    /// the end of the WAL is cut off here.
    pub fn open(database_root: &Path, sync_mode: SyncMode) -> io::Result<Self> {
        let folder = database_root.join(GRAPH_FOLDER_NAME);
        fs::create_dir_all(&folder)?;
        let wal = Wal::open(folder.join(WAL_FOLDER_NAME), sync_mode)?;
        let journal = Self {
            folder,
            wal,
            records_since_snapshot: AtomicU64::new(0),
            snapshot_lock: Mutex::new(()),
        };
        if journal.restore_committed_path().exists() {
            journal.finish_restore()?;
        }
        remove_file_if_exists(&journal.restore_prepared_path())?;
        Ok(journal)
    }

    /// The explicit edges as they were last written: the snapshot, then every WAL record
    /// after it. Add the embedded edges from the documents afterwards.
    ///
    /// A damaged snapshot or WAL record is an `InvalidData` error: starting without it would
    /// silently lose edges. A record that decodes but can't be applied (e.g. a new relation
    /// type when all 65,536 are taken) is skipped: it failed the same way when it was written,
    /// so skipping it gives back the graph as it was.
    pub fn load(&self) -> io::Result<GraphStore> {
        let (mut graph, covered_wal_segment) = match read_snapshot_file(&self.snapshot_path())? {
            Some(snapshot) => (snapshot.graph, snapshot.covered_wal_segment),
            None => (GraphStore::new(), 0),
        };
        let current_segment = self.wal.current_segment();
        if covered_wal_segment >= current_segment {
            // new records would land in a segment the snapshot claims to cover, and be skipped
            return Err(invalid_data(format!(
                "graph snapshot covers WAL segment {covered_wal_segment}, but the WAL is at segment \
                 {current_segment}; was the graph WAL folder removed?"
            )));
        }
        let mut replayed_records: u64 = 0;
        for item in self.wal.records()? {
            let (segment, record_number, payload) = item?;
            if segment <= covered_wal_segment {
                continue; // already in the snapshot; left over from a crash before cleanup
            }
            let record = GraphRecord::decode(&payload).map_err(|error| {
                invalid_data(format!(
                    "graph WAL segment {segment}, record {record_number}: {error}"
                ))
            })?;
            // an apply error here is the same one the live graph got: skip it the same way
            let _apply_result = record.apply(&mut graph);
            replayed_records = replayed_records.saturating_add(record.change_count());
        }
        self.records_since_snapshot
            .store(replayed_records, Ordering::Relaxed);
        Ok(graph)
    }

    /// Writes one record. Call it before applying the change to the graph, while holding the
    /// graph's write lock; if it fails, don't apply the change. If the apply fails after a
    /// successful append, the record stays in the WAL and is skipped the same way on load.
    pub fn append(&self, record: &GraphRecord) -> io::Result<()> {
        self.wal.append(&record.encode())?;
        self.records_since_snapshot
            .fetch_add(record.change_count(), Ordering::Relaxed);
        Ok(())
    }

    /// True when enough records were written since the last snapshot.
    pub fn wants_snapshot(&self) -> bool {
        self.records_since_snapshot.load(Ordering::Relaxed) >= SNAPSHOT_EVERY_RECORDS
    }

    /// Writes a snapshot of the explicit edges and deletes the WAL segments it covers.
    /// Returns `false` when there was nothing new to write, or another snapshot is running.
    ///
    /// The graph's read lock is held only to close the WAL segment and encode the edges in
    /// memory; the file is written after it is released. Blocking: run it off async threads.
    pub fn take_snapshot(&self, graph: &RwLock<GraphStore>) -> io::Result<bool> {
        let Some(_snapshot_guard) = self.snapshot_lock.try_lock() else {
            return Ok(false);
        };
        let (covered_wal_segment, snapshot_bytes) = {
            let graph = graph.read();
            // writers hold the write lock while appending, so none can land between these two
            if self.records_since_snapshot.load(Ordering::Relaxed) == 0 {
                return Ok(false);
            }
            let closed_segment = self.wal.rotate()?;
            self.records_since_snapshot.store(0, Ordering::Relaxed);
            (closed_segment, encode_snapshot(&graph, closed_segment))
        };
        write_snapshot_file(&self.snapshot_path(), &snapshot_bytes)?;
        self.wal.remove_through(covered_wal_segment)?;
        Ok(true)
    }

    /// Removes every explicit edge for good. Call it while holding the graph's write lock,
    /// then replace the graph with an empty one.
    ///
    /// `Clear` is written first, so a crash halfway still starts with an empty graph: the
    /// snapshot may survive the crash, but the `Clear` after it in the WAL empties it again.
    pub fn clear(&self) -> io::Result<()> {
        let _snapshot_guard = self.snapshot_lock.lock();
        self.wal.append(&GraphRecord::Clear.encode())?;
        match fs::remove_file(self.snapshot_path()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.wal.reset()?;
        self.records_since_snapshot.store(0, Ordering::Relaxed);
        Ok(())
    }

    /// `<database root>/graph/`, for backups.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn snapshot_path(&self) -> PathBuf {
        self.folder.join(SNAPSHOT_FILE_NAME)
    }
    /// Writes every explicit edge to `<backup_folder>/graph/explicit_edges.bin`. The WAL is
    /// not touched. Blocking: run it off async threads.
    pub fn write_graph_backup(
        &self,
        graph: &RwLock<GraphStore>,
        backup_folder: &Path,
    ) -> io::Result<u64> {
        let (snapshot_bytes, explicit_edge_count) = {
            let graph = graph.read();
            (encode_snapshot(&graph, 0), graph.explicit_edges().count())
        };
        let graph_backup_folder = backup_folder.join(GRAPH_FOLDER_NAME);
        fs::create_dir_all(&graph_backup_folder)?;
        write_snapshot_file(&graph_backup_folder.join(BACKUP_FILE_NAME), &snapshot_bytes)?;
        sync_folder(backup_folder)?;
        Ok(u64::try_from(explicit_edge_count).unwrap_or(u64::MAX))
    }

    /// Restore step 1: checks the backup's edges and copies them next to the live files.
    /// No file in the backup (made before graph backups): restored with no explicit edges.
    pub fn prepare_restore(&self, backup_folder: &Path) -> io::Result<u64> {
        let backup_file_path = backup_folder.join(GRAPH_FOLDER_NAME).join(BACKUP_FILE_NAME);
        let backed_up_graph = match read_snapshot_file(&backup_file_path)? {
            Some(snapshot) => snapshot.graph,
            None => GraphStore::new(),
        };
        let explicit_edge_count =
            u64::try_from(backed_up_graph.explicit_edges().count()).unwrap_or(u64::MAX);
        write_snapshot_file(
            &self.restore_prepared_path(),
            &encode_snapshot(&backed_up_graph, 0),
        )?;
        Ok(explicit_edge_count)
    }

    /// Restore step 2: call once every shard has prepared, before any shard commits.
    pub fn mark_restore_committed(&self) -> io::Result<()> {
        fs::rename(self.restore_prepared_path(), self.restore_committed_path())?;
        sync_folder(&self.folder)
    }
    pub fn restore_is_comitted(database_root: &Path) -> bool {
        database_root
            .join(GRAPH_FOLDER_NAME)
            .join(RESTORE_COMMITTED_FILE_NAME)
            .exists()
    }

    /// Drops a restore before any shard committed. Removes the committed file too, in case
    /// the rename succeeded but the folder sync failed. Never call it after a shard commit.
    pub fn abort_restore(&self) -> io::Result<()> {
        remove_file_if_exists(&self.restore_prepared_path())?;
        remove_file_if_exists(&self.restore_committed_path())?;
        sync_folder(&self.folder)
    }

    /// Restore step 3: the committed edges become the snapshot, older WAL is dropped.
    /// Safe to run again after a crash: the committed file is removed last.
    pub fn finish_restore(&self) -> io::Result<()> {
        let _snapshot_guard = self.snapshot_lock.lock();
        let committed_path = self.restore_committed_path();
        let restored_graph = read_snapshot_file(&committed_path)?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{} is missing", committed_path.display()),
                )
            })?
            .graph;
        let closed_segment = self.wal.rotate()?;
        write_snapshot_file(
            &self.snapshot_path(),
            &encode_snapshot(&restored_graph, closed_segment),
        )?;
        self.wal.remove_through(closed_segment)?;
        self.records_since_snapshot.store(0, Ordering::Relaxed);
        fs::remove_file(&committed_path)?;
        sync_folder(&self.folder)
    }

    fn restore_prepared_path(&self) -> PathBuf {
        self.folder.join(RESTORE_PREPARED_FILE_NAME)
    }

    fn restore_committed_path(&self) -> PathBuf {
        self.folder.join(RESTORE_COMMITTED_FILE_NAME)
    }
}

fn invalid_data(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn sync_folder(folder: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(folder)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = folder;
        Ok(())
    }
}

//stupid tests
#[cfg(test)]
mod tests {
    use super::*;

    fn test_folder(test_name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("graph-journal-{}-{test_name}", std::process::id()));
        drop(fs::remove_dir_all(&folder));
        assert!(fs::create_dir_all(&folder).is_ok());
        folder
    }

    fn link(from: &str, to: &str) -> GraphRecord {
        GraphRecord::Link {
            from: from.to_owned(),
            to: to.to_owned(),
            relation: "KNOWS".to_owned(),
            edge_key: None,
            props: None,
        }
    }

    fn unlink(from: &str, to: &str) -> GraphRecord {
        GraphRecord::Unlink {
            from: from.to_owned(),
            to: to.to_owned(),
            relation: "KNOWS".to_owned(),
            edge_key: None,
        }
    }

    /// Writes a record and applies it, the way `ShardManager` will.
    fn write(journal: &GraphJournal, graph: &RwLock<GraphStore>, record: &GraphRecord) {
        let mut graph = graph.write();
        assert!(journal.append(record).is_ok());
        assert!(record.apply(&mut graph).is_ok());
    }

    fn targets_of(graph: &GraphStore, from: &str) -> Vec<String> {
        let mut targets: Vec<String> = graph
            .outgoing(from, None)
            .iter()
            .map(|edge| edge.other_id.to_owned())
            .collect();
        targets.sort();
        targets
    }

    fn reopen(root: &Path) -> GraphStore {
        let journal = GraphJournal::open(root, SyncMode::Manual);
        assert!(journal.is_ok());
        journal
            .and_then(|journal| journal.load())
            .unwrap_or_default()
    }

    #[test]
    fn empty_folder_loads_an_empty_graph() {
        let root = test_folder("empty");
        assert_eq!(reopen(&root).edge_count(), 0);
        assert!(root.join(GRAPH_FOLDER_NAME).join(WAL_FOLDER_NAME).is_dir());
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn wal_only_replays_after_reopen() {
        let root = test_folder("wal-only");
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            write(&journal, &graph, &link("p1", "p3"));
            write(&journal, &graph, &unlink("p1", "p2"));
        }
        assert_eq!(targets_of(&reopen(&root), "p1"), vec!["p3"]);
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn snapshot_then_more_records_survive_reopen_and_old_segments_are_removed() {
        let root = test_folder("snapshot");
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            write(&journal, &graph, &link("p1", "p3"));
            assert!(matches!(journal.take_snapshot(&graph), Ok(true)));
            write(&journal, &graph, &unlink("p1", "p3"));
            write(&journal, &graph, &link("p1", "p4"));
            let segments = fs::read_dir(root.join(GRAPH_FOLDER_NAME).join(WAL_FOLDER_NAME))
                .map(Iterator::count);
            assert_eq!(
                segments.ok(),
                Some(1),
                "the segment covered by the snapshot is deleted"
            );
        }
        assert_eq!(targets_of(&reopen(&root), "p1"), vec!["p2", "p4"]);
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn snapshot_with_nothing_new_is_skipped() {
        let root = test_folder("nothing-new");
        let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
            return;
        };
        let graph = RwLock::new(GraphStore::new());
        assert!(matches!(journal.take_snapshot(&graph), Ok(false)));
        write(&journal, &graph, &link("p1", "p2"));
        assert!(matches!(journal.take_snapshot(&graph), Ok(true)));
        assert!(matches!(journal.take_snapshot(&graph), Ok(false)));
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn records_left_in_covered_segments_are_not_applied_twice() {
        // a crash after the snapshot file was written but before old segments were deleted
        let root = test_folder("leftover-segments");
        let graph_folder = root.join(GRAPH_FOLDER_NAME);
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            write(&journal, &graph, &unlink("p1", "p2"));
            write(&journal, &graph, &link("p1", "p3"));
            // the snapshot by hand, skipping remove_through
            let closed_segment = journal.wal.rotate().unwrap_or_default();
            let bytes = encode_snapshot(&graph.read(), closed_segment);
            assert!(write_snapshot_file(&graph_folder.join(SNAPSHOT_FILE_NAME), &bytes).is_ok());
        }
        // replaying segment 1 again on top of the snapshot would still give p3 only, but the
        // load must skip it: the count of replayed records shows it did
        let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
            return;
        };
        let loaded = journal.load().unwrap_or_default();
        assert_eq!(targets_of(&loaded, "p1"), vec!["p3"]);
        assert!(!journal.wants_snapshot());
        assert_eq!(journal.records_since_snapshot.load(Ordering::Relaxed), 0);
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn clear_survives_reopen_and_the_journal_keeps_working() {
        let root = test_folder("clear");
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            assert!(matches!(journal.take_snapshot(&graph), Ok(true)));
            write(&journal, &graph, &link("p1", "p3"));
            {
                let mut graph = graph.write();
                assert!(journal.clear().is_ok());
                *graph = GraphStore::new();
            }
            write(&journal, &graph, &link("p5", "p6"));
        }
        let loaded = reopen(&root);
        assert_eq!(loaded.edge_count(), 1);
        assert_eq!(targets_of(&loaded, "p5"), vec!["p6"]);
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn crash_after_clear_record_but_before_reset_still_loads_empty() {
        let root = test_folder("clear-crash");
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            assert!(matches!(journal.take_snapshot(&graph), Ok(true)));
            write(&journal, &graph, &link("p1", "p3"));
            // only the first step of clear: the snapshot and the WAL are still there
            assert!(journal.append(&GraphRecord::Clear).is_ok());
        }
        assert_eq!(reopen(&root).edge_count(), 0);
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn damaged_snapshot_stops_the_load() {
        let root = test_folder("damaged");
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            assert!(matches!(journal.take_snapshot(&graph), Ok(true)));
        }
        let snapshot_path = root.join(GRAPH_FOLDER_NAME).join(SNAPSHOT_FILE_NAME);
        let mut bytes = fs::read(&snapshot_path).unwrap_or_default();
        if let Some(last_byte) = bytes.last_mut() {
            *last_byte ^= 1;
        }
        assert!(fs::write(&snapshot_path, bytes).is_ok());
        let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
            return;
        };
        assert!(
            journal
                .load()
                .is_err_and(|error| error.kind() == io::ErrorKind::InvalidData)
        );
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn removed_wal_folder_with_a_snapshot_is_reported() {
        let root = test_folder("wal-removed");
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            assert!(matches!(journal.take_snapshot(&graph), Ok(true)));
            write(&journal, &graph, &link("p1", "p3"));
            assert!(matches!(journal.take_snapshot(&graph), Ok(true)));
        }
        assert!(fs::remove_dir_all(root.join(GRAPH_FOLDER_NAME).join(WAL_FOLDER_NAME)).is_ok());
        let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
            return;
        };
        assert!(
            journal
                .load()
                .is_err_and(|error| error.kind() == io::ErrorKind::InvalidData)
        );
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn a_record_that_failed_to_apply_is_skipped_on_load() {
        let root = test_folder("apply-error");
        {
            let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
                return;
            };
            let graph = RwLock::new(GraphStore::new());
            write(&journal, &graph, &link("p1", "p2"));
            // a self-link can't be applied; written anyway to stand for any apply error
            let self_link = link("p3", "p3");
            assert!(journal.append(&self_link).is_ok());
            assert!(self_link.apply(&mut graph.write()).is_err());
            write(&journal, &graph, &link("p1", "p4"));
        }
        assert_eq!(targets_of(&reopen(&root), "p1"), vec!["p2", "p4"]);
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn wants_snapshot_after_the_threshold() {
        let root = test_folder("threshold");
        let Ok(journal) = GraphJournal::open(&root, SyncMode::Manual) else {
            return;
        };
        assert!(!journal.wants_snapshot());
        journal
            .records_since_snapshot
            .store(SNAPSHOT_EVERY_RECORDS, Ordering::Relaxed);
        assert!(journal.wants_snapshot());
        drop(fs::remove_dir_all(&root));
    }
}
