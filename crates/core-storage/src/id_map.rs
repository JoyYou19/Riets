//new id map concept combines the location and external-> internal map into one structure
use std::sync::{
    Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

use ahash::RandomState;
use core_index::types::DocId;
use dashmap::DashMap;
use hashbrown::{HashTable, hash_table::Entry};

use crate::binary_store::{DocLocation, ExternalId};

const TABLES: usize = 64;
/// The low 40 bits of an internal id are stored; the rest (the shard) is the same for all.
const LOCAL_MASK: u64 = (1 << 40) - 1;

#[derive(Debug, Clone, Copy)]
struct LocalId([u8; 5]);

#[derive(Debug)]
pub struct IdMap {
    chunks: DashMap<u64, Chunk>,
    tables: Vec<RwLock<HashTable<LocalId>>>,
    hasher: RandomState,
    shard_bits: AtomicU64,
    len: AtomicUsize,
}

impl Default for IdMap {
    fn default() -> Self {
        Self {
            chunks: DashMap::new(),
            tables: (0..TABLES).map(|_| RwLock::default()).collect(),
            hasher: RandomState::new(),
            shard_bits: AtomicU64::new(0),
            len: AtomicUsize::new(0),
        }
    }
}

impl IdMap {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn hash(&self, external_id: &str) -> u64 {
        self.hasher.hash_one(external_id)
    }

    #[allow(clippy::indexing_slicing, reason = "the index is below TABLES")]
    fn table(&self, hash: u64) -> &RwLock<HashTable<LocalId>> {
        // hashbrown uses the low and the top bits, so pick the table by the middle ones
        &self.tables[(hash >> 32) as usize % TABLES]
    }

    fn read(&self, hash: u64) -> RwLockReadGuard<'_, HashTable<LocalId>> {
        self.table(hash)
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, hash: u64) -> RwLockWriteGuard<'_, HashTable<LocalId>> {
        self.table(hash)
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn full_id(&self, local: LocalId) -> DocId {
        let mut bytes = [0; 8];
        for (to, from) in bytes.iter_mut().zip(local.0) {
            *to = from;
        }
        self.shard_bits.load(Ordering::Relaxed) | u64::from_le_bytes(bytes)
    }

    fn local_id(internal_id: DocId) -> LocalId {
        let mut bytes = [0; 5];
        for (to, from) in bytes.iter_mut().zip(internal_id.to_le_bytes()) {
            *to = from;
        }
        LocalId(bytes)
    }

    /// Does the slot of `local` hold `external_id`?
    fn matches(&self, local: LocalId, external_id: &str) -> bool {
        let id = self.full_id(local);
        self.chunks
            .get(&chunk_of(id))
            .is_some_and(|chunk| chunk.external_id(slot_of(id)) == Some(external_id))
    }

    /// The hash of a stored id, for when a table grows.
    fn rehash(&self, local: LocalId) -> u64 {
        let id = self.full_id(local);
        self.chunks
            .get(&chunk_of(id))
            .and_then(|chunk| chunk.external_id(slot_of(id)).map(|text| self.hash(text)))
            .unwrap_or(0)
    }

    fn find(&self, table: &HashTable<LocalId>, hash: u64, external_id: &str) -> Option<DocId> {
        table
            .find(hash, |&local| self.matches(local, external_id))
            .map(|&local| self.full_id(local))
    }

    fn location_of(&self, internal_id: DocId) -> Option<DocLocation> {
        let chunk = self.chunks.get(&chunk_of(internal_id))?;
        let slot = chunk.get(slot_of(internal_id))?;
        Some(DocLocation {
            internal_id,
            offset: u64::from(slot.offset),
            segment: slot.segment,
            len: slot.len?.get(),
        })
    }

    fn set_slot(&self, external_id: &str, location: DocLocation) {
        // the store refuses larger offsets; one here would fail the read, not return another document
        let offset = u32::try_from(location.offset).unwrap_or(u32::MAX);
        self.chunks
            .entry(chunk_of(location.internal_id))
            .or_default()
            .set(
                slot_of(location.internal_id),
                external_id,
                offset,
                location.segment,
                location.len,
            );
    }

    fn clear_slot(&self, internal_id: DocId) {
        let chunk = chunk_of(internal_id);
        if let Some(mut found) = self.chunks.get_mut(&chunk) {
            found.clear(slot_of(internal_id));
        }
        self.chunks.remove_if(&chunk, |_, found| found.is_empty());
    }

    /// Where the current version of a document is.
    #[must_use]
    pub fn location(&self, external_id: &str) -> Option<DocLocation> {
        let hash = self.hash(external_id);
        let table = self.read(hash);
        let internal_id = self.find(&table, hash, external_id)?;
        self.location_of(internal_id)
    }

    /// The external id of an internal id. Also answers for a replaced version until it is retired.
    #[must_use]
    pub fn external_id(&self, internal_id: DocId) -> Option<ExternalId> {
        let chunk = self.chunks.get(&chunk_of(internal_id))?;
        chunk.external_id(slot_of(internal_id)).map(Arc::from)
    }

    #[must_use]
    pub fn contains(&self, external_id: &str) -> bool {
        let hash = self.hash(external_id);
        self.find(&self.read(hash), hash, external_id).is_some()
    }

    /// How many documents there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every current document. Don't write to the map inside `f`.
    pub fn for_each(&self, mut f: impl FnMut(&str, DocLocation)) {
        for chunk in &self.chunks {
            for slot in 0..chunk.slot_count() {
                if !chunk.is_current(slot) {
                    continue;
                }
                let (Some(external_id), Some(found)) = (chunk.external_id(slot), chunk.get(slot))
                else {
                    continue;
                };
                let Some(len) = found.len else { continue };
                let location = DocLocation {
                    internal_id: id_of(*chunk.key(), slot),
                    offset: u64::from(found.offset),
                    segment: found.segment,
                    len: len.get(),
                };
                f(external_id, location);
            }
        }
    }

    /// Adds or updates a document. A replaced internal id keeps resolving until `retire`,
    /// because searches that are running may still hold it.
    pub fn insert(&self, external_id: &ExternalId, location: DocLocation) -> Option<DocLocation> {
        let new_id = location.internal_id;
        self.shard_bits
            .store(new_id & !LOCAL_MASK, Ordering::Relaxed);
        let hash = self.hash(&external_id);
        let mut table = self.write(hash);
        let old = self
            .find(&table, hash, &external_id)
            .and_then(|old_id| self.location_of(old_id));
        // the slot goes first: the table must never point at an empty one
        self.set_slot(&external_id, location);
        match table.entry(
            hash,
            |&local| self.matches(local, &external_id),
            |&local| self.rehash(local),
        ) {
            Entry::Occupied(mut entry) => *entry.get_mut() = Self::local_id(new_id),
            Entry::Vacant(entry) => {
                entry.insert(Self::local_id(new_id));
                self.len.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some(old) = old
            && old.internal_id != new_id
            && let Some(mut chunk) = self.chunks.get_mut(&chunk_of(old.internal_id))
        {
            chunk.set_current(slot_of(old.internal_id), false);
        }
        old
    }

    /// Like `insert`, but forgets the replaced internal id at once.
    pub fn replace(&self, external_id: ExternalId, location: DocLocation) {
        let internal_id = location.internal_id;
        if let Some(old) = self.insert(&external_id, location)
            && old.internal_id != internal_id
        {
            self.clear_slot(old.internal_id);
        }
    }

    pub fn remove(&self, external_id: &str) {
        let hash = self.hash(external_id);
        let mut table = self.write(hash);
        let Ok(entry) = table.find_entry(hash, |&local| self.matches(local, external_id)) else {
            return;
        };
        let (local, _) = entry.remove();
        self.len.fetch_sub(1, Ordering::Relaxed);
        self.clear_slot(self.full_id(local));
    }

    /// Forgets replaced internal ids. An id that is still current is never removed.
    pub fn retire(&self, old_ids: &[DocId]) {
        for &old_id in old_ids {
            let replaced = self
                .chunks
                .get(&chunk_of(old_id))
                .is_some_and(|chunk| !chunk.is_current(slot_of(old_id)));
            if replaced {
                self.clear_slot(old_id);
            }
        }
    }

    /// Moves a document to `new_location` if it is still in one of `old_segments`.
    pub fn relocate(
        &self,
        external_id: &str,
        new_location: DocLocation,
        old_segments: &[u32],
    ) -> bool {
        let hash = self.hash(external_id);
        let table = self.read(hash);
        let Some(current) = self
            .find(&table, hash, external_id)
            .and_then(|id| self.location_of(id))
        else {
            return false;
        };
        if current.internal_id != new_location.internal_id
            || !old_segments.contains(&current.segment)
        {
            return false;
        }
        self.set_slot(external_id, new_location);
        true
    }

    pub fn clear(&self) {
        for table in &self.tables {
            table
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
        self.chunks.clear();
        self.len.store(0, Ordering::Relaxed);
    }

    /// `clear`, and give the memory back.
    pub fn release(&self) {
        self.clear();
        for table in &self.tables {
            *table.write().unwrap_or_else(PoisonError::into_inner) = HashTable::new();
        }
        self.chunks.shrink_to_fit();
    }
}

use std::num::NonZeroU32;

/// Internal ids per chunk.
pub(crate) const CHUNK_BITS: u32 = 12;
const CHUNK_SLOTS: usize = 1 << CHUNK_BITS;

/// 16 bytes. A slot with no `len` is empty; a record is never zero bytes long.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Slot {
    pub(crate) offset: u32,
    pub(crate) segment: u32,
    pub(crate) len: Option<NonZeroU32>,
    /// Where the external id starts in `text`.
    id_start: u32,
}

#[derive(Debug)]
pub(crate) struct Chunk {
    slots: Vec<Slot>,
    /// Every external id of the chunk: its length (7 bits a byte), then its bytes.
    text: Vec<u8>,
    /// One bit per slot: is this the current version of its document?
    current: Box<[u64; CHUNK_SLOTS / 64]>,
    used: usize,
}

impl Default for Chunk {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            text: Vec::new(),
            current: Box::new([0; CHUNK_SLOTS / 64]),
            used: 0,
        }
    }
}

pub(crate) const fn chunk_of(internal_id: DocId) -> u64 {
    internal_id >> CHUNK_BITS
}

pub(crate) fn slot_of(internal_id: DocId) -> usize {
    // the mask keeps it below CHUNK_SLOTS
    usize::try_from(internal_id & ((1 << CHUNK_BITS) - 1)).unwrap_or(0)
}

pub(crate) const fn id_of(chunk: u64, slot: usize) -> DocId {
    (chunk << CHUNK_BITS) | slot as u64
}

impl Chunk {
    /// Fills a slot and marks it current. Filling a filled slot changes only the location.
    pub(crate) fn set(
        &mut self,
        slot: usize,
        external_id: &str,
        offset: u32,
        segment: u32,
        len: u32,
    ) {
        if self.slots.len() <= slot {
            self.slots.resize(slot + 1, Slot::default());
        }
        let known = self.get(slot).map(|found| found.id_start);
        let id_start = known.unwrap_or_else(|| {
            let start = u32::try_from(self.text.len()).unwrap_or(u32::MAX);
            let mut rest = external_id.len();
            while rest >= 0x80 {
                self.text.push((rest & 0x7f) as u8 | 0x80);
                rest >>= 7;
            }
            self.text.push(rest as u8);
            self.text.extend_from_slice(external_id.as_bytes());
            self.used += 1;
            start
        });
        if let Some(found) = self.slots.get_mut(slot) {
            *found = Slot {
                offset,
                segment,
                len: NonZeroU32::new(len),
                id_start,
            };
        }
        self.set_current(slot, true);
        // the last slot is filled: hardly anything more will be added
        if slot == CHUNK_SLOTS - 1 {
            self.text.shrink_to_fit();
        }
    }

    pub(crate) fn get(&self, slot: usize) -> Option<Slot> {
        self.slots
            .get(slot)
            .copied()
            .filter(|found| found.len.is_some())
    }

    pub(crate) fn external_id(&self, slot: usize) -> Option<&str> {
        let mut at = self.get(slot)?.id_start as usize;
        let (mut length, mut shift) = (0usize, 0);
        loop {
            let byte = *self.text.get(at)?;
            at += 1;
            length |= usize::from(byte & 0x7f) << shift;
            shift += 7;
            if byte < 0x80 {
                break;
            }
        }
        std::str::from_utf8(self.text.get(at..at + length)?).ok()
    }

    pub(crate) fn is_current(&self, slot: usize) -> bool {
        self.current
            .get(slot / 64)
            .is_some_and(|word| word & (1 << (slot % 64)) != 0)
    }

    pub(crate) fn set_current(&mut self, slot: usize, current: bool) {
        if let Some(word) = self.current.get_mut(slot / 64) {
            let bit = 1 << (slot % 64);
            if current {
                *word |= bit;
            } else {
                *word &= !bit;
            }
        }
    }

    /// Empties a slot. Its external id stays in `text` until the whole chunk is dropped.
    pub(crate) fn clear(&mut self, slot: usize) {
        if self.get(slot).is_some() {
            self.used -= 1;
            self.set_current(slot, false);
            if let Some(found) = self.slots.get_mut(slot) {
                *found = Slot::default();
            }
        }
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.used == 0
    }

    pub(crate) const fn slot_count(&self) -> usize {
        self.slots.len()
    }
}
