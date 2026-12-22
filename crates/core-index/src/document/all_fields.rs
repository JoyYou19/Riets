use core_timing::timed;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use super::policy::FieldKind;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AllFields {
    //xpath -> IndexKind if not found them None
    fields: BTreeMap<String, FieldKind>,
}

impl AllFields {
    pub const FILE_NAME: &'static str = "all_fields.json";

    fn path(root: &Path) -> PathBuf {
        root.join(Self::FILE_NAME)
    }

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[timed(database_lifecycle)]
    pub fn load(root: impl AsRef<Path>) -> io::Result<Self> {
        let path = Self::path(root.as_ref());
        if !path.exists() {
            return Ok(Self::new());
        }
        let contents = fs::read_to_string(path)?;

        serde_json::from_str(&contents).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    #[timed(writing_files)]
    pub fn save(&self, root: impl AsRef<Path>) -> io::Result<()> {
        let contents = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        crate::write_atomically(&Self::path(root.as_ref()), contents.as_bytes())
    }

    #[must_use]
    pub const fn get_fields(&self) -> &BTreeMap<String, FieldKind> {
        &self.fields
    }

    pub const fn get_fields_mut(&mut self) -> &mut BTreeMap<String, FieldKind> {
        &mut self.fields
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
    #[timed(database_lifecycle)]
    pub fn load_or_empty(root: impl AsRef<Path>) -> (Self, Option<String>) {
        let path = Self::path(root.as_ref());
        if !path.exists() {
            return (Self::new(), None);
        }
        match fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|contents| serde_json::from_str(&contents).map_err(|e| e.to_string()))
        {
            Ok(fields) => (fields, None),
            Err(reason) => (Self::new(), Some(format!("{}: {reason}", path.display()))),
        }
    }
}
