use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, btree_map},
};

use ahash::AHashMap;

use crate::{
    document_values::DocValues,
    numeric_column::{Column, SlotMap},
    posting::DeleteSet,
    types::{DocId, XPathId},
};

#[derive(Debug, Clone, Default)]
pub struct TextPointsOfField {
    number_of_value: AHashMap<Box<str>, u32>,
    value_of_number: Vec<Box<str>>, // insertion order, not sorted
    points: Vec<(DocId, u32)>,      // document order, like NumericPoints
}
impl TextPointsOfField {
    fn number_for(&mut self, normalized_value: Box<str>) -> u32 {
        if let Some(&existing_number) = self.number_of_value.get(&*normalized_value) {
            return existing_number;
        }
        let new_number = u32::try_from(self.value_of_number.len()).unwrap_or(u32::MAX);
        self.value_of_number.push(normalized_value.clone());
        self.number_of_value.insert(normalized_value, new_number);
        new_number
    }
}

#[derive(Debug, Clone, Default)]
pub struct TextPoints {
    fields: BTreeMap<XPathId, TextPointsOfField>,
}

impl TextPoints {
    #[must_use]
    pub fn build(self) -> TextFields {
        TextFields {
            fields: self
                .fields
                .into_iter()
                .filter(|(_, points_of_field)| !points_of_field.points.is_empty())
                .map(|(xpath, points_of_field)| (xpath, TextField::build(points_of_field)))
                .collect(),
        }
    }
    pub fn insert(&mut self, xpath: XPathId, normalized_value: Box<str>, doc_id: DocId) -> usize {
        let field = self.fields.entry(xpath).or_default();
        let values_before = field.value_of_number.len();
        let value_length = normalized_value.len();
        let value_number = field.number_for(normalized_value);
        // same ordering rule as NumericPoints::insert
        match field.points.last() {
            Some(&(last_doc_id, _)) if last_doc_id > doc_id => {
                let position = field
                    .points
                    .partition_point(|&(existing, _)| existing <= doc_id);
                field.points.insert(position, (doc_id, value_number));
            }
            _ => field.points.push((doc_id, value_number)),
        }

        let mut added_bytes = size_of::<(DocId, u32)>();
        if field.value_of_number.len() > values_before {
            // the value is stored twice (map key + list), plus the map entry
            added_bytes += 2 * value_length + size_of::<(Box<str>, u32)>() + size_of::<Box<str>>();
        }
        added_bytes
    }

    /// Adds a newer memtable's points: its numbers are translated through this one's values.
    pub fn merge(&mut self, newer: Self) {
        for (xpath, newer_field) in newer.fields {
            let field = match self.fields.entry(xpath) {
                btree_map::Entry::Vacant(vacant_entry) => {
                    vacant_entry.insert(newer_field);
                    continue;
                }
                btree_map::Entry::Occupied(occupied_entry) => occupied_entry.into_mut(),
            };
            let translated_numbers: Vec<u32> = newer_field
                .value_of_number
                .into_iter()
                .map(|newer_value| field.number_for(newer_value))
                .collect();
            field.points.extend(
                newer_field
                    .points
                    .into_iter()
                    .map(|(doc_id, newer_number)| {
                        (doc_id, translated_numbers[newer_number as usize])
                    }),
            );
        }
    }
}
/// Distinct values in ascending order, as one block of text: value `i` ends at `ends[i]` and
/// starts where the one before it ends. Read in place from the file for a disk segment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextDictionary {
    ends: Column<u64>,
    text: Column<u8>,
}

impl TextDictionary {
    /// Checks everything `get` relies on, so a corrupt file fails when it is opened.
    pub(crate) fn from_columns(ends: Column<u64>, text: Column<u8>) -> Result<Self, &'static str> {
        let dictionary = Self { ends, text };
        let mut previous: Option<&str> = None;
        for position in 0..dictionary.len() {
            let value = dictionary.get(position).ok_or("corrupt text dictionary")?;
            if previous.is_some_and(|previous| previous >= value) {
                return Err("text field: dictionary is not sorted and distinct");
            }
            previous = Some(value);
        }
        Ok(dictionary)
    }

    fn from_values<'a>(values: impl Iterator<Item = &'a str>) -> Self {
        let mut ends = Vec::new();
        let mut text = Vec::new();
        for value in values {
            text.extend_from_slice(value.as_bytes());
            ends.push(text.len() as u64);
        }
        Self {
            ends: Column::owned(ends),
            text: Column::owned(text),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn get(&self, position: usize) -> Option<&str> {
        let ends = self.ends.as_slice();
        let end = usize::try_from(*ends.get(position)?).ok()?;
        let start = match position.checked_sub(1) {
            Some(before) => usize::try_from(*ends.get(before)?).ok()?,
            None => 0,
        };
        std::str::from_utf8(self.text.as_slice().get(start..end)?).ok()
    }

    pub(crate) fn ends(&self) -> &[u64] {
        self.ends.as_slice()
    }

    pub(crate) fn text(&self) -> &[u8] {
        self.text.as_slice()
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextField {
    slot_map: SlotMap,
    /// distinct normalized values, ascending; a value's position is its number
    dictionary: TextDictionary,
    /// slot → value numbers, ascending and deduplicated per slot
    doc_values: DocValues,
}

impl TextField {
    /// From a memtable field: numbers in first-seen order become sorted positions.
    #[must_use]
    pub fn build(points_of_field: TextPointsOfField) -> Self {
        let TextPointsOfField {
            value_of_number,
            points,
            ..
        } = points_of_field;

        // sorted position of every first-seen number
        let mut numbers_in_value_order: Vec<u32> =
            (0..u32::try_from(value_of_number.len()).unwrap_or(u32::MAX)).collect();
        numbers_in_value_order.sort_unstable_by(|&left, &right| {
            value_of_number[left as usize].cmp(&value_of_number[right as usize])
        });
        let mut sorted_number_of_number = vec![0u32; value_of_number.len()];
        for (sorted_number, &first_seen_number) in numbers_in_value_order.iter().enumerate() {
            sorted_number_of_number[first_seen_number as usize] =
                u32::try_from(sorted_number).unwrap_or(u32::MAX);
        }
        let dictionary = TextDictionary::from_values(
            numbers_in_value_order
                .iter()
                .map(|&first_seen_number| &*value_of_number[first_seen_number as usize]),
        );
        let slot_map = SlotMap::covering_every_id(points.iter().map(|&(doc_id, _)| doc_id));
        let mut points_by_slot: Vec<(u64, u64)> = points
            .into_iter()
            .filter_map(|(doc_id, first_seen_number)| {
                let slot = slot_map.slot_of(doc_id)?;
                Some((
                    slot,
                    u64::from(sorted_number_of_number[first_seen_number as usize]),
                ))
            })
            .collect();
        // a document with ["paid","paid"] counts once per group: drop repeats here, once,
        // instead of in every aggregation
        points_by_slot.sort_unstable();
        points_by_slot.dedup();

        let doc_values = DocValues::build(&points_by_slot, slot_map.slot_count());
        Self {
            slot_map,
            dictionary,
            doc_values,
        }
    }

    /// From parts read from disk.
    #[must_use]
    pub const fn from_parts(
        slot_map: SlotMap,
        dictionary: TextDictionary,
        doc_values: DocValues,
    ) -> Self {
        Self {
            slot_map,
            dictionary,
            doc_values,
        }
    }

    #[must_use]
    pub const fn slot_map(&self) -> &SlotMap {
        &self.slot_map
    }
    #[must_use]
    #[must_use]
    pub const fn dictionary(&self) -> &TextDictionary {
        &self.dictionary
    }
    #[must_use]
    pub const fn doc_values(&self) -> &DocValues {
        &self.doc_values
    }

    #[must_use]
    pub fn value_of(&self, value_number: u32) -> Option<&str> {
        self.dictionary.get(value_number as usize)
    }

    pub const fn doc_id_bounds(&self) -> Option<(DocId, DocId)> {
        self.slot_map.doc_id_bounds()
    }
    /// Every (document or array row, value number) in id order. Aggregations read this.
    pub fn for_each_number(&self, visit: &mut dyn FnMut(DocId, u32)) {
        for (slot, value_number) in self.doc_values.iter_entries() {
            visit(
                self.slot_map.id_of(slot),
                u32::try_from(value_number).unwrap_or(u32::MAX),
            );
        }
    }
    fn from_sorted_dictionary(dictionary: TextDictionary, points: Vec<(DocId, u32)>) -> Self {
        let slot_map = SlotMap::covering_every_id(points.iter().map(|&(doc_id, _)| doc_id));
        let mut points_by_slot: Vec<(u64, u64)> = points
            .into_iter()
            .filter_map(|(doc_id, value_number)| {
                slot_map
                    .slot_of(doc_id)
                    .map(|slot| (slot, u64::from(value_number)))
            })
            .collect();
        points_by_slot.sort_unstable();
        points_by_slot.dedup();
        let doc_values = DocValues::build(&points_by_slot, slot_map.slot_count());
        Self {
            slot_map,
            dictionary,
            doc_values,
        }
    }
    pub fn merge(sources: &[&Self], deleted: &DeleteSet) -> Self {
        let mut merged_dictionary: Vec<&str> = Vec::new();
        let mut merged_number_by_source: Vec<Vec<u32>> = sources
            .iter()
            .map(|source| vec![0; source.dictionary.len()])
            .collect();
        let mut heap: BinaryHeap<Reverse<(&str, usize, usize)>> = sources
            .iter()
            .enumerate()
            .filter_map(|(source_index, source)| {
                source
                    .dictionary
                    .get(0)
                    .map(|value| Reverse((value, source_index, 0)))
            })
            .collect();
        while let Some(Reverse((value, source_index, position))) = heap.pop() {
            if merged_dictionary.last() != Some(&value) {
                merged_dictionary.push(value);
            }
            merged_number_by_source[source_index][position] =
                u32::try_from(merged_dictionary.len() - 1).unwrap_or(u32::MAX);
            if let Some(next_value) = sources[source_index].dictionary.get(position + 1) {
                heap.push(Reverse((next_value, source_index, position + 1)));
            }
        }

        // 2. points as numbers, deleted ids skipped
        let point_capacity = sources.iter().map(|source| source.doc_values.len()).sum();
        let mut merged_points: Vec<(DocId, u32)> = Vec::with_capacity(point_capacity);
        for (source, merged_number_of) in sources.iter().zip(&merged_number_by_source) {
            source.for_each_number(&mut |doc_id, source_number| {
                if !deleted.contains(doc_id) {
                    merged_points.push((doc_id, merged_number_of[source_number as usize]));
                }
            });
        }

        // 3. drop values only deleted documents held
        let mut is_used = vec![false; merged_dictionary.len()];
        for &(_, merged_number) in &merged_points {
            is_used[merged_number as usize] = true;
        }
        if is_used.iter().all(|&used| used) {
            return Self::from_sorted_dictionary(
                TextDictionary::from_values(merged_dictionary.into_iter()),
                merged_points,
            );
        }
        let mut compacted_number_of = vec![0u32; merged_dictionary.len()];
        let mut compacted_dictionary = Vec::with_capacity(merged_dictionary.len());
        for (merged_number, value) in merged_dictionary.into_iter().enumerate() {
            if is_used[merged_number] {
                compacted_number_of[merged_number] =
                    u32::try_from(compacted_dictionary.len()).unwrap_or(u32::MAX);
                compacted_dictionary.push(value);
            }
        }
        for point in &mut merged_points {
            point.1 = compacted_number_of[point.1 as usize];
        }
        Self::from_sorted_dictionary(
            TextDictionary::from_values(compacted_dictionary.into_iter()),
            merged_points,
        )
    }
}

/// Every `$exact` text field of a segment, per xpath.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextFields {
    fields: BTreeMap<XPathId, TextField>,
}

impl TextFields {
    #[must_use]
    pub fn field(&self, xpath: XPathId) -> Option<&TextField> {
        self.fields.get(&xpath)
    }

    pub fn insert_field(&mut self, xpath: XPathId, field: TextField) {
        self.fields.insert(xpath, field);
    }

    pub fn iter(&self) -> impl Iterator<Item = (XPathId, &TextField)> + '_ {
        self.fields.iter().map(|(&xpath, field)| (xpath, field))
    }
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// One part's text values for one field: a dictionary and (id, number) points.
/// Numbers are local to the part; the dictionary may be unsorted (memtable).
pub trait TextValues {
    /// Number of dictionary entries; every point's number is below this.
    fn value_count(&self) -> usize;
    fn value_of(&self, value_number: u32) -> Option<&str>;
    /// Every (document or array row id, value number), ascending by id.
    fn for_each_number(&self, visit: &mut dyn FnMut(DocId, u32));
}

impl TextValues for TextField {
    fn value_count(&self) -> usize {
        self.dictionary.len()
    }
    fn value_of(&self, value_number: u32) -> Option<&str> {
        Self::value_of(self, value_number)
    }
    fn for_each_number(&self, visit: &mut dyn FnMut(DocId, u32)) {
        Self::for_each_number(self, visit);
    }
}

impl TextValues for TextPointsOfField {
    fn value_count(&self) -> usize {
        self.value_of_number.len()
    }
    fn value_of(&self, value_number: u32) -> Option<&str> {
        self.value_of_number
            .get(value_number as usize)
            .map(|value| &**value)
    }
    fn for_each_number(&self, visit: &mut dyn FnMut(DocId, u32)) {
        for &(doc_id, value_number) in &self.points {
            visit(doc_id, value_number);
        }
    }
}

impl TextPoints {
    #[must_use]
    pub fn field(&self, xpath: XPathId) -> Option<&TextPointsOfField> {
        self.fields.get(&xpath)
    }
}
