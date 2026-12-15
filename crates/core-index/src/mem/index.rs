use crate::analyzer::text_analyzer::AnalyzerSet;
use crate::array_rows::ArrayRowIndex;
use crate::disk::writer::{MergeSource, write_merged_segment};
use crate::document::IndexedDocument;
use crate::document::analyzed::{AnalyzedDocument, AnalyzedField, AnalyzedTarget};
use crate::document::indexed::BoolField;
use crate::fuzzy::{FuzzyExpansion, FuzzyOptions, LevenshteinAutomaton, rank_candidates};
use crate::numeric_values::{NumericBound, NumericPoints, NumericValue};
use crate::posting::cursor::TermCursor;
use crate::posting::{DeleteSet, PostingCursor, PostingList};
use crate::search::{AggregationValues, SearchIndex, SearchNumeric, SearchStats, TermCursorInfo};
use crate::text_values::{TextPoints, TextValues};
use crate::types::{ArrayRowId, DocId, FieldStats, TermKey, XPathId};
use crate::wildcard::{WildcardPattern, capped_union};
use ahash::AHashMap;
use core_timing::timed;
use rayon::slice::ParallelSliceMut;
use roaring::RoaringTreemap;
use std::collections::BTreeMap;
use std::collections::hash_map::Entry;
use std::io;
use std::path::Path;
use std::sync::Arc;
fn len_u32(list: &PostingList) -> u32 {
    u32::try_from(list.len()).unwrap_or(u32::MAX)
}
// Memory inverted index, the core of the index
#[derive(Debug, Clone)]
pub struct MemIndex {
    terms: AHashMap<TermKey, PostingList>,
    doc_lengths: AHashMap<(DocId, XPathId), u32>,
    field_stats: BTreeMap<XPathId, FieldStats>,
    numeric_points: NumericPoints,
    text_points: TextPoints,
    bool_fields: AHashMap<XPathId, BoolField>,
    estimated_bytes: usize,
    min_doc_id: Option<DocId>,
    max_doc_id: Option<DocId>,
    array_row_index: ArrayRowIndex,
}

impl Default for MemIndex {
    fn default() -> Self {
        Self {
            terms: AHashMap::default(),
            doc_lengths: AHashMap::default(),
            field_stats: BTreeMap::new(),
            numeric_points: NumericPoints::default(),
            text_points: TextPoints::default(),
            bool_fields: AHashMap::new(),
            estimated_bytes: 0,
            min_doc_id: None,
            max_doc_id: None,
            array_row_index: ArrayRowIndex::default(),
        }
    }
}
impl MemIndex {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_capacity(expected_docs: usize, expected_terms: usize) -> Self {
        Self {
            terms: AHashMap::with_capacity(expected_terms),
            doc_lengths: AHashMap::with_capacity(expected_docs),
            ..Self::default()
        }
    }

    #[timed(indexing_documents)]
    #[must_use]
    pub fn freeze(self) -> crate::segment::ImmutableSegment {
        let terms: BTreeMap<_, _> = self.terms.into_iter().collect();
        let doc_lengths: BTreeMap<_, _> = self.doc_lengths.into_iter().collect();
        let field_stats = self.field_stats;
        let bool_fields: BTreeMap<_, _> = self.bool_fields.into_iter().collect();

        crate::segment::ImmutableSegment::new(
            terms,
            doc_lengths,
            field_stats,
            self.numeric_points.build(),
            self.text_points.build(),
            bool_fields,
            self.array_row_index,
        )
    }

    #[timed(indexing_documents)]
    pub(crate) fn freeze_shared(
        generations: &[Arc<Self>],
    ) -> io::Result<crate::segment::ImmutableSegment> {
        let mut terms: BTreeMap<TermKey, PostingList> = BTreeMap::new();
        let mut doc_lengths: BTreeMap<(DocId, XPathId), u32> = BTreeMap::new();
        let mut field_stats: BTreeMap<XPathId, FieldStats> = BTreeMap::new();
        let mut numeric_points = NumericPoints::default();
        let mut text_points = TextPoints::default();
        let mut bool_fields: BTreeMap<XPathId, BoolField> = BTreeMap::new();
        let mut array_row_index = ArrayRowIndex::default();

        for generation in generations {
            for (key, list) in &generation.terms {
                match terms.entry(key.clone()) {
                    std::collections::btree_map::Entry::Occupied(mut slot) => {
                        slot.get_mut().append(list.clone());
                    }
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        slot.insert(list.clone());
                    }
                }
            }
            doc_lengths.extend(generation.doc_lengths.iter().map(|(&key, &len)| (key, len)));
            for (&xpath, stats) in &generation.field_stats {
                field_stats.entry(xpath).or_default().add(stats);
            }
            numeric_points.merge(generation.numeric_points.clone());
            for (&xpath, field) in &generation.bool_fields {
                let slot = bool_fields.entry(xpath).or_default();
                slot.true_ids |= &field.true_ids;
                slot.false_ids |= &field.false_ids;
            }
            text_points.merge(generation.text_points.clone());
            array_row_index.merge_from(&generation.array_row_index)?;
        }

        Ok(crate::segment::ImmutableSegment::new(
            terms,
            doc_lengths,
            field_stats,
            numeric_points.build(),
            text_points.build(),
            bool_fields,
            array_row_index,
        ))
    }
    /// Writes generations (oldest first) as one segment. Posting lists are only borrowed.
    #[timed(writing_files)]
    pub(crate) fn write_generations(path: &Path, generations: &[Arc<Self>]) -> io::Result<()> {
        let term_count = generations
            .iter()
            .map(|generation| generation.terms.len())
            .sum();
        let mut entries: Vec<(&TermKey, usize, &PostingList)> = Vec::with_capacity(term_count);
        for (generation_number, generation) in generations.iter().enumerate() {
            entries.extend(
                generation
                    .terms
                    .iter()
                    .map(|(key, postings)| (key, generation_number, postings)),
            );
        }
        // same term: oldest generation first, so document ids ascend
        entries.par_sort_unstable_by(|left, right| left.0.cmp(right.0).then(left.1.cmp(&right.1)));

        let mut doc_lengths: BTreeMap<(DocId, XPathId), u32> = BTreeMap::new();
        let mut numeric_points = NumericPoints::default();
        let mut text_points = TextPoints::default();
        let mut bool_fields: BTreeMap<XPathId, BoolField> = BTreeMap::new();
        let mut array_row_index = ArrayRowIndex::default();
        for generation in generations {
            doc_lengths.extend(
                generation
                    .doc_lengths
                    .iter()
                    .map(|(&key, &length)| (key, length)),
            );
            numeric_points.merge(generation.numeric_points.clone());
            text_points.merge(generation.text_points.clone());
            for (&xpath, field) in &generation.bool_fields {
                let merged_field = bool_fields.entry(xpath).or_default();
                merged_field.true_ids |= &field.true_ids;
                merged_field.false_ids |= &field.false_ids;
            }
            array_row_index.merge_from(&generation.array_row_index)?;
        }

        let terms = entries
            .chunk_by(|left, right| left.0 == right.0)
            .filter_map(|same_term| {
                let &(key, _, _) = same_term.first()?;
                let sources: Vec<MergeSource<'_>> = same_term
                    .iter()
                    .map(|&(_, _, postings)| MergeSource::Memory(postings))
                    .collect();
                Some((key.xpath, key.term.as_str(), sources))
            });

        write_merged_segment(
            path,
            terms,
            &DeleteSet::default(),
            &doc_lengths,
            &numeric_points.build(),
            &text_points.build(),
            &array_row_index,
            &bool_fields,
        )
    }
    //tracks min and max doc id in this segment
    fn track_doc_id(&mut self, doc_id: DocId) {
        self.min_doc_id = Some(self.min_doc_id.map_or(doc_id, |m| m.min(doc_id)));
        self.max_doc_id = Some(self.max_doc_id.map_or(doc_id, |m| m.max(doc_id)));
    }
    #[must_use]
    pub const fn doc_id_range(&self) -> Option<(DocId, DocId)> {
        match (self.min_doc_id, self.max_doc_id) {
            (Some(min), Some(max)) => Some((min, max)),
            _ => None,
        }
    }

    pub fn add_posting_weighted(
        &mut self,
        term: impl Into<String>,
        xpath: XPathId,
        doc_id: DocId,
        positions: &[u32],
        offsets: &[(u32, u32)],
        weight: u16,
    ) {
        self.estimated_bytes += size_of::<DocId>()
            + size_of::<u16>()
            + size_of::<(DocId, u32)>()
            + size_of_val(positions)
            + size_of_val(offsets);

        match self.terms.entry(TermKey::new(term, xpath)) {
            Entry::Occupied(mut slot) => {
                slot.get_mut()
                    .insert_posting(doc_id, positions, offsets, weight);
            }
            Entry::Vacant(slot) => {
                self.estimated_bytes += slot.key().term.len() + size_of::<TermKey>();
                slot.insert(PostingList::new())
                    .insert_posting(doc_id, positions, offsets, weight);
            }
        }
    }
    #[must_use]
    pub fn lookup(&self, term: &str, xpath: XPathId) -> Option<&PostingList> {
        self.terms.get(&TermKey::new(term, xpath))
    }
    #[must_use]
    pub fn term_count(&self) -> usize {
        self.terms.len()
    }
    #[must_use]
    pub const fn estimated_size_bytes(&self) -> usize {
        self.estimated_bytes
    }

    #[timed(indexing_documents)]
    pub fn add_indexed_document(&mut self, analyzers: &AnalyzerSet, document: &IndexedDocument) {
        self.add_analyzed_document(document.analyze(analyzers));
    }

    /// Inserts an already analyzed document. Only index writes happen here.
    #[timed(indexing_documents)]
    pub fn add_analyzed_document(&mut self, document: AnalyzedDocument) {
        self.track_doc_id(document.doc_id);
        self.apply_target(document.doc_id, document.main);

        for row in document.array_rows {
            self.array_row_index.push_row(
                row.array_row_id,
                row.array_xpath,
                document.doc_id,
                row.parent,
                row.element_index,
            );
            self.apply_target(row.array_row_id.raw(), row.target);
        }
    }

    fn apply_target(&mut self, target_id: DocId, target: AnalyzedTarget) {
        for field in target.fields {
            self.apply_field(target_id, field);
        }
        for point in target.numeric_points {
            self.numeric_points
                .insert(point.xpath, point.value, target_id);
        }
        for point in target.text_points {
            self.estimated_bytes +=
                self.text_points
                    .insert(point.xpath, point.normalized_value, target_id);
        }
        for point in target.bool_points {
            let slot = self.bool_fields.entry(point.xpath).or_default();
            if point.value {
                slot.true_ids.insert(target_id);
            } else {
                slot.false_ids.insert(target_id);
            }
        }
    }

    fn apply_field(&mut self, doc_id: DocId, field: AnalyzedField) {
        let old = self
            .doc_lengths
            .insert((doc_id, field.xpath), field.doc_len);

        let stats = self.field_stats.entry(field.xpath).or_default();
        if let Some(old_len) = old {
            stats.total_doc_len =
                stats.total_doc_len - u64::from(old_len) + u64::from(field.doc_len);
        } else {
            stats.doc_count += 1;
            stats.total_doc_len += u64::from(field.doc_len);
        }

        for term in field.terms {
            self.add_posting_weighted(
                term.term,
                field.xpath,
                doc_id,
                &term.positions,
                &term.offsets,
                term.weight,
            );
        }
    }
    #[must_use]
    pub fn lookup_or_empty(&self, term: &str, xpath: XPathId) -> PostingList {
        self.lookup(term, xpath).cloned().unwrap_or_default()
    }

    #[timed(search)]
    #[must_use]
    pub fn lookup_prefix(&self, prefix: &str, xpath: XPathId) -> PostingList {
        let matches: Vec<(&str, &PostingList)> = self
            .terms
            .iter()
            .filter(|(key, _)| key.xpath == xpath && key.term.starts_with(prefix))
            .map(|(key, postings)| (key.term.as_str(), postings))
            .collect();
        capped_union(matches)
    }

    #[timed(search)]
    #[must_use]
    pub fn lookup_wildcard(&self, pattern: &WildcardPattern, xpath: XPathId) -> PostingList {
        if pattern.is_prefix_only() {
            return self.lookup_prefix(pattern.prefix(), xpath);
        }
        let matches: Vec<(&str, &PostingList)> = self
            .terms
            .iter()
            .filter(|(key, _)| key.xpath == xpath && pattern.matches(&key.term))
            .map(|(key, postings)| (key.term.as_str(), postings))
            .collect();
        capped_union(matches)
    }

    //TEST

    #[timed(indexing_documents)]
    pub fn merge_from(&mut self, newer: Self) -> io::Result<()> {
        // Capture this before we start moving fields out of `newer`.
        let newer_doc_range = newer.doc_id_range();

        let mut duplicate_key_bytes = 0usize;
        for (key, list) in newer.terms {
            match self.terms.entry(key) {
                Entry::Occupied(mut slot) => {
                    duplicate_key_bytes += slot.key().term.len() + size_of::<TermKey>();
                    slot.get_mut().append(list);
                }
                Entry::Vacant(slot) => {
                    slot.insert(list);
                }
            }
        }
        self.doc_lengths.extend(newer.doc_lengths);
        for (xpath, stats) in newer.field_stats {
            self.field_stats.entry(xpath).or_default().add(&stats);
        }
        self.numeric_points.merge(newer.numeric_points);
        self.text_points.merge(newer.text_points);
        for (xpath, field) in newer.bool_fields {
            match self.bool_fields.entry(xpath) {
                Entry::Vacant(entry) => {
                    // Key doesn't exist yet: move the entire field in directly!
                    entry.insert(field);
                }
                Entry::Occupied(mut entry) => {
                    // Key already exists: perform the in-place union
                    let slot = entry.get_mut();
                    slot.true_ids |= &field.true_ids;
                    slot.false_ids |= &field.false_ids;
                }
            }
        }
        self.array_row_index.merge_from(&newer.array_row_index)?;
        self.estimated_bytes += newer.estimated_bytes.saturating_sub(duplicate_key_bytes);

        if let Some((min, max)) = newer_doc_range {
            self.track_doc_id(min);
            self.track_doc_id(max);
        }

        Ok(())
    }
    fn for_each_array_row(&self, visit: &mut dyn FnMut(DocId, XPathId)) {
        for (&document, &array_xpath) in self
            .array_row_index
            .row_to_doc()
            .iter()
            .zip(self.array_row_index.array_xpath())
        {
            visit(document, array_xpath);
        }
    }
}
impl SearchIndex for MemIndex {
    fn lookup(&self, term: &str, xpath: XPathId) -> PostingList {
        self.lookup_or_empty(term, xpath)
    }

    fn resolve_array_rows(&self, rows: &RoaringTreemap) -> RoaringTreemap {
        rows.iter()
            .filter_map(|raw| self.array_row_index.doc_of(ArrayRowId::from_raw(raw)))
            .collect()
    }

    fn parent_of_row(&self, row: ArrayRowId) -> Option<ArrayRowId> {
        self.array_row_index.parent_of(row)
    }

    fn element_index_of_row(&self, row: ArrayRowId) -> Option<u32> {
        self.array_row_index.element_index_of(row)
    }

    fn doc_of_row(&self, row: ArrayRowId) -> Option<DocId> {
        self.array_row_index.doc_of(row)
    }

    fn union_bool_ids(&self, xpath: XPathId, value: bool, out: &mut RoaringTreemap) {
        if let Some(field) = self.bool_fields.get(&xpath) {
            *out |= if value {
                &field.true_ids
            } else {
                &field.false_ids
            };
        }
    }

    fn bool_value(&self, xpath: XPathId, doc_id: DocId) -> Option<bool> {
        let f = self.bool_fields.get(&xpath)?;
        if f.true_ids.contains(doc_id) {
            Some(true)
        } else if f.false_ids.contains(doc_id) {
            Some(false)
        } else {
            None
        }
    }

    fn terms(&self, xpath: XPathId) -> Vec<String> {
        self.terms
            .keys()
            .filter(|k| k.xpath == xpath)
            .map(|k| k.term.clone())
            .collect()
    }

    fn fuzzy_expansions(
        &self,
        term: &str,
        xpath: XPathId,
        opts: FuzzyOptions,
    ) -> Vec<FuzzyExpansion> {
        let aut = LevenshteinAutomaton::new(&[], term, opts.max_edits, opts.prefix_length);
        let mut candidates: Vec<(String, u8, u32)> = Vec::new();
        for (key, list) in &self.terms {
            if key.xpath != xpath || list.is_empty() {
                continue;
            }
            let Some(edits) = aut.distance_to(&key.term) else {
                continue;
            };
            let doc_freq = self.doc_freq(&key.term, xpath);
            if doc_freq > 0 {
                candidates.push((key.term.clone(), edits, doc_freq));
            }
        }
        rank_candidates(candidates)
    }

    fn doc_freq(&self, term: &str, xpath: XPathId) -> u32 {
        self.terms
            .get(&TermKey::new(term, xpath))
            .map_or(0, len_u32)
    }
    fn lookup_prefix(&self, prefix: &str, xpath: XPathId) -> PostingList {
        self.lookup_prefix(prefix, xpath)
    }
    fn prefix_terms(&self, prefix: &str, xpath: XPathId) -> Vec<(String, u32)> {
        self.terms
            .iter()
            .filter(|(key, list)| {
                key.xpath == xpath && !list.is_empty() && key.term.starts_with(prefix)
            })
            .map(|(key, list)| (key.term.clone(), len_u32(list)))
            .collect()
    }
    fn lookup_wildcard(&self, pattern: &WildcardPattern, xpath: XPathId) -> PostingList {
        self.lookup_wildcard(pattern, xpath)
    }
    fn term_cursor(&self, term: &str, xpath: XPathId) -> Option<TermCursorInfo<'_>> {
        // the inherent lookup borrows the list; the trait one would clone it
        let list = Self::lookup(self, term, xpath)?;
        if list.is_empty() {
            return None;
        }
        Some(TermCursorInfo {
            cursor: TermCursor::Slice(PostingCursor::new(list)),
            doc_freq: u32::try_from(list.len()).unwrap_or(u32::MAX),
            max_weight: list.max_weight(),
        })
    }
}

impl SearchNumeric for MemIndex {
    fn numeric_range(
        &self,
        xpath: XPathId,
        lo: Option<NumericBound>,
        hi: Option<NumericBound>,
        out: &mut RoaringTreemap,
    ) {
        self.numeric_points.range(xpath, lo, hi, out);
    }

    fn numeric_top(
        &self,
        xpath: XPathId,
        k: usize,
        descending: bool,
    ) -> Vec<(DocId, NumericValue)> {
        self.numeric_points.top(xpath, k, descending)
    }

    fn numeric_value(&self, xpath: XPathId, doc_id: DocId) -> Option<NumericValue> {
        self.numeric_points.get(xpath, doc_id)
    }

    fn numeric_bounds(&self, xpath: XPathId) -> (Option<NumericValue>, Option<NumericValue>) {
        self.numeric_points.bounds(xpath)
    }
    fn numeric_entries(&self, xpath: XPathId, f: &mut dyn FnMut(DocId, NumericValue)) {
        self.numeric_points.for_each(xpath, f);
    }
}

impl SearchStats for MemIndex {
    fn doc_len(&self, doc_id: DocId, xpath: XPathId) -> Option<u32> {
        self.doc_lengths.get(&(doc_id, xpath)).copied()
    }

    fn doc_count(&self, xpath: XPathId) -> u64 {
        self.field_stats.get(&xpath).map_or(0, |s| s.doc_count)
    }

    fn total_doc_len(&self, xpath: XPathId) -> u64 {
        self.field_stats.get(&xpath).map_or(0, |s| s.total_doc_len)
    }
    fn doc_range(&self) -> Option<(DocId, DocId)> {
        self.doc_id_range()
    }
}

impl AggregationValues for MemIndex {
    fn text_values(&self, xpath: XPathId) -> Option<&dyn TextValues> {
        self.text_points
            .field(xpath)
            .map(|field| field as &dyn TextValues)
    }
    fn for_each_array_row(&self, visit: &mut dyn FnMut(DocId, XPathId)) {
        for (&document, &array_xpath) in self
            .array_row_index
            .row_to_doc()
            .iter()
            .zip(self.array_row_index.array_xpath())
        {
            visit(document, array_xpath);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::writer::write_segment;
    use crate::types::ARRAY_ROW_FLAG;

    /// Documents `first..end` with text, numbers, exact text, booleans and one array row each.
    fn generation(first: DocId, end: DocId) -> Arc<MemIndex> {
        let mut index = MemIndex::new();
        for document in first..end {
            index.track_doc_id(document);
            index.doc_lengths.insert((document, 1), 2);
            let stats = index.field_stats.entry(1).or_default();
            stats.doc_count += 1;
            stats.total_doc_len += 2;
            index.add_posting_weighted("shared", 1, document, &[0], &[(0, 6)], 5);
            index.add_posting_weighted(format!("only{document}"), 1, document, &[1], &[], 7);
            let value = NumericValue::Int(i64::from(document % 7 == 0));
            index.numeric_points.insert(2, value, document);
            index.estimated_bytes +=
                index
                    .text_points
                    .insert(3, format!("value{}", document % 5).into(), document);
            let field = index.bool_fields.entry(4).or_default();
            if document % 2 == 0 {
                field.true_ids.insert(document);
            } else {
                field.false_ids.insert(document);
            }
            let row = ArrayRowId::from_raw(ARRAY_ROW_FLAG | document);
            index.array_row_index.push_row(row, 5, document, None, 0);
            index.add_posting_weighted("shared", 6, row.raw(), &[0], &[], 1);
        }
        Arc::new(index)
    }

    #[test]
    fn write_generations_matches_the_frozen_segment() -> io::Result<()> {
        let folder = std::env::temp_dir().join(format!("write-generations-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        // more than one 128-document block, and uneven generations
        let generations = [
            generation(1, 200),
            generation(200, 203),
            generation(203, 500),
        ];

        let frozen_path = folder.join("frozen.seg");
        write_segment(&frozen_path, &MemIndex::freeze_shared(&generations)?)?;
        let direct_path = folder.join("direct.seg");
        MemIndex::write_generations(&direct_path, &generations)?;

        let same = std::fs::read(&frozen_path)? == std::fs::read(&direct_path)?;
        std::fs::remove_dir_all(&folder)?;
        assert!(same, "both ways must write the same bytes");
        Ok(())
    }
}
