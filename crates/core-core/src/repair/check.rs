use std::path::{Path, PathBuf};

use core_index::document::IndexPolicy;
use core_index::document::all_fields::AllFields;
use core_index::lsm::index_check::{IndexProblem, check_index};

pub enum Problem {
    PolicyBroken {
        error: String,
        saved_copy_loads: bool,
    },
    ConfigBroken(String),
    AllFieldsBroken(String),
    Index {
        shard: PathBuf,
        problem: IndexProblem,
    },
    IndexMissingWhileDocumentsExist {
        shard: PathBuf,
    },
    DocumentsMissing {
        shard: PathBuf,
    },
    NoShards,
}

impl Problem {
    /// Whether repair may fix it. Document problems never are.
    pub const fn repairable(&self) -> bool {
        !matches!(self, Self::DocumentsMissing { .. } | Self::NoShards)
    }
    pub fn describe(&self) -> String {
        match self {
            Self::PolicyBroken {
                error,
                saved_copy_loads,
            } => format!(
                "policy broken: {error} (saved copy {})",
                if *saved_copy_loads {
                    "loads"
                } else {
                    "is also broken"
                }
            ),
            Self::ConfigBroken(error) => format!("config broken: {error}"),
            Self::AllFieldsBroken(error) => format!("all_fields broken: {error}"),
            Self::Index { shard, problem } => format!("{}: {problem}", shard.display()),
            Self::IndexMissingWhileDocumentsExist { shard } => {
                format!("{}: index missing while documents exist", shard.display())
            }
            Self::DocumentsMissing { shard } => {
                format!(
                    "{}: documents missing, restore from a backup",
                    shard.display()
                )
            }
            Self::NoShards => {
                "no shard directories: delete the database and create it again".to_owned()
            }
        }
    }
}

pub fn check_database(database_root: &Path) -> Vec<Problem> {
    let mut problems = Vec::new();

    let policy_file = database_root.join(IndexPolicy::POLICY_FILE_NAME);
    if let Err(e) = IndexPolicy::read_and_validate(&policy_file) {
        let full_copy = database_root.join(IndexPolicy::BACKUP_FILE_NAME);
        problems.push(Problem::PolicyBroken {
            error: e.to_string(),
            saved_copy_loads: IndexPolicy::read_and_validate(&full_copy).is_ok(),
        });
    }

    if let Err(e) = crate::DatabaseOptions::load_from_file(database_root) {
        problems.push(Problem::ConfigBroken(e.to_string()));
    }
    if let Err(e) = AllFields::load(database_root) {
        problems.push(Problem::AllFieldsBroken(e.to_string()));
    }

    let shard_roots = shard_directories(database_root);
    if shard_roots.is_empty() {
        problems.push(Problem::NoShards);
        return problems;
    }
    for shard_root in shard_roots {
        check_shard(&shard_root, &mut problems);
    }
    problems
}

fn check_shard(shard_root: &Path, problems: &mut Vec<Problem>) {
    let index_root = shard_root.join("index");
    let documents_root = shard_root.join("documents");

    let documents_exist = documents_root
        .read_dir()
        .is_ok_and(|mut entries| entries.next().is_some());
    if !documents_exist {
        problems.push(Problem::DocumentsMissing {
            shard: shard_root.to_path_buf(),
        });
        return;
    }
    if !index_root.exists() {
        problems.push(Problem::IndexMissingWhileDocumentsExist {
            shard: shard_root.to_path_buf(),
        });
        return;
    }
    for problem in check_index(&index_root) {
        problems.push(Problem::Index {
            shard: shard_root.to_path_buf(),
            problem,
        });
    }
}

pub(crate) fn shard_directories(database_root: &Path) -> Vec<PathBuf> {
    let mut shard_roots: Vec<PathBuf> = std::fs::read_dir(database_root.join("shards"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    shard_roots.sort();
    shard_roots
}
