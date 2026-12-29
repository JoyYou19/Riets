use std::sync::{Arc, Mutex, PoisonError};

use ahash::{HashMap, HashMapExt};
use arc_swap::ArcSwap;
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::{
    array_rows::RowTable,
    fuzzy::{FuzzyExpansion, FuzzyOptions},
    mem::MemIndex,
    numeric_values::{NumericBound, NumericValue},
    posting::{
        DeleteSet, PostingCursor, PostingList,
        cursor::{TermCursor, UnionCursor},
        ops::union_many,
    },
    search::{SearchIndex, SearchNumeric, SearchReader, SearchStats, TermCursorInfo},
    text_values::TextValues,
    types::{ARRAY_ROW_FLAG, ArrayRowId, DocId, XPathId},
    vector::{SegmentVectors, VectorFilter, VectorHit, search_segments},
    wildcard::WildcardPattern,
};

/// Per field, how many deleted documents have it and their total length.
pub type DeletedTotals = Arc<Mutex<HashMap<XPathId, (u64, u64)>>>;

#[derive(Default, Clone)]
pub struct IndexSnapshot {
    mem: Arc<MemIndex>,
    segments: Arc<[Arc<dyn SearchReader + Send + Sync>]>,
    deleted: Arc<DeleteSet>,
    /// Per field, how many deleted documents have it and their total length. Worked out on the
    /// first query that asks; a delete publishes a new snapshot, which starts empty.
    deleted_totals: DeletedTotals,

    #[allow(
        clippy::rc_buffer,
        reason = "shared with LsmIndex, which mutates it via Arc::make_mut"
    )]
    vectors: Arc<Vec<SegmentVectors>>,
}

impl SearchIndex for IndexSnapshot {
    fn lookup(&self, term: &str, xpath: XPathId) -> PostingList {
        Self::lookup(self, term, xpath)
    }
    fn term_cursor(&self, term: &str, xpath: XPathId) -> Option<TermCursorInfo<'_>> {
        Self::term_cursor(self, term, xpath)
    }

    fn lookup_prefix(&self, prefix: &str, xpath: XPathId) -> PostingList {
        Self::lookup_prefix(self, prefix, xpath)
    }

    fn terms(&self, xpath: XPathId) -> Vec<String> {
        let mut out: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        out.extend(self.mem.terms(xpath));
        for seg in self.segments.iter() {
            out.extend(seg.terms(xpath));
        }
        out.into_iter().collect()
    }

    fn prefix_terms(&self, prefix: &str, xpath: XPathId) -> Vec<(String, u32)> {
        let mut freq: HashMap<String, u32> = HashMap::new();
        for (term, df) in self.mem.prefix_terms(prefix, xpath).into_iter().chain(
            self.segments
                .iter()
                .flat_map(|s| s.prefix_terms(prefix, xpath)),
        ) {
            *freq.entry(term).or_default() += df;
        }
        freq.into_iter().collect()
    }

    fn element_index_of_row(&self, row: ArrayRowId) -> Option<u32> {
        if let Some(e) = self.mem.element_index_of_row(row) {
            return Some(e);
        }
        self.segments
            .iter()
            .find_map(|seg| seg.element_index_of_row(row))
    }

    fn is_deleted(&self, doc_id: DocId) -> bool {
        self.deleted.is_deleted(doc_id)
    }

    fn resolve_array_rows(&self, rows: &RoaringTreemap) -> RoaringTreemap {
        let mut out = self.mem.resolve_array_rows(rows);
        for seg in self.segments.iter() {
            out |= seg.resolve_array_rows(rows);
        }
        self.deleted.remove_from(&mut out);
        out
    }
    fn row_tables(&self) -> Vec<RowTable<'_>> {
        let mut tables = self.mem.row_tables();
        for segment in self.segments.iter() {
            tables.extend(segment.row_tables());
        }
        tables
    }

    fn parent_of_row(&self, row: ArrayRowId) -> Option<ArrayRowId> {
        if let Some(p) = self.mem.parent_of_row(row) {
            return Some(p);
        }
        self.segments.iter().find_map(|seg| seg.parent_of_row(row))
    }

    fn doc_of_row(&self, row: ArrayRowId) -> Option<DocId> {
        if let Some(d) = self.mem.doc_of_row(row) {
            return Some(d);
        }
        self.segments.iter().find_map(|seg| seg.doc_of_row(row))
    }

    fn union_bool_ids(&self, xpath: XPathId, value: bool, out: &mut RoaringTreemap) {
        self.mem.union_bool_ids(xpath, value, out);
        for seg in self.segments.iter() {
            seg.union_bool_ids(xpath, value, out);
        }
        self.deleted.remove_from(out);
    }

    fn bool_value(&self, xpath: XPathId, doc_id: DocId) -> Option<bool> {
        if self.deleted.contains(doc_id) {
            return None;
        }
        if let Some(value) = self.mem.bool_value(xpath, doc_id) {
            return Some(value);
        }
        self.segments
            .iter()
            .find_map(|seg| seg.bool_value(xpath, doc_id))
    }

    fn lookup_wildcard(&self, pattern: &WildcardPattern, xpath: XPathId) -> PostingList {
        Self::lookup_wildcard(self, pattern, xpath)
    }

    fn lookup_fuzzy(&self, term: &str, xpath: XPathId, opts: FuzzyOptions) -> PostingList {
        Self::lookup_fuzzy(self, term, xpath, opts)
    }

    fn doc_freq(&self, term: &str, xpath: XPathId) -> u32 {
        let mut total = self.mem.doc_freq(term, xpath);

        for segment in self.segments.iter() {
            total = total.saturating_add(segment.doc_freq(term, xpath));
        }

        total
    }

    fn fuzzy_expansions(
        &self,
        term: &str,
        xpath: XPathId,
        opts: FuzzyOptions,
    ) -> Vec<FuzzyExpansion> {
        let mut out: std::collections::BTreeMap<String, FuzzyExpansion> =
            std::collections::BTreeMap::new();

        let all = self
            .mem
            .fuzzy_expansions(term, xpath, opts)
            .into_iter()
            .chain(
                self.segments
                    .iter()
                    .flat_map(|segment| segment.fuzzy_expansions(term, xpath, opts)),
            );

        for expansion in all {
            if let Some(existing) = out.get_mut(&expansion.term) {
                existing.edits = existing.edits.min(expansion.edits);
                existing.doc_freq = existing.doc_freq.saturating_add(expansion.doc_freq);
                continue;
            }

            out.insert(expansion.term.clone(), expansion);
        }

        out.into_values().collect()
    }
    fn doc_ids_into(&self, term: &str, xpath: XPathId, out: &mut RoaringTreemap) {
        let Some(info) = self.term_cursor(term, xpath) else {
            return;
        };
        let mut cursor = info.cursor;
        while let Some(doc) = cursor.doc_id() {
            out.insert(doc);
            cursor.next();
        }
    }
    fn live_doc_ids(&self) -> Option<RoaringTreemap> {
        let mut out = RoaringTreemap::new();
        if let Some((min, max)) = self.doc_range() {
            out.insert_range(min..=max);
            self.deleted.remove_from(&mut out);
        }
        Some(out)
    }
}
/// One part's text values for a field, seen through the snapshot.
pub struct TextPart<'snapshot> {
    values: &'snapshot dyn TextValues,
    reader: &'snapshot dyn SearchReader,
    deleted: &'snapshot DeleteSet,
}

impl TextPart<'_> {
    #[must_use]
    pub fn value_count(&self) -> usize {
        self.values.value_count()
    }

    #[must_use]
    pub fn value_of(&self, value_number: u32) -> Option<&str> {
        self.values.value_of(value_number)
    }

    /// Every (live document, value number). A value on an array row is reported for the
    /// row's document, so one document can come several times with the same number.
    pub fn for_each_document_number(&self, visit: &mut dyn FnMut(DocId, u32)) {
        self.values.for_each_number(&mut |owner, value_number| {
            let document = if owner & ARRAY_ROW_FLAG == 0 {
                Some(owner)
            } else {
                // a row and its document are always in the same part
                self.reader.doc_of_row(ArrayRowId::from_raw(owner))
            };
            if let Some(document) = document
                && !self.deleted.contains(document)
            {
                visit(document, value_number);
            }
        });
    }
}

impl IndexSnapshot {
    /// Every value of one field on a live document, as (document, value): a value on an
    /// array row is reported for the row's document. One pass over each segment's column
    /// instead of one lookup per document in every segment.
    pub fn for_each_doc_value(&self, xpath: XPathId, f: &mut dyn FnMut(DocId, NumericValue)) {
        let mut visit = |part: &dyn SearchReader| {
            part.numeric_entries(xpath, &mut |owner, value| {
                let doc = if owner & ARRAY_ROW_FLAG == 0 {
                    Some(owner)
                } else {
                    // a row and its document are always in the same segment
                    part.doc_of_row(ArrayRowId::from_raw(owner))
                };
                if let Some(doc) = doc
                    && !self.deleted.contains(doc)
                {
                    f(doc, value);
                }
            });
        };
        visit(&*self.mem);
        for segment in self.segments.iter() {
            visit(&**segment);
        }
    }
    /// The parts (memtable first, then segments) that hold text values for `xpath`.
    #[must_use]
    pub fn text_parts(&self, xpath: XPathId) -> Vec<TextPart<'_>> {
        let mem_reader: &dyn SearchReader = &*self.mem;
        std::iter::once(mem_reader)
            .chain(
                self.segments
                    .iter()
                    .map(|segment| segment.as_ref() as &dyn SearchReader),
            )
            .filter_map(|reader| {
                let values = reader.text_values(xpath)?;
                Some(TextPart {
                    values,
                    reader,
                    deleted: &self.deleted,
                })
            })
            .collect()
    }
    /// (document, number of rows of the array field `array_xpath`), sorted by document, live
    /// documents only. Rows of nested arrays count for their root document.
    #[must_use]
    pub fn array_row_counts(&self, array_xpath: XPathId) -> Vec<(DocId, u64)> {
        let mut row_count_of_document: HashMap<DocId, u64> = HashMap::new();
        let mem_reader: &dyn SearchReader = &*self.mem;
        for reader in std::iter::once(mem_reader).chain(self.segments.iter().map(|segment| {
            let reader: &dyn SearchReader = segment.as_ref();
            reader
        })) {
            reader.for_each_array_row(&mut |document, row_xpath| {
                if row_xpath == array_xpath && !self.deleted.contains(document) {
                    *row_count_of_document.entry(document).or_default() += 1;
                }
            });
        }
        let mut row_counts: Vec<(DocId, u64)> = row_count_of_document.into_iter().collect();
        row_counts.sort_unstable_by_key(|&(document, _)| document);
        row_counts
    }
}
impl SearchNumeric for IndexSnapshot {
    fn numeric_range(
        &self,
        xpath: XPathId,
        lo: Option<NumericBound>,
        hi: Option<NumericBound>,
        out: &mut RoaringTreemap,
    ) {
        self.mem.numeric_range(xpath, lo, hi, out);
        for segment in self.segments.iter() {
            segment.numeric_range(xpath, lo, hi, out);
        }
        self.deleted.remove_from(out);
    }

    fn numeric_value(&self, xpath: XPathId, doc_id: DocId) -> Option<NumericValue> {
        if self.deleted.contains(doc_id) {
            return None;
        }

        if let Some(value) = self.mem.numeric_value(xpath, doc_id) {
            return Some(value);
        }

        for segment in self.segments.iter() {
            if let Some(value) = segment.numeric_value(xpath, doc_id) {
                return Some(value);
            }
        }

        None
    }

    fn numeric_top(
        &self,
        xpath: XPathId,
        k: usize,
        descending: bool,
    ) -> Vec<(DocId, NumericValue)> {
        // deleted documents take places too: ask for more until enough live ones are found
        let live_top = |part: &dyn SearchReader| -> Vec<DocId> {
            let mut wanted = k;
            loop {
                let found = part.numeric_top(xpath, wanted, descending);
                let was_last = found.len() < wanted;
                let live: Vec<DocId> = found
                    .into_iter()
                    .map(|(doc_id, _)| doc_id)
                    .filter(|doc_id| !self.deleted.contains(*doc_id))
                    .collect();
                if was_last || live.len() >= k {
                    return live;
                }
                wanted = wanted.saturating_mul(2);
            }
        };
        let mut doc_ids: Vec<DocId> = live_top(&*self.mem);
        for segment in self.segments.iter() {
            doc_ids.extend(live_top(&**segment));
        }
        doc_ids.sort_unstable();
        doc_ids.dedup();

        let mut merged: Vec<(DocId, NumericValue)> = doc_ids
            .into_iter()
            .filter(|doc_id| !self.deleted.contains(*doc_id))
            .filter_map(|doc_id| self.numeric_value(xpath, doc_id).map(|v| (doc_id, v)))
            .collect();
        merged.sort_by_key(|(_, v)| *v);
        if descending {
            merged.reverse();
        }
        merged.truncate(k);
        merged
    }

    fn numeric_bounds(&self, xpath: XPathId) -> (Option<NumericValue>, Option<NumericValue>) {
        let mut result = self.mem.numeric_bounds(xpath);
        for seg in self.segments.iter() {
            let (seg_min, seg_max) = seg.numeric_bounds(xpath);
            result.0 = match (result.0, seg_min) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (None, b) => b,
                (a, _) => a,
            };
            result.1 = match (result.1, seg_max) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (None, b) => b,
                (a, _) => a,
            };
        }
        result
    }
}

impl SearchStats for IndexSnapshot {
    fn doc_count(&self, xpath: XPathId) -> u64 {
        let raw = self.mem.doc_count(xpath)
            + self
                .segments
                .iter()
                .map(|s| s.doc_count(xpath))
                .sum::<u64>();
        raw.saturating_sub(self.deleted_totals(xpath).0)
    }

    fn doc_len(&self, doc_id: DocId, xpath: XPathId) -> Option<u32> {
        if let Some(len) = self.mem.doc_len(doc_id, xpath) {
            return Some(len);
        }
        let is_array_row = doc_id & ARRAY_ROW_FLAG != 0;
        for segment in self.segments.iter().rev() {
            if !is_array_row
                && let Some((lo, hi)) = segment.doc_range()
                && (doc_id < lo || doc_id > hi)
            {
                continue;
            }
            if let Some(len) = segment.doc_len(doc_id, xpath) {
                return Some(len);
            }
        }
        None
    }

    fn total_doc_len(&self, xpath: XPathId) -> u64 {
        let raw = self.mem.total_doc_len(xpath)
            + self
                .segments
                .iter()
                .map(|s| s.total_doc_len(xpath))
                .sum::<u64>();
        raw.saturating_sub(self.deleted_totals(xpath).1)
    }

    fn doc_range(&self) -> Option<(DocId, DocId)> {
        let mut range: Option<(DocId, DocId)> = self.mem.doc_range();

        for segment in self.segments.iter() {
            if let Some((lo, hi)) = segment.doc_range() {
                range = Some(match range {
                    None => (lo, hi),
                    Some((min, max)) => (min.min(lo), max.max(hi)),
                });
            }
        }

        range
    }
}

impl IndexSnapshot {
    pub(crate) fn new(
        mem: Arc<MemIndex>,
        segments: Arc<[Arc<dyn SearchReader + Send + Sync>]>,
        deleted: Arc<DeleteSet>,
        deleted_totals: DeletedTotals,
    ) -> Self {
        Self {
            mem,
            segments,
            deleted,
            deleted_totals,
            vectors: Arc::default(),
        }
    }

    fn apply_deletes(&self, mut postings: PostingList) -> PostingList {
        self.deleted.filter_in_place(&mut postings);
        postings
    }

    // fn apply_deletes_to_bitset(&self, mut bitset: RoaringTreemap) -> RoaringTreemap {
    //     self.deleted.remove_from(&mut bitset);
    //     bitset
    // }
    /// How many deleted documents have the field, and their total length in it.
    fn deleted_totals(&self, xpath: XPathId) -> (u64, u64) {
        if self.deleted.is_empty() {
            return (0, 0);
        }
        // only a cache: after a panic elsewhere its values are still right, or get recomputed
        let mut cache = self
            .deleted_totals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *cache.entry(xpath).or_insert_with(|| {
            self.deleted
                .iter()
                .filter_map(|doc_id| self.doc_len(doc_id, xpath))
                .fold((0, 0), |(count, len), doc_len| {
                    (
                        count.saturating_add(1),
                        len.saturating_add(u64::from(doc_len)),
                    )
                })
        })
    }
    #[timed(search)]
    #[must_use]
    pub fn lookup(&self, term: &str, xpath: XPathId) -> PostingList {
        let mem_list = self.mem.lookup(term, xpath); // Option<&PostingList> — no clone

        let mut segment_lists: Vec<PostingList> = self
            .segments
            .iter()
            .map(|segment| segment.lookup(term, xpath))
            .collect();
        // the word is in one segment only (the usual case after compaction): that list was just
        // decoded for this lookup, hand it over instead of copying every posting into a union
        if mem_list.is_none() && segment_lists.len() <= 1 {
            return self.apply_deletes(segment_lists.pop().unwrap_or_default());
        }
        let mut lists: Vec<&PostingList> = Vec::with_capacity(1 + segment_lists.len());
        if let Some(list) = mem_list {
            lists.push(list);
        }
        lists.extend(segment_lists.iter());

        self.apply_deletes(union_many(lists))
    }

    #[timed(search)]
    #[must_use]
    pub fn lookup_prefix(&self, prefix: &str, xpath: XPathId) -> PostingList {
        let terms = self.pattern_terms(prefix, xpath, |_| true);
        self.union_terms(&terms, xpath)
    }

    #[timed(search)]
    #[must_use]
    pub fn lookup_wildcard(&self, pattern: &WildcardPattern, xpath: XPathId) -> PostingList {
        let terms = self.pattern_terms(pattern.prefix(), xpath, |term| pattern.matches(term));
        self.union_terms(&terms, xpath)
    }
    fn pattern_terms(
        &self,
        prefix: &str,
        xpath: XPathId,
        keep: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut freq: HashMap<String, u32> = HashMap::new();
        let mem: &dyn SearchReader = &*self.mem;
        let sources =
            std::iter::once(mem).chain(self.segments.iter().map(|s| -> &dyn SearchReader { &**s }));
        for source in sources {
            for (term, df) in source.prefix_terms(prefix, xpath) {
                if keep(&term) {
                    *freq.entry(term).or_default() += df;
                }
            }
        }
        let mut terms: Vec<(String, u32)> = freq.into_iter().collect();
        terms.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        terms.truncate(crate::wildcard::MAX_PATTERN_TERMS);
        terms.into_iter().map(|(term, _)| term).collect()
    }

    /// Union of the postings of `terms` from memory and every segment, deletes removed.
    fn union_terms(&self, terms: &[String], xpath: XPathId) -> PostingList {
        let mut lists = Vec::with_capacity(terms.len() * (self.segments.len() + 1));
        for term in terms {
            lists.push(self.mem.lookup_or_empty(term, xpath));
            for segment in self.segments.iter() {
                lists.push(segment.lookup(term, xpath));
            }
        }
        self.apply_deletes(union_many(lists.iter()))
    }

    #[timed(search)]
    #[must_use]
    pub fn lookup_fuzzy(&self, term: &str, xpath: XPathId, opts: FuzzyOptions) -> PostingList {
        let mut lists = Vec::new();

        lists.push(self.mem.lookup_fuzzy(term, xpath, opts));

        for segment in self.segments.iter() {
            lists.push(segment.lookup_fuzzy(term, xpath, opts));
        }

        self.apply_deletes(union_many(lists.iter()))
    }
    //vectors
    #[must_use]
    pub fn with_vectors(mut self, vectors: Arc<Vec<SegmentVectors>>) -> Self {
        self.vectors = vectors;
        self
    }

    /// Vector files of the published segments.
    #[must_use]
    pub fn vectors(&self) -> &[SegmentVectors] {
        &self.vectors
    }
    #[must_use]
    pub fn deleted(&self) -> &DeleteSet {
        &self.deleted
    }

    /// Exact vector search over the published segments. `query` must be L2-normalized.
    pub fn vector_search(
        &self,
        xpath: XPathId,
        query: &[f32],
        k: usize,
        allowed: Option<&RoaringTreemap>,
    ) -> std::io::Result<Vec<VectorHit>> {
        let filter = VectorFilter::new(&self.deleted, allowed);
        search_segments(&self.vectors, xpath, query, k, &filter)
    }
    #[timed(search)]
    fn term_cursor(&self, term: &str, xpath: XPathId) -> Option<TermCursorInfo<'_>> {
        let mut children = Vec::with_capacity(1 + self.segments.len());
        let mut doc_freq = 0u32;
        let mut max_weight = 0u16;

        if let Some(list) = self.mem.lookup(term, xpath).filter(|list| !list.is_empty()) {
            doc_freq = doc_freq.saturating_add(u32::try_from(list.len()).unwrap_or(u32::MAX));
            max_weight = max_weight.max(list.max_weight());
            children.push(TermCursor::Slice(PostingCursor::new(list)));
        }
        for segment in self.segments.iter() {
            if let Some(info) = segment.term_cursor(term, xpath) {
                doc_freq = doc_freq.saturating_add(info.doc_freq);
                max_weight = max_weight.max(info.max_weight);
                children.push(info.cursor);
            }
        }
        let cursor = if children.is_empty() {
            return None;
        } else if children.len() == 1 && self.deleted.is_empty() {
            children.pop()?
        } else {
            TermCursor::Union(Box::new(UnionCursor::new(children, &self.deleted)))
        };

        Some(TermCursorInfo {
            cursor,
            doc_freq,
            max_weight,
        })
    }
}

#[derive(Clone)]
pub struct SharedIndexSnapshot {
    inner: Arc<ArcSwap<IndexSnapshot>>,
}

impl SharedIndexSnapshot {
    #[must_use]
    pub fn new(snapshot: IndexSnapshot) -> Self {
        Self {
            inner: Arc::new(ArcSwap::new(Arc::new(snapshot))),
        }
    }

    pub fn clear(&self) {
        self.inner.store(Arc::new(IndexSnapshot::default()));
    }

    #[must_use]
    pub fn empty() -> Self {
        Self::new(IndexSnapshot::default())
    }

    pub fn publish(&self, snapshot: IndexSnapshot) {
        self.inner.store(Arc::new(snapshot));
    }

    #[must_use]
    pub fn get(&self) -> Arc<IndexSnapshot> {
        self.inner.load_full()
    }
}
