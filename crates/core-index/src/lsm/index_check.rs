use std::{
    fmt::{self, Formatter},
    fs, io,
    path::{Path, PathBuf},
};

use crate::disk::reader::DiskSegment;
use crate::lsm::{deletes, manifest};

pub enum IndexProblem {
    IndexIsNotADirectory,
    ManifestUnreadable(io::Error),
    ManifestMissingButSegmentsExist(Vec<PathBuf>),
    SegmentUnreadable { segment: PathBuf, error: io::Error },
    DeletesUnreadable(io::Error),
}
impl fmt::Display for IndexProblem {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::IndexIsNotADirectory => write!(formatter, "index path is not a directory"),
            Self::ManifestUnreadable(error) => write!(formatter, "manifest unreadable: {error}"),
            Self::ManifestMissingButSegmentsExist(segments) => write!(
                formatter,
                "manifest missing but {} segment files exist",
                segments.len()
            ),
            Self::SegmentUnreadable { segment, error } => {
                write!(
                    formatter,
                    "segment {} unreadable: {error}",
                    segment.display()
                )
            }
            Self::DeletesUnreadable(error) => write!(formatter, "deletes file unreadable: {error}"),
        }
    }
}
/// Reads an index directory and reports what is wrong. Writes nothing.
pub fn check_index(index_root: &Path) -> Vec<IndexProblem> {
    let mut problems = Vec::new();
    if !index_root.exists() {
        return problems; // a missing index is the documents' question: see check_shard
    }
    if !index_root.is_dir() {
        problems.push(IndexProblem::IndexIsNotADirectory);
        return problems;
    }

    let listed_segments = match manifest::read_manifest(index_root) {
        Ok(listed) => listed,
        Err(e) => {
            problems.push(IndexProblem::ManifestUnreadable(e));
            return problems;
        }
    };

    if listed_segments.is_empty() {
        let segment_files_on_disk = segment_files_in(index_root);
        if !segment_files_on_disk.is_empty() {
            problems.push(IndexProblem::ManifestMissingButSegmentsExist(
                segment_files_on_disk,
            ));
        }
    }

    for segment in listed_segments {
        if let Err(error) = DiskSegment::open(&segment) {
            problems.push(IndexProblem::SegmentUnreadable { segment, error });
        }
    }

    if let Err(e) = deletes::read_deletes(index_root) {
        problems.push(IndexProblem::DeletesUnreadable(e));
    }
    problems
}

fn segment_files_in(index_root: &Path) -> Vec<PathBuf> {
    fs::read_dir(index_root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("segment-")
                        && Path::new(name)
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("idx"))
                })
        })
        .collect()
}
