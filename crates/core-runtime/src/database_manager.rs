//One slot per database, each owning its ShardManager.
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use core_core::shard_manager::ShardManager;
use core_protocol::errors::CorelamoError;
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock as Gate};

use crate::database_helpers::{colliding_dir, normalize_db_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotState {
    Creating,
    Live,
    Deleting,
    Renaming,
    NeedsRepair,
}

struct Inner {
    state: SlotState,
    manager: Option<Arc<ShardManager>>,
    load_error: Option<String>,
}

pub(crate) struct DbSlot(pub String, pub PathBuf, RwLock<Inner>, pub Arc<Gate<()>>);

impl DbSlot {
    fn with_state(
        name: String,
        dir: PathBuf,
        state: SlotState,
        manager: Option<Arc<ShardManager>>,
    ) -> Self {
        Self(
            name,
            dir,
            RwLock::new(Inner {
                state,
                manager,
                load_error: None,
            }),
            Arc::new(Gate::new(())),
        )
    }

    pub(crate) fn live(name: String, dir: PathBuf, manager: Arc<ShardManager>) -> Self {
        Self::with_state(name, dir, SlotState::Live, Some(manager))
    }

    pub(crate) fn needs_repair(name: String, dir: PathBuf, load_error: String) -> Self {
        let slot = Self::with_state(name, dir, SlotState::NeedsRepair, None);
        slot.inner_write().load_error = Some(load_error);
        slot
    }
    pub(crate) fn set_needs_repair(&self, load_error: String) {
        let mut inner = self.inner_write();
        inner.manager = None;
        inner.state = SlotState::NeedsRepair;
        inner.load_error = Some(load_error);
    }
    pub(crate) fn load_error(&self) -> Option<String> {
        self.inner_read().load_error.clone()
    }
    pub(crate) fn state(&self) -> SlotState {
        self.inner_read().state
    }

    /// Read access to this database's gate: held by document and search work for as long as
    /// it touches the database. Owned, so it can outlive the caller's `Arc<DbSlot>`.
    pub(crate) async fn read(&self) -> OwnedRwLockReadGuard<()> {
        Arc::clone(&self.3).read_owned().await
    }

    /// Write access: held by lifecycle, configuration and restore work.
    pub(crate) async fn write(&self) -> OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.3).write_owned().await
    }

    pub(crate) fn manager(&self) -> Result<Arc<ShardManager>, CorelamoError> {
        let inner = self.inner_read();
        match inner.state {
            SlotState::Live => inner.manager.as_ref().map(Arc::clone).ok_or_else(|| {
                CorelamoError::Internal(format!("database '{}' has no manager", self.0))
            }),
            SlotState::Creating => Err(CorelamoError::Conflict(format!(
                "database '{}' is being created",
                self.0
            ))),
            SlotState::Deleting => Err(CorelamoError::Conflict(format!(
                "database '{}' is being deleted",
                self.0
            ))),
            SlotState::Renaming => Err(CorelamoError::Conflict(format!(
                "database '{}' is being renamed",
                self.0
            ))),
            SlotState::NeedsRepair => Err(CorelamoError::Conflict(format!(
                "database '{}' failed to load and needs repair:{}",
                self.0,
                inner.load_error.as_deref().unwrap_or("unknown error")


            ))),
        }

    }

    pub(crate) fn set_live(&self, manager: Arc<ShardManager>) {
        let mut inner = self.inner_write();
        inner.manager = Some(manager);
        inner.state = SlotState::Live;
        inner.load_error = None;
    }

    pub(crate) fn set_state(&self, state: SlotState) {
        self.inner_write().state = state;
    }

    fn inner_read(&self) -> RwLockReadGuard<'_, Inner> {
        self.2
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn inner_write(&self) -> RwLockWriteGuard<'_, Inner> {
        self.2
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(crate) struct Databases {
    dir: PathBuf,
    slots: RwLock<HashMap<String, Arc<DbSlot>>>,
}

impl Databases {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            slots: RwLock::new(HashMap::new()),
        }
    }

    pub(crate) const fn dir(&self) -> &PathBuf {
        &self.dir
    }

    pub(crate) fn get(&self, name: &str) -> Result<Arc<DbSlot>, CorelamoError> {
        let name = normalize_db_name(name);
        self.read()
            .get(&name)
            .cloned()
            .ok_or_else(|| CorelamoError::NotFound(format!("database '{name}' not found")))
    }

    pub(crate) fn list(&self) -> Vec<Arc<DbSlot>> {
        self.read().values().cloned().collect()
    }

    pub(crate) fn remove(&self, name: &str) -> Option<Arc<DbSlot>> {
        self.write().remove(&normalize_db_name(name))
    }

    pub(crate) fn reserve(&self, name: &str) -> Result<Arc<DbSlot>, CorelamoError> {
        let name = normalize_db_name(name);
        let mut slots = self.write();
        if slots.contains_key(&name) {
            return Err(CorelamoError::AlreadyExists(format!(
                "database '{name}' already exists"
            )));
        }
        if let Some(other) = colliding_dir(&self.dir, &name) {
            return Err(CorelamoError::AlreadyExists(format!(
                "database '{name}' already exists on disk as '{other}'"
            )));
        }
        let slot = Arc::new(DbSlot::with_state(
            name.clone(),
            self.dir.join(&name),
            SlotState::Creating,
            None,
        ));
        slots.insert(name, Arc::clone(&slot));
        Ok(slot)
    }

    /// Puts a slot in without reserving: used at boot, and by a rename for its new name.
    pub(crate) fn insert(&self, slot: Arc<DbSlot>) -> Result<(), CorelamoError> {
        let mut slots = self.write();
        if slots.contains_key(&slot.0) {
            return Err(CorelamoError::AlreadyExists(format!(
                "database '{}' already exists",
                slot.0
            )));
        }
        slots.insert(slot.0.clone(), slot);
        drop(slots);
        Ok(())
    }

    fn read(&self) -> RwLockReadGuard<'_, HashMap<String, Arc<DbSlot>>> {
        self.slots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, HashMap<String, Arc<DbSlot>>> {
        self.slots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
