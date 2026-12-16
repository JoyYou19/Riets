use arc_swap::ArcSwap;
use core_timing::timed;
use rayon::prelude::*;
use std::{
    collections::VecDeque,
    io,
    panic::{self, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    analyzer::{Analyzer, text_analyzer::AnalyzerSet},
    background::background_pool,
    disk::reader::DiskSegment,
    document::{AnalyzedDocument, IndexedDocument},
    lsm::{
        LsmIndex,
        compaction::{CompactionConfig, CompactionJob, CompletedCompaction},
        manager::FlushJob,
        snapshot::SharedIndexSnapshot,
    },
    mem::MemIndex,
    segment::ImmutableSegment,
    types::{DocId, XPathId},
};
type Acknowledgement = Sender<io::Result<()>>;
type CompactionPlanReply = Sender<io::Result<Option<CompactionJob>>>;
type SegmentCountReply = Sender<io::Result<usize>>;
type DiskSegmentReply = Sender<io::Result<Vec<PathBuf>>>;
type InstallVectorsReply = Sender<io::Result<bool>>;
// Operate through commands
pub enum IndexCommand {
    AddIndexedDocuments {
        documents: Receiver<Vec<AnalyzedDocument>>,
        ack: Option<Acknowledgement>,
    },
    DeleteDocuments {
        doc_ids: Vec<DocId>,
        ack: Option<Acknowledgement>,
    },
    //deletes old adds new , search handles it seperate better
    ReplaceDocuments {
        old_doc_ids: Vec<DocId>,
        documents: Receiver<Vec<AnalyzedDocument>>,
        ack: Option<Acknowledgement>,
    },
    AddSegment {
        segments: Vec<ImmutableSegment>,
        doc_count: u64,
        ack: Option<Acknowledgement>,
    },
    Flush {
        ack: Option<Acknowledgement>,
    },
    PlanCompaction {
        config: CompactionConfig,
        reply: CompactionPlanReply,
    },
    InstallCompaction {
        completed: CompletedCompaction,
        ack: Option<Acknowledgement>,
    },
    SegmentCount {
        ack: SegmentCountReply,
    },
    SegmentWritten {
        seq: u64,
        replay: io::Result<DiskSegment>,
    },
    GetStats {
        reply: Sender<io::Result<IndexingStats>>,
    },
    //vector things
    DiskSegments {
        reply: DiskSegmentReply,
    },
    InstallVectors {
        segment: PathBuf,
        xpath: XPathId,
        reply: InstallVectorsReply,
    },
    /// Attaches a segment's rewritten tail vector file; its main file and graph are kept.
    InstallTail {
        segment: PathBuf,
        xpath: XPathId,
        reply: InstallVectorsReply,
    },
    /// Attaches a built HNSW graph to the segment's current vector file.
    InstallGraph {
        segment: PathBuf,
        xpath: XPathId,
        reply: InstallVectorsReply,
    },
    /// Installs a folded main vector file and its graph, and drops the folded tail.
    InstallFold {
        segment: PathBuf,
        xpath: XPathId,
        reply: InstallVectorsReply,
    },
    /// Whether a load is still settling into its final segment (`LsmIndex::settling`).
    Settling {
        config: CompactionConfig,
        reply: Sender<bool>,
    },

    Shutdown,
}
/// Waits for a reply. A closed channel means the worker is gone and carries no further detail.
fn receive<T>(rx: &Receiver<T>, message: &'static str) -> io::Result<T> {
    rx.recv()
        .map_err(|_closed| io::Error::new(io::ErrorKind::BrokenPipe, message))
}

fn len_u64(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}
#[must_use = "dropping a PendingAck discards the batch's indexing result"]
pub struct PendingAck(Mutex<Receiver<io::Result<()>>>);

impl PendingAck {
    pub fn wait(self) -> io::Result<()> {
        let rx = self
            .0
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        wait_for_acknowledgement(&rx)
    }

    /// Non-blocking. `None` while the worker is still indexing the batch;
    /// `Some(result)` once it has finished (or the worker is gone).
    pub fn try_take(&mut self) -> Option<io::Result<()>> {
        // `get_mut` needs `&mut self`, so no lock is ever taken.
        let rx = self
            .0
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match rx.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "index worker dropped acknowledgement",
            ))),
        }
    }
}
pub struct IndexWorker {
    sender: Sender<IndexCommand>,
    handle: Option<JoinHandle<io::Result<LsmIndex>>>,
    stats: Arc<ArcSwap<IndexingStats>>,
}

impl IndexWorker {
    pub fn start(
        index: LsmIndex,
        _analyzer: Analyzer,
        shared: SharedIndexSnapshot,
    ) -> io::Result<Self> {
        shared.publish(index.snapshot());

        let (sender, receiver) = mpsc::channel();
        let initial = IndexingStats {
            segment_count: index.segment_count(),
            memtable_term_count: index.memtable_term_count(),
            ..IndexingStats::default()
        };
        let stats = Arc::new(ArcSwap::from_pointee(initial));
        let worker_stats = Arc::clone(&stats);
        let worker_sender = sender.clone();
        let handle = thread::Builder::new()
            .name("index-worker".to_owned())
            .spawn(move || {
                run_index_worker(index, &shared, &receiver, &worker_stats, worker_sender)
            })?;

        Ok(Self {
            sender,
            handle: Some(handle),
            stats,
        })
    }

    #[must_use]
    pub fn sender(&self) -> Sender<IndexCommand> {
        self.sender.clone()
    }

    pub fn send(&self, command: IndexCommand) -> io::Result<()> {
        self.sender
            .send(command)
            .map_err(|_closed| io::Error::new(io::ErrorKind::BrokenPipe, "index worker stopped"))
    }
    /// Stats as of the last command the worker finished. May lag queued batches;
    /// use `get_stats` when an exact value is required.
    #[must_use]
    pub fn cached_stats(&self) -> IndexingStats {
        (**self.stats.load()).clone()
    }

    pub fn shutdown(mut self) -> io::Result<LsmIndex> {
        self.send(IndexCommand::Shutdown)?;

        let handle = self
            .handle
            .take()
            .ok_or_else(|| io::Error::other("index worker already joined"))?;
        handle
            .join()
            .map_err(|_panic| io::Error::other("index worker panicked"))?
    }

    // Fire and forget functions
    pub fn add_indexed_documents(&self, documents: Vec<AnalyzedDocument>) -> io::Result<()> {
        self.send(IndexCommand::AddIndexedDocuments {
            documents: ready(documents),
            ack: None,
        })
    }

    pub fn add_indexed_documents_deferred(
        &self,
        documents: Receiver<Vec<AnalyzedDocument>>,
    ) -> io::Result<PendingAck> {
        let (ack, rx) = mpsc::channel();
        self.send(IndexCommand::AddIndexedDocuments {
            documents,
            ack: Some(ack),
        })?;
        Ok(PendingAck(Mutex::new(rx)))
    }

    pub fn delete_documents_wait(&self, doc_ids: Vec<DocId>) -> io::Result<()> {
        let (ack, rx) = mpsc::channel();
        self.send(IndexCommand::DeleteDocuments {
            doc_ids,

            ack: Some(ack),
        })?;
        wait_for_acknowledgement(&rx)
    }
    pub fn replace_documents_wait(
        &self,
        old_doc_ids: Vec<DocId>,
        documents: Receiver<Vec<AnalyzedDocument>>,
    ) -> io::Result<()> {
        let (ack, acknowledged) = mpsc::channel();
        self.send(IndexCommand::ReplaceDocuments {
            old_doc_ids,
            documents,
            ack: Some(ack),
        })?;
        wait_for_acknowledgement(&acknowledged)
    }

    pub fn flush(&self) -> io::Result<()> {
        self.send(IndexCommand::Flush { ack: None })
    }

    #[timed(compaction)]
    pub fn plan_compaction(&self, config: CompactionConfig) -> io::Result<Option<CompactionJob>> {
        let (reply, rx) = mpsc::channel();

        self.send(IndexCommand::PlanCompaction { config, reply })?;

        receive(&rx, "index worker dropped compaction plan reply")?
    }

    // Waiting functions
    #[timed(indexing_documents)]
    pub fn add_indexed_documents_wait(&self, documents: Vec<AnalyzedDocument>) -> io::Result<()> {
        let (ack, rx) = mpsc::channel();

        self.send(IndexCommand::AddIndexedDocuments {
            documents: ready(documents),
            ack: Some(ack),
        })?;

        wait_for_acknowledgement(&rx)
    }

    #[timed(flushing)]
    pub fn flush_wait(&self) -> io::Result<PendingAck> {
        let (ack, rx) = mpsc::channel();

        self.send(IndexCommand::Flush { ack: Some(ack) })?;

        Ok(PendingAck(Mutex::new(rx)))
    }
    //basically flush that does not need to be waited on
    pub fn flush_deferred(&self) -> io::Result<PendingAck> {
        let (ack, rx) = mpsc::channel();
        self.send(IndexCommand::Flush { ack: Some(ack) })?;
        Ok(PendingAck(Mutex::new(rx)))
    }

    #[timed(indexing_documents)]
    pub fn add_segment_wait(
        &self,
        segments: Vec<ImmutableSegment>,
        doc_count: u64,
    ) -> io::Result<()> {
        let (ack, rx) = mpsc::channel();

        self.send(IndexCommand::AddSegment {
            segments,
            doc_count,
            ack: Some(ack),
        })?;

        wait_for_acknowledgement(&rx)
    }

    pub fn install_compaction(&self, completed: CompletedCompaction) -> io::Result<()> {
        self.send(IndexCommand::InstallCompaction {
            completed,
            ack: None,
        })
    }

    pub fn segment_count(&self) -> io::Result<usize> {
        let (ack, rx) = mpsc::channel();
        self.send(IndexCommand::SegmentCount { ack })?;

        receive(&rx, "index worker dropped segment count reply")?
    }
    /// Live on-disk segment paths, oldest first.
    /// VECTOR THINGS
    pub fn disk_segment_paths(&self) -> io::Result<Vec<PathBuf>> {
        let (reply, rx) = mpsc::channel();
        self.send(IndexCommand::DiskSegments { reply })?;
        receive(&rx, "index worker dropped disk segment reply")?
    }
    /// Attaches a finished vector file. Ok(false) means the segment was merged away meanwhile.
    pub fn install_vectors(&self, segment: PathBuf, xpath: XPathId) -> io::Result<bool> {
        let (reply, rx) = mpsc::channel();
        self.send(IndexCommand::InstallVectors {
            segment,
            xpath,
            reply,
        })?;
        receive(&rx, "index worker dropped install vectors reply")?
    }
    //stats
    pub fn get_stats(&self) -> io::Result<IndexingStats> {
        let (reply, rx) = mpsc::channel();
        self.send(IndexCommand::GetStats { reply })?;
        receive(&rx, "stats receiver dropped")?
    }
}
impl Drop for IndexWorker {
    /// Stops the worker when the handle is dropped without `shutdown()`. The worker holds a
    /// sender to its own channel, so it would not notice the handle going away otherwise.
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            drop(self.sender.send(IndexCommand::Shutdown));
            drop(handle.join());
        }
    }
}
const PUBLISH_DOC_THRESHOLD: u64 = 100;
const PUBLISH_INTERVAL: Duration = Duration::from_millis(20);

fn publish_wait(docs_since_publish: u64, since_last_publish: Duration) -> Option<Duration> {
    (docs_since_publish > 0).then(|| PUBLISH_INTERVAL.saturating_sub(since_last_publish))
}

fn run_index_worker(
    mut index: LsmIndex,
    shared: &SharedIndexSnapshot,
    receiver: &Receiver<IndexCommand>,
    published_stats: &Arc<ArcSwap<IndexingStats>>,
    self_sender: Sender<IndexCommand>,
) -> io::Result<LsmIndex> {
    let mut stats = (**published_stats.load()).clone();
    let mut docs_since_publish: u64 = 0;
    let mut last_publish = Instant::now();
    let writer = SegmentWriter::start(self_sender)?;
    // Flush acknowledgements waiting for their segments, with the flush target they need.
    let mut flush_waiters: VecDeque<(u64, Option<Acknowledgement>)> = VecDeque::new();
    loop {
        let command = match publish_wait(docs_since_publish, last_publish.elapsed()) {
            Some(timeout) => match receiver.recv_timeout(timeout) {
                Ok(command) => command,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break;
                }
            },
            // Nothing to publish: sleep until the next command arrives.
            None => match receiver.recv() {
                Ok(command) => command,
                Err(mpsc::RecvError) => {
                    break;
                }
            },
        };

        match command {
            IndexCommand::AddIndexedDocuments { documents, ack } => match documents.recv() {
                Err(_) => {
                    send_acknowledgement(ack, Err(io::Error::other("tokenizing the batch failed")));
                }
                Ok(documents) => {
                    let (added, outcome) = stage_and_merge(&mut index, documents.into_iter());

                    stats.total_documents_indexed += added;
                    docs_since_publish += added;
                    core_timing::add_bytes!(
                        "indexing_documents",
                        "memtable_growth",
                        len_u64(index.memtable_term_count())
                    );
                    maybe_publish_on_threshold(
                        shared,
                        &mut index,
                        &mut docs_since_publish,
                        &mut last_publish,
                    )?;
                    send_acknowledgement(ack, outcome);
                }
            },
            IndexCommand::DeleteDocuments { doc_ids, ack } => {
                let outcome = index.delete_documents(&doc_ids);
                if outcome.is_ok() {
                    stats.total_documents_deleted += len_u64(doc_ids.len());
                    if !doc_ids.is_empty() {
                        shared.publish(index.publish_snapshot()?);
                        docs_since_publish = 0;
                        last_publish = Instant::now();
                    }
                }
                send_acknowledgement(ack, outcome);
            }
            IndexCommand::ReplaceDocuments {
                old_doc_ids,
                documents,
                ack,
            } => {
                let outcome = match documents.recv() {
                    // nothing is deleted yet, so the index keeps the old versions
                    Err(_) => Err(io::Error::other("tokenizing the batch failed")),
                    Ok(documents) => {
                        if let Err(error) = index.delete_documents(&old_doc_ids) {
                            Err(error)
                        } else {
                            stats.total_documents_deleted += len_u64(old_doc_ids.len());
                            let (added, outcome) =
                                stage_and_merge(&mut index, documents.into_iter());
                            stats.total_documents_indexed += added;
                            shared.publish(index.publish_snapshot()?);
                            docs_since_publish = 0;
                            last_publish = Instant::now();
                            outcome
                        }
                    }
                };
                // after the publish: an acknowledged upsert is already searchable
                send_acknowledgement(ack, outcome);
            }
            IndexCommand::AddSegment {
                segments,
                doc_count,
                ack,
            } => {
                let outcome = index.add_immutable_segment(segments);
                let ok = outcome.is_ok();
                if ok {
                    stats.segments_written += 1;
                    stats.total_documents_indexed += doc_count;
                }

                if ok {
                    docs_since_publish += doc_count;
                    maybe_publish_on_threshold(
                        shared,
                        &mut index,
                        &mut docs_since_publish,
                        &mut last_publish,
                    )?;
                }
                send_acknowledgement(ack, outcome);
            }
            IndexCommand::PlanCompaction { config, reply } => {
                let plan = index.plan_compaction(config);
                // A compaction thread that stopped waiting must not stop the index worker.
                drop(reply.send(plan));
            }
            IndexCommand::InstallCompaction { completed, ack } => {
                let outcome = index.install_compaction(completed);
                let installed = matches!(&outcome, Ok(true));
                let result = outcome.map(|_| ());
                send_acknowledgement(ack, result);
                if installed {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                    stats.compactions_completed += 1;
                    stats.segment_count = index.segment_count();
                    published_stats.store(Arc::new(stats.clone()));
                }
            }
            IndexCommand::SegmentCount { ack } => {
                drop(ack.send(Ok(index.segment_count())));
            }
            IndexCommand::Flush { ack } => {
                let queued = index.queue_flush().and_then(|()| writer.submit(&mut index));
                if let Err(e) = queued {
                    send_acknowledgement(ack, Err(e));
                } else {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                    stats.segment_count = index.segment_count();
                    stats.memtable_term_count = index.memtable_term_count();
                    published_stats.store(Arc::new(stats.clone()));
                    // Acknowledged once every segment queued so far is on disk.
                    flush_waiters.push_back((index.flush_target(), ack));
                    release_flush_waiters(&mut flush_waiters, &index);
                }
            }
            IndexCommand::SegmentWritten { seq, replay } => {
                // A failure is kept in the index and reported to every waiting flush.
                if index.complete_flush(seq, replay).is_ok() {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                }
                release_flush_waiters(&mut flush_waiters, &index);
            }
            IndexCommand::Shutdown => {
                break;
            }
            IndexCommand::GetStats { reply } => {
                stats.segment_count = index.segment_count();
                stats.memtable_term_count = index.memtable_term_count();
                // A requester that stopped waiting must not stop the index worker.
                drop(reply.send(Ok(stats.clone())));
            }
            IndexCommand::Settling { config, reply } => {
                // A requester that stopped waiting must not stop the index worker.
                reply.send(index.settling(&config)).unwrap_or_default();
            }
            IndexCommand::DiskSegments { reply } => {
                // A requester that stopped waiting must not stop the index worker.
                drop(reply.send(Ok(index.disk_segment_paths())));
            }
            //publishes like new snapshot so search can see
            IndexCommand::InstallVectors {
                segment,
                xpath,
                reply,
            } => {
                let outcome = index.install_vectors(&segment, xpath);
                let installed = matches!(&outcome, Ok(true));
                drop(reply.send(outcome));
                if installed {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                }
            }
            IndexCommand::InstallTail {
                segment,
                xpath,
                reply,
            } => {
                let outcome = index.install_tail(&segment, xpath);
                let installed = matches!(&outcome, Ok(true));
                drop(reply.send(outcome));
                if installed {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                }
            }
            IndexCommand::InstallGraph {
                segment,
                xpath,
                reply,
            } => {
                let outcome = index.install_graph(&segment, xpath);
                let installed = matches!(&outcome, Ok(true));
                drop(reply.send(outcome));
                if installed {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                }
            }
            IndexCommand::InstallFold {
                segment,
                xpath,
                reply,
            } => {
                let outcome = index.install_fold(&segment, xpath);
                let installed = matches!(&outcome, Ok(true));
                drop(reply.send(outcome));
                if installed {
                    shared.publish(index.publish_snapshot()?);
                    docs_since_publish = 0;
                    last_publish = Instant::now();
                }
            }
        }

        // Commands arriving faster than PUBLISH_INTERVAL never hit the Timeout
        // branch above, so the time-based publish is also checked here.
        if docs_since_publish > 0 && last_publish.elapsed() >= PUBLISH_INTERVAL {
            shared.publish(index.publish_snapshot()?);
            docs_since_publish = 0;
            last_publish = Instant::now();
        }
        writer.submit(&mut index)?;
        stats.segment_count = index.segment_count();
        stats.memtable_term_count = index.memtable_term_count();
        published_stats.store(Arc::new(stats.clone()));
    }

    index.queue_flush()?;
    writer.submit(&mut index)?;
    while index.has_pending_flushes() {
        match receiver.recv() {
            Ok(IndexCommand::SegmentWritten { seq, replay }) => {
                drop(index.complete_flush(seq, replay));
            }
            // Commands sent after Shutdown are dropped; their senders see a closed reply.
            Ok(_) => {}
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "segment writer stopped",
                ));
            }
        }
    }
    writer.finish()?;
    shared.publish(index.publish_snapshot()?);
    release_flush_waiters(&mut flush_waiters, &index);
    index.flush_health()?;
    Ok(index)
}

/// Stages documents, merges them into the memtable and flushes at the threshold.
fn stage_and_merge(
    index: &mut LsmIndex,
    documents: impl Iterator<Item = AnalyzedDocument>,
) -> (u64, io::Result<()>) {
    let mut staging = MemIndex::default();
    let mut added = 0u64;
    let staging_cap = index.flush_threshold();

    for document in documents {
        staging.add_analyzed_document(document);
        added += 1;

        if staging.estimated_size_bytes() >= staging_cap {
            if let Err(error) = index.merge_into_memtable(std::mem::take(&mut staging)) {
                return (added, Err(error));
            }
            if index.should_flush()
                && let Err(error) = index.queue_flush()
            {
                return (added, Err(error));
            }
        }
    }

    if added > 0 {
        if let Err(error) = index.merge_into_memtable(staging) {
            return (added, Err(error));
        }
        if index.should_flush() {
            return (added, index.queue_flush());
        }
    }
    (added, Ok(()))
}
fn maybe_publish_on_threshold(
    shared: &SharedIndexSnapshot,
    index: &mut LsmIndex,
    docs_since_publish: &mut u64,
    last_publish: &mut Instant,
) -> io::Result<()> {
    if *docs_since_publish >= PUBLISH_DOC_THRESHOLD {
        shared.publish(index.publish_snapshot()?);
        *docs_since_publish = 0;
        *last_publish = Instant::now();
    }
    Ok(())
}

fn wait_for_acknowledgement(rx: &Receiver<io::Result<()>>) -> io::Result<()> {
    receive(rx, "index worker dropped acknowledgement")?
}

fn send_acknowledgement(acknowledgement: Option<Acknowledgement>, result: io::Result<()>) {
    if let Some(acknowledgement) = acknowledgement {
        drop(acknowledgement.send(result));
    }
}
/// A batch that is already tokenized, in the form `AddIndexedDocuments` takes.
fn ready(documents: Vec<AnalyzedDocument>) -> Receiver<Vec<AnalyzedDocument>> {
    let (sender, receiver) = mpsc::channel();
    drop(sender.send(documents));
    receiver
}

struct SegmentWrite {
    job: FlushJob,
    done: Sender<IndexCommand>,
}

/// Writes segment files in the order they were queued, off the index worker.
struct SegmentWriter {
    writes: Sender<SegmentWrite>,
    done: Sender<IndexCommand>,
    handle: JoinHandle<()>,
}

impl SegmentWriter {
    fn start(done: Sender<IndexCommand>) -> io::Result<Self> {
        let (writes, queue) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("segment-writer".to_owned())
            .spawn(move || run_segment_writer(queue))?;
        Ok(Self {
            writes,
            done,
            handle,
        })
    }

    /// Hands every segment the index queued to the writer thread.
    fn submit(&self, index: &mut LsmIndex) -> io::Result<()> {
        for job in index.take_flush_jobs() {
            self.writes
                .send(SegmentWrite {
                    job,
                    done: self.done.clone(),
                })
                .map_err(|_closed| {
                    io::Error::new(io::ErrorKind::BrokenPipe, "segment writer stopped")
                })?;
        }
        Ok(())
    }

    /// Lets the writer finish its queue, then joins it.
    fn finish(self) -> io::Result<()> {
        drop(self.writes);
        drop(self.done);
        self.handle
            .join()
            .map_err(|_panic| io::Error::other("segment writer panicked"))
    }
}

fn run_segment_writer(queue: Receiver<SegmentWrite>) {
    for SegmentWrite { job, done } in queue {
        let seq = job.seq();
        // A panic must still report back, or a flush waiting on this write never finishes.
        let replay = panic::catch_unwind(AssertUnwindSafe(|| {
            background_pool().install(|| job.write())
        }))
        .unwrap_or_else(|_| Err(io::Error::other("segment writer panicked")));
        if done
            .send(IndexCommand::SegmentWritten { seq, replay })
            .is_err()
        {
            return;
        }
    }
}

/// Acknowledges every waiting `Flush` whose segments have all finished writing.
fn release_flush_waiters(waiters: &mut VecDeque<(u64, Option<Acknowledgement>)>, index: &LsmIndex) {
    while waiters
        .front()
        .is_some_and(|(target, _)| index.flushed_through() >= *target)
    {
        let Some((_, ack)) = waiters.pop_front() else {
            break;
        };
        send_acknowledgement(ack, index.flush_health());
    }
}
#[timed(indexing_documents)]
#[must_use]
pub fn build_segment_batch(
    analyzer: &AnalyzerSet,
    documents: Vec<IndexedDocument>,
) -> ImmutableSegment {
    let mut mem = MemIndex::with_capacity(documents.len(), documents.len() * 8);

    for document in documents {
        mem.add_indexed_document(analyzer, &document);
    }

    mem.freeze()
}

#[timed(indexing_documents)]
#[must_use]
pub fn build_segments_parallel(
    analyzer: &AnalyzerSet,
    batches: Vec<Vec<IndexedDocument>>,
) -> Vec<ImmutableSegment> {
    batches
        .into_par_iter()
        .map(|batch| build_segment_batch(analyzer, batch))
        .collect()
}

//////////STATS AND REINDEX//////////////////
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexingStats {
    pub total_documents_indexed: u64,
    pub total_documents_deleted: u64,
    pub segments_written: u64,
    pub compactions_completed: u64,
    pub memtable_term_count: usize,
    pub segment_count: usize,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReindexStatus {
    #[default]
    Idle,
    Preparing,
    Reindexing,
    Swapping,
    CatchUp,
    Complete,
    Failed,
    Cancelled,
}
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
pub struct ReindexingStats {
    pub status: ReindexStatus,
    pub progress: u8,
    pub documents_indexed: u64,
    pub eta_seconds: Option<u64>,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle = 0,
    Reindexing = 1,
    Swapping = 2,
    CatchUp = 3,
    Complete = 4,
    Failed = 5,
    Cancelled = 6,
    Preparing = 7,
}

impl Phase {
    #[allow(
        clippy::as_conversions,
        reason = "fieldless #[repr(u8)] enum; lossless"
    )]
    const fn to_u8(self) -> u8 {
        self as u8
    }
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Reindexing,
            2 => Self::Swapping,
            3 => Self::CatchUp,
            4 => Self::Complete,
            5 => Self::Failed,
            6 => Self::Cancelled,
            7 => Self::Preparing,
            _ => Self::Idle,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Preparing => "preparing",
            Self::Reindexing => "reindexing",
            Self::Swapping => "swapping",
            Self::CatchUp => "catch_up",
            Self::Complete => "complete",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub const fn is_running(self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::Reindexing | Self::Swapping | Self::CatchUp
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProgressSnapshot {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    pub percent: u8,
    pub eta_seconds: Option<u64>,
}

impl From<ProgressSnapshot> for ReindexingStats {
    fn from(s: ProgressSnapshot) -> Self {
        Self {
            status: match s.phase {
                Phase::Idle => ReindexStatus::Idle,
                Phase::Preparing => ReindexStatus::Preparing,
                Phase::Reindexing => ReindexStatus::Reindexing,
                Phase::Swapping => ReindexStatus::Swapping,
                Phase::CatchUp => ReindexStatus::CatchUp,
                Phase::Complete => ReindexStatus::Complete,
                Phase::Failed => ReindexStatus::Failed,
                Phase::Cancelled => ReindexStatus::Cancelled,
            },
            progress: s.percent,
            documents_indexed: s.done,
            eta_seconds: s.eta_seconds,
        }
    }
}

#[derive(Debug)]
pub struct ReindexProgress {
    phase: AtomicU8,
    total: AtomicU64,
    done: AtomicU64,
    cancel: AtomicBool,
    first_add: Mutex<Option<Instant>>,
}

impl ReindexProgress {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            phase: AtomicU8::new(Phase::Idle as u8),
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            first_add: Mutex::new(None),
            cancel: AtomicBool::new(false),
        })
    }

    /// Claims the reindex slot. Returns false if one is already running.
    pub fn try_begin(&self, total: u64) -> bool {
        let claimed = self
            .phase
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (!Phase::from_u8(current).is_running()).then_some(Phase::Preparing.to_u8())
            })
            .is_ok();
        if !claimed {
            return false;
        }
        self.total.store(total, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        if let Ok(mut t) = self.first_add.lock() {
            *t = None;
        }
        true
    }

    pub fn add(&self, docs: u64) {
        let was_zero = self.done.fetch_add(docs, Ordering::Relaxed) == 0;
        if was_zero {
            self.phase
                .compare_exchange(
                    Phase::Preparing as u8,
                    Phase::Reindexing as u8,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .unwrap_or_else(|actual| actual);
            if let Ok(mut t) = self.first_add.lock() {
                t.get_or_insert_with(Instant::now);
            }
        }
    }

    pub fn grow_total(&self, extra: u64) {
        self.total.fetch_add(extra, Ordering::Relaxed);
    }

    pub fn set_phase(&self, phase: Phase) {
        self.phase.store(phase as u8, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn reset(&self) {
        self.phase.store(Phase::Idle as u8, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        self.cancel.store(false, Ordering::Relaxed);
        *self
            .first_add
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub fn phase(&self) -> Phase {
        Phase::from_u8(self.phase.load(Ordering::Acquire))
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        let phase = self.phase();
        let total = self.total.load(Ordering::Relaxed);
        let raw_done = self.done.load(Ordering::Relaxed);
        let done = if total > 0 {
            raw_done.min(total)
        } else {
            raw_done
        };

        let percent = if phase == Phase::Complete {
            100
        } else if total == 0 {
            0
        } else {
            u8::try_from((u128::from(done) * 100) / u128::from(total)).unwrap_or(100)
        };

        ProgressSnapshot {
            phase,
            done,
            total,
            percent,
            eta_seconds: self.eta(phase, done, total),
        }
    }

    fn eta(&self, phase: Phase, done: u64, total: u64) -> Option<u64> {
        if !matches!(phase, Phase::Reindexing | Phase::CatchUp) {
            return None;
        }
        if done == 0 || total == 0 || done >= total {
            return None;
        }
        // One window's worth of work divided by a couple of seconds is noise.
        // Wait for 2% before publishing a number.
        if done.saturating_mul(50) < total {
            return None;
        }

        let started = (*self.first_add.lock().ok()?)?;
        let ms = started.elapsed().as_millis();
        if ms < 2_000 {
            return None;
        }
        // remaining / (done per second), whole seconds rounded up; 0 < done < total checked above
        let remaining = u128::from(total - done);
        let secs = (remaining * ms).div_ceil(u128::from(done) * 1000);
        Some(round_eta(u64::try_from(secs).unwrap_or(u64::MAX)))
    }
}

fn round_eta(secs: u64) -> u64 {
    let s = secs.min(u64::from(u32::MAX));
    match s {
        0..=30 => s,
        31..=300 => s.div_ceil(5) * 5,
        _ => s.div_ceil(30) * 30,
    }
}
