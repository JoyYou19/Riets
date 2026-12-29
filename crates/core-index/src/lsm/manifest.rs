use ahash::HashSet;
use core_timing::timed;
use std::fs::File;
use std::io::Write;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const MANIFEST_FILE: &str = "manifest.txt";

pub(super) fn manifest_path(root: &Path) -> PathBuf {
    root.join(MANIFEST_FILE)
}
const SEGMENT_PREFIX: &str = "segment-";

/// `segment-17.idx`: the file name of index segment `id`.
pub(super) fn segment_file_name(id: u64) -> String {
    format!("{SEGMENT_PREFIX}{id}.idx")
}

/// The segment a file belongs to: 17 for `segment-17.idx`, `segment-17.3.vec`,
/// `segment-17.3.hnsw` and `segment-17.idx.tmp`. None for anything else.
pub(super) fn segment_id_of(file_name: &str) -> Option<u64> {
    file_name
        .split('.')
        .next()?
        .strip_prefix(SEGMENT_PREFIX)?
        .parse()
        .ok()
}
pub(super) fn remove_leftovers(root: &Path, live: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
    let live_ids: HashSet<u64> = live
        .iter()
        .filter_map(|path| segment_id_of(path.file_name()?.to_str()?))
        .collect();
    let mut removed = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let orphan = segment_id_of(name).is_some_and(|id| !live_ids.contains(&id));
        if Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
            || orphan
        {
            fs::remove_file(entry.path())?;
            removed.push(entry.path());
        }
    }
    Ok(removed)
}

#[timed(database_lifecycle)]
pub(super) fn read_manifest(root: &Path) -> io::Result<Vec<PathBuf>> {
    let path = manifest_path(root);
    if !path.exists() {
        let segment_files = segment_files_in(root);
        if segment_files.is_empty() {
            return Ok(Vec::new());
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is missing but {} segment files exist; repair the database",
                path.display(),
                segment_files.len()
            ),
        ));
    }

    let text = fs::read_to_string(&path)?;
    let mut live = Vec::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (name, removed) = match line.strip_suffix(".del") {
            Some(name) => (name, true),
            None => (line, false),
        };
        if !is_plain_file_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("manifest line '{line}' is not a plain segment file name"),
            ));
        }
        if removed {
            live.retain(|listed| listed != name);
        } else if !live.iter().any(|listed| listed == name) {
            live.push(name.to_owned());
        }
    }

    Ok(live.into_iter().map(|name| root.join(name)).collect())
}

/// A file name in the index folder itself: no separators, no `.` or `..`.
fn is_plain_file_name(name: &str) -> bool {
    !name.contains(['/', '\\']) && name != "." && name != ".."
}
pub(super) fn compact_manifest(root: &Path, live: &[PathBuf]) -> io::Result<()> {
    let mut text = String::new();
    for path in live {
        if let Some(name) = path.file_name() {
            text.push_str(&name.to_string_lossy());
            text.push('\n');
        }
    }
    let path = manifest_path(root);
    let tmp = path.with_extension("txt.tmp");
    let mut file = File::create(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, &path)?;
    // the rename must be durable before the merged inputs are deleted
    File::open(root)?.sync_all()
}
#[timed(writing_files)]
pub(super) fn append_segment(root: &Path, segment: &Path) -> io::Result<()> {
    let file_name = segment.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "segment path has no file name")
    })?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(manifest_path(root))?;
    writeln!(file, "{}", file_name.to_string_lossy())?;
    file.sync_data()?;
    // Persists both the new segment's and (first time) the manifest's directory entry.
    File::open(root)?.sync_all()
}
pub(super) fn segment_files_in(index_root: &Path) -> Vec<PathBuf> {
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
