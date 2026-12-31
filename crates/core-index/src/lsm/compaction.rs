use crate::{
    array_rows::ArrayRowIndex, background::background_pool, disk::{
        reader::{DiskSegment, DocLengths}, writer::{MergeSource, write_merged_segment},
    }, document::indexed::BoolField, lsm::index_worker::{IndexCommand, ask}, numeric_values::{NumericField, NumericFields, NumericPoints, unpack}, posting::DeleteSet, segment::{ImmutableSegment, SegmentHandle}, text_values::{TextField, TextFields}, types::{DocId, TermKey, XPathId}, vector::{SegmentVectors, VectorFile, merge_vector_files, vector_file_path},
};
use core_timing::timed;
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    thread,
    time::{Duration, Instant},
};

type TermIter<'a> = Box<dyn Iterator<Item = (TermKey, MergeSource<'a>)> + 'a>;

enum OpenSegment {
    Disk(Box<DiskSegment>),
    Memory(Arc<ImmutableSegment>),
}
const STOP_POLL: Duration = Duration::from_millis(100);
impl OpenSegment {
    fn doc_lengths(&self) -> Box<dyn Iterator<Item = ((DocId, XPathId), u32)> + '_> {
        match self {
            Self::Disk(d) => Box::new(d.doc_lengths().iter()),
            Self::Memory(m) => Box::new(m.doc_lengths().iter().map(|(&key, &len)| (key, len))),
        }
    }

    fn numeric_fields(&self) -> &NumericFields {
        match self {
            Self::Disk(d) => d.numeric_fields(),
            Self::Memory(m) => m.numeric_fields(),
        }
    }

    fn bool_fields(&self) -> &BTreeMap<XPathId, BoolField> {
        match self {
            Self::Disk(d) => d.bool_fields(),
            Self::Memory(m) => m.bool_fields(),
        }
    }
    fn text_fields(&self) -> &TextFields {
        match self {
            Self::Disk(disk_segment) => disk_segment.text_fields(),
            Self::Memory(memory_segment) => memory_segment.text_fields(),
        }
    }

    fn iter_terms(&self) -> TermIter<'_> {
        match self {
            Self::Disk(d) => Box::new(d.iter_terms()),
            Self::Memory(m) => Box::new(
                m.terms()
                    .iter()
                    .map(|(k, v)| (k.clone(), MergeSource::Memory(v))),
            ),
        }
    }

    fn array_row_index(&self) -> &ArrayRowIndex {
        match self {
            Self::Disk(d) => d.array_row_index(),
            Self::Memory(m) => m.array_row_index(),
        }
    }
}

struct MergedTerms<'a> {
    sources: Vec<TermIter<'a>>,
    heads: Vec<Option<MergeSource<'a>>>,
    heap: BinaryHeap<Reverse<(TermKey, usize)>>,
}

impl<'a> MergedTerms<'a> {
    fn new(mut sources: Vec<TermIter<'a>>) -> Self {
        let mut heads = Vec::with_capacity(sources.len());
        let mut heap = BinaryHeap::with_capacity(sources.len());
        for (index, source) in sources.iter_mut().enumerate() {
            match source.next() {
                Some((key, source_head)) => {
                    heap.push(Reverse((key, index)));
                    heads.push(Some(source_head));
                }
                None => heads.push(None),
            }
        }
        Self {
            sources,
            heads,
            heap,
        }
    }

    /// Takes the current source of `index` and loads its next term.
    fn advance(&mut self, index: usize) -> Option<MergeSource<'a>> {
        let slot = self.heads.get_mut(index)?;
        let head = slot.take();
        if let Some((key, next)) = self.sources.get_mut(index)?.next() {
            self.heap.push(Reverse((key, index)));
            *slot = Some(next);
        }
        head
    }
}

impl<'a> Iterator for MergedTerms<'a> {
    type Item = (TermKey, Vec<MergeSource<'a>>);

    fn next(&mut self) -> Option<Self::Item> {
        let Reverse((key, index)) = self.heap.pop()?;
        let mut group: Vec<MergeSource<'a>> = self.advance(index).into_iter().collect();
        // same term in other sources: ties pop in source order, which is doc order
        while matches!(self.heap.peek(), Some(Reverse((next, _))) if *next == key) {
            let Reverse((_, other)) = self.heap.pop()?;
            group.extend(self.advance(other));
        }
        Some((key, group))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CompactionConfig {
    pub max_segments_per_compaction: usize,
    pub compact_when_segments_at_least: usize,
    /// A tiered run only contains segments whose sizes are within this factor of each other.
    pub size_ratio: u64,
    /// Fewest similar-sized adjacent segments worth merging.
    pub min_width: usize,
    /// Above this many segments, the cheapest adjacent run is merged even if sizes differ.
    pub max_segments: usize,
    /// After this long without inserts or deletes, similar-sized neighbours are merged even
    /// when fewer than `min_width` of them qualify.
    pub idle_merge_after: Duration,
}
impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            max_segments_per_compaction: 16,
            //when this much never merge below
            compact_when_segments_at_least: 2,
            //segment similarity sratio
            size_ratio: 2,
            //similar sized segements worth to merge
            min_width: 4,
            //max segements forces merge
            max_segments: 10,
            idle_merge_after: Duration::from_secs(10),
        }
    }
}
#[derive(Debug, Clone)]
pub struct CompactionJob {
    pub job_id: u64,
    pub selected: Vec<SegmentHandle>,
    pub deleted: Arc<DeleteSet>,
    pub delete_generation: u64,
    pub output_path: PathBuf,
    pub vectors: Vec<SegmentVectors>,
}
#[derive(Debug)]
pub struct CompletedCompaction {
    pub job_id: u64,
    pub selected: Vec<SegmentHandle>,
    pub output_path: PathBuf,
    pub delete_generation: u64,
    pub vector_xpaths: Vec<XPathId>,
}
#[timed(compaction)]
pub fn compact_segments_streaming(
    handles: &[SegmentHandle],
    deleted: &DeleteSet,
    output_path: &Path,
    stop: &AtomicBool,
) -> io::Result<()> {
    let mut opened = Vec::with_capacity(handles.len());
    for handle in handles {
        opened.push(match handle {
            SegmentHandle::Disk(path) => OpenSegment::Disk(Box::new(DiskSegment::open(path)?)),
            SegmentHandle::Memory(segment) => OpenSegment::Memory(Arc::clone(segment)),
        });
    }

    let merged_doc_lengths = DocLengths::from_entries(|| {
        opened
            .iter()
            .flat_map(OpenSegment::doc_lengths)
            .filter(|&((doc_id, _), _)| !deleted.contains(doc_id))
    });

    let mut numeric_sources: BTreeMap<XPathId, Vec<&NumericField>> = BTreeMap::new();
    for segment in &opened {
        for (xpath, field) in segment.numeric_fields().iter() {
            numeric_sources.entry(xpath).or_default().push(field);
        }
    }
    // one field at a time: only its points are in memory unsorted
    let mut merged_numeric_fields = NumericFields::default();
    for (xpath, sources) in numeric_sources {
        let kind = sources
            .first()
            .map(|field| field.kind())
            .unwrap_or_default();
        let mut points = Vec::with_capacity(sources.iter().map(|field| field.len()).sum());
        for field in sources {
            points.extend(
                field
                    .iter_packed()
                    .filter(|&(doc_id, _)| !deleted.contains(doc_id)),
            );
        }
        if !points.is_empty() {
            merged_numeric_fields.insert_field(xpath, NumericField::build_packed(kind, points));
        }
    }
    let mut sources_by_xpath: BTreeMap<XPathId, Vec<&TextField>> = BTreeMap::new();
    for segment in &opened {
        for (xpath, field) in segment.text_fields().iter() {
            sources_by_xpath.entry(xpath).or_default().push(field);
        }
    }
    let mut merged_text_fields = TextFields::default();
    for (xpath, sources) in sources_by_xpath {
        let merged_field = TextField::merge(&sources, deleted);
        if !merged_field.doc_values().is_empty() {
            merged_text_fields.insert_field(xpath, merged_field);
        }
    }

    let mut merged_bool_fields: BTreeMap<XPathId, BoolField> = BTreeMap::new();
    for segment in &opened {
        for (xpath, field) in segment.bool_fields() {
            let slot = merged_bool_fields.entry(*xpath).or_default();
            for id in &field.true_ids {
                if !deleted.contains(id) {
                    slot.true_ids.insert(id);
                }
            }
            for id in &field.false_ids {
                if !deleted.contains(id) {
                    slot.false_ids.insert(id);
                }
            }
        }
    }

    let mut merged_array_rows = ArrayRowIndex::default();
    for segment in &opened {
        merged_array_rows.merge_from(segment.array_row_index())?;
    }

    let sources: Vec<TermIter<'_>> = opened.iter().map(OpenSegment::iter_terms).collect();
    let merged_terms = MergedTerms::new(sources)
        .take_while(|_| !stop.load(Ordering::Relaxed))
        .map(|(key, sources)| (key.xpath, key.term, sources));

    write_merged_segment(
        output_path,
        merged_terms,
        deleted,
        &merged_doc_lengths,
        &merged_numeric_fields,
        &merged_text_fields,
        &merged_array_rows,
        &merged_bool_fields,
    )?;
    if stop.load(Ordering::Relaxed) {
        return Err(interrupted());
    }
    Ok(())
}
/// Merges the selected segments' vectors into one file per field next to `output_path`,
/// dropping deleted documents. Returns the fields that got a file. A failure only loses
/// that field's vectors (the embedding worker rebuilds them); it never fails the compaction.
#[timed(compaction)]
#[must_use]
pub fn compact_vectors(
    vectors: &[SegmentVectors],
    deleted: &DeleteSet,
    output_path: &Path,
) -> Vec<XPathId> {
    let mut xpaths: Vec<XPathId> = vectors.iter().map(|entry| entry.xpath).collect();
    xpaths.sort_unstable();
    xpaths.dedup();

    let mut produced = Vec::with_capacity(xpaths.len());
    for xpath in xpaths {
        let inputs: Vec<&VectorFile> = vectors
            .iter()
            .filter(|entry| entry.xpath == xpath)
            .flat_map(|entry| std::iter::once(entry.file.as_ref()).chain(entry.tail.as_deref()))
            .collect();
        let target = vector_file_path(output_path, xpath);
        match merge_vector_files(&inputs, deleted, &target) {
            Ok(written) if written > 0 => produced.push(xpath),
            Ok(_) | Err(_) => {
                drop(fs::remove_file(&target));
            }
        }
    }
    produced
}

/// Plans, runs and installs at most one compaction.
/// Returns Ok(true) if a job was installed, Ok(false) if there was nothing to do.
pub fn run_compaction_cycle(
    sender: &Sender<IndexCommand>,
    config: CompactionConfig,
    stop: &AtomicBool,
    log: &slog::Logger,
) -> io::Result<bool> {
    let Some(job) = ask(
        sender,
        |reply| IndexCommand::PlanCompaction { config, reply },
        "index worker dropped compaction plan reply",
    )?
    else {
        return Ok(false);
    };
    if stop.load(Ordering::Relaxed) {
        return Err(interrupted());
    }
    // slet shard_log=slog::Logger;
    let output_path = job.output_path.clone();
    let completed = match background_pool().install(|| run_compaction_job(job, stop)) {
        Ok(completed) => completed,
        Err(err) => {
            if let Err(remove_err) = fs::remove_file(&output_path)
                && remove_err.kind() != io::ErrorKind::NotFound
            {
                slog::warn!(log, "failed to remove partial compaction output";
                        "path" => %output_path.display(),
                        "error" => %remove_err);
            }
            return Err(io::Error::new(
                err.kind(),
                format!("{}: {}", output_path.display(), err),
            ));
        }
    };

    ask(
        sender,
        |ack| IndexCommand::InstallCompaction {
            completed,
            ack: Some(ack),
        },
        "index worker dropped install acknowledgement",
    )?;

    Ok(true)
}

pub fn sleep_unless_stopped(stop: &AtomicBool, total: Duration) {
    let deadline = Instant::now() + total;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep(STOP_POLL.min(deadline - now));
    }
}

fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "compaction stopped")
}

#[timed(compaction)]
fn run_compaction_job(job: CompactionJob, stop: &AtomicBool) -> io::Result<CompletedCompaction> {
    compact_segments_streaming(&job.selected, &job.deleted, &job.output_path, stop)?;
    let vector_xpaths = compact_vectors(&job.vectors, &job.deleted, &job.output_path);
    Ok(CompletedCompaction {
        job_id: job.job_id,
        selected: job.selected,
        output_path: job.output_path,
        delete_generation: job.delete_generation,
        vector_xpaths,
    })
}
