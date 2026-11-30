use std::{io, sync::Arc};
use ahash::{HashMap, HashMapExt};
use core_index::document::{IndexPolicy, policy::ExactMode};
use core_protocol::errors::FailReason;
use core_storage::{binary_store::read_document_at_path, search_database::DocumentInput};
use simd_json::{OwnedValue, prelude::*};
use crate::shared_state::SharedShardState;

#[derive(Clone)]
pub enum TargetChange { Keep, Set(Option<(i64, String)>) }

struct Field { name: String, mode: ExactMode, owner_of: HashMap<i64, String>, key_of: HashMap<String, i64> }
impl Field {
    fn change(&self, text: Option<&str>) -> TargetChange {
        TargetChange::Set(text.and_then(|t| self.mode.link_key(t).map(|k| (k, t.to_owned()))))
    }
}
pub struct LinkTargets { fields: Vec<Field> }

impl LinkTargets {
    pub fn new(policy: &IndexPolicy) -> Self {
        Self { fields: policy.link_targets().into_iter().filter_map(|f| Some(Field {
            name: f.name.clone(), mode: f.link_key?, owner_of: HashMap::new(), key_of: HashMap::new(),
        })).collect() }
    }

    /// Reads every stored document of one shard.
    pub fn load_shard(&mut self, shared: &SharedShardState) -> io::Result<()> {
        let dir = shared.root.join("documents");
        let all: Vec<_> = shared.locations.iter().map(|e| (Arc::clone(e.key()), *e.value())).collect();
        for (id, loc) in all {
            let Ok(doc) = read_document_at_path(&dir, loc.segment, loc.offset) else { continue };
            let mut src = doc.source.to_vec();
            let Ok(value) = simd_json::to_owned_value(&mut src) else { continue };
            for f in &mut self.fields {
                if let Some(key) = value.get(f.name.as_str()).and_then(ValueAsScalar::as_str).and_then(|t| f.mode.link_key(t)) {
                    f.owner_of.entry(key).or_insert_with(|| id.to_string());
                    f.key_of.insert(id.to_string(), key);
                }
            }
        }
        Ok(())
    }

    pub fn changes_for_input(&self, input: &DocumentInput) -> Vec<TargetChange> {
        self.fields.iter().map(|f| f.change(
            input.parsed.leaves.iter().find(|l| l.path == f.name).and_then(|l| l.data.as_str()),
        )).collect()
    }
    pub fn changes_for_patch(&self, patch: &OwnedValue) -> Vec<TargetChange> {
        self.fields.iter().map(|f| match patch.as_object() {
            None => TargetChange::Set(None),
            Some(o) => o.get(f.name.as_str()).map_or(TargetChange::Keep, |v| f.change(v.as_str())),
        }).collect()
    }
    pub fn changes_for_delete(&self) -> Vec<TargetChange> {
        vec![TargetChange::Set(None); self.fields.len()]
    }

    /// Checks a batch in order, as if each accepted item were already written.
    pub fn check<'a>(&self, items: impl IntoIterator<Item = (&'a str, &'a [TargetChange])>) -> Vec<Option<FailReason>> {
        let mut owner_now: HashMap<(usize, i64), Option<&str>> = HashMap::new();
        let mut key_now: HashMap<(usize, &str), Option<i64>> = HashMap::new();
        let mut out = Vec::new();
        for (id, changes) in items {
            let conflict = self.fields.iter().zip(changes).enumerate().find_map(|(i, (f, c))| {
                let TargetChange::Set(Some((key, raw))) = c else { return None };
                let owner = owner_now.get(&(i, *key)).copied()
                    .unwrap_or_else(|| f.owner_of.get(key).map(String::as_str));
                owner.filter(|o| *o != id)
                    .map(|_| FailReason::DuplicateLinkTarget { field: f.name.clone(), value: raw.clone() })
            });
            if conflict.is_none() {
                for (i, (f, c)) in self.fields.iter().zip(changes).enumerate() {
                    let TargetChange::Set(new) = c else { continue };
                    let old = key_now.get(&(i, id)).copied().unwrap_or_else(|| f.key_of.get(id).copied());
                    if let Some(old) = old { owner_now.insert((i, old), None); }
                    let new = new.as_ref().map(|(k, _)| *k);
                    if let Some(k) = new { owner_now.insert((i, k), Some(id)); }
                    key_now.insert((i, id), new);
                }
            }
            out.push(conflict);
        }
        out
    }

    pub fn commit(&mut self, id: &str, changes: &[TargetChange]) {
        for (f, c) in self.fields.iter_mut().zip(changes) {
            let TargetChange::Set(new) = c else { continue };
            if let Some(old) = f.key_of.remove(id)
                && f.owner_of.get(&old).is_some_and(|o| o == id)
            {
                f.owner_of.remove(&old);
            }
            if let Some((k, _)) = new {
                f.owner_of.insert(*k, id.to_owned());
                f.key_of.insert(id.to_owned(), *k);
            }
        }
    }
}