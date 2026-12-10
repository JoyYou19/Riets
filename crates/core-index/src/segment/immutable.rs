use std::collections::BTreeMap;

use core_timing::timed;
use roaring::RoaringTreemap;

use crate::{
    array_rows::ArrayRowIndex, document::indexed::BoolField, numeric_values::{NumericBound, NumericFields, NumericValue}, posting::{PostingCursor, PostingList, cursor::TermCursor}, search::{AggregationValues, SearchIndex, SearchNumeric, SearchStats, TermCursorInfo}, segment::{build_field_stats, compute_doc_id_range}, text_values::{TextFields, TextValues}, types::{ArrayRowId, DocId, FieldStats, TermKey, XPathId}, wildcard::{WildcardPattern, capped_union},
};
fn len_u32(list: &PostingList) -> u32 {
    u32::try_from(list.len()).unwrap_or(u32::MAX)
}
// In-memory (keep in mind) segment that is supposed to be a frozen MemTable
//
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImmutableSegment {
    terms: BTreeMap<TermKey, PostingList>,
    doc_lengths: BTreeMap<(DocId, XPathId), u32>,
    field_stats: BTreeMap<XPathId, FieldStats>,
    numeric_fields: NumericFields,
    text_fields:TextFields,
    bool_fields: BTreeMap<XPathId, BoolField>,
    doc_id_range: Option<(DocId, DocId)>,
    array_row_index: ArrayRowIndex,
}

// Haha, if we want to search inside of this segment, it must implement, and we do
impl SearchIndex for ImmutableSegment {
    fn lookup(&self, term: &str, xpath: XPathId) -> PostingList {
        self.lookup_or_empty(term, xpath)
    }

    #[timed(search)]
    fn doc_freq(&self, term: &str, xpath: XPathId) -> u32 {
        self.lookup(term, xpath).map_or(0, len_u32)
    }
    fn terms(&self, xpath: XPathId) -> Vec<String> {
        self.terms
            .range(TermKey::new("", xpath)..)
            .take_while(|(k, _)| k.xpath == xpath)
            .map(|(k, _)| k.term.clone())
            .collect()
    }
    fn prefix_terms(&self, prefix: &str, xpath: XPathId) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        for (key, postings) in self.terms.range(TermKey::new(prefix, xpath)..) {
            if key.xpath != xpath || !key.term.starts_with(prefix) {
                break;
            }
            if !postings.is_empty() {
                out.push((key.term.clone(), len_u32(postings)));
            }
        }
        out
    }

    fn element_index_of_row(&self, row: ArrayRowId) -> Option<u32> {
        self.array_row_index.element_index_of(row)
    }

    fn resolve_array_rows(&self, rows: &RoaringTreemap) -> RoaringTreemap {
        rows.iter()
            .filter_map(|raw| self.array_row_index.doc_of(ArrayRowId::from_raw(raw)))
            .collect()
    }

    fn doc_of_row(&self, row: ArrayRowId) -> Option<DocId> {
        self.array_row_index.doc_of(row)
    }

    fn parent_of_row(&self, row: ArrayRowId) -> Option<ArrayRowId> {
        self.array_row_index.parent_of(row)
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

    fn lookup_prefix(&self, prefix: &str, xpath: XPathId) -> PostingList {
        Self::lookup_prefix(self, prefix, xpath)
    }

    fn lookup_wildcard(&self, pattern: &WildcardPattern, xpath: XPathId) -> PostingList {
        Self::lookup_wildcard(self, pattern, xpath)
    }
    fn term_cursor(&self, term: &str, xpath: XPathId) -> Option<TermCursorInfo<'_>> {
        // the inherent lookup borrows the list; the trait one would clone it
        let list = Self::lookup(self, term, xpath)?;
        if list.is_empty() {
            return None;
        }
        Some(TermCursorInfo {
            cursor: TermCursor::Slice(PostingCursor::new(list)),
            doc_freq: len_u32(list),
            max_weight: list.max_weight(),
        })
    }
}

impl SearchNumeric for ImmutableSegment {
    fn numeric_range(
        &self,
        xpath: XPathId,
        lo: Option<NumericBound>,
        hi: Option<NumericBound>,
        out: &mut RoaringTreemap,
    ) {
        self.numeric_fields.range(xpath, lo, hi, out);
    }

    fn numeric_top(
        &self,
        xpath: XPathId,
        k: usize,
        descending: bool,
    ) -> Vec<(DocId, NumericValue)> {
        self.numeric_fields.top(xpath, k, descending)
    }

    fn numeric_value(&self, xpath: XPathId, doc_id: DocId) -> Option<NumericValue> {
        self.numeric_fields.get(xpath, doc_id)
    }

    fn numeric_bounds(&self, xpath: XPathId) -> (Option<NumericValue>, Option<NumericValue>) {
        self.numeric_fields.bounds(xpath)
    }
    fn numeric_entries(&self, xpath: XPathId, f: &mut dyn FnMut(DocId, NumericValue)) {
        self.numeric_fields.for_each(xpath, f);
    }
}

impl SearchStats for ImmutableSegment {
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
        self.doc_id_range
    }
}

impl ImmutableSegment {
    #[must_use]
    pub fn new(
        terms: BTreeMap<TermKey, PostingList>,
        doc_lengths: BTreeMap<(DocId, XPathId), u32>,
        field_stats: BTreeMap<XPathId, FieldStats>,
        numeric_fields: NumericFields,
        text_fields:TextFields,
        bool_fields: BTreeMap<XPathId, BoolField>,
        array_row_index: ArrayRowIndex,
    ) -> Self {
        debug_assert_eq!(
            field_stats,
            build_field_stats(doc_lengths.iter().map(|(&key, &len)| (key, len))),
            "field_stats must be derivable from doc_lengths"
        );
        let doc_id_range = compute_doc_id_range(&doc_lengths, &numeric_fields, &text_fields);
        Self {
            terms,
            doc_lengths,
            field_stats,
            numeric_fields,
            text_fields,
            bool_fields,
            doc_id_range,
            array_row_index
        }
    }

    #[must_use]
    pub const fn doc_lengths(&self) -> &BTreeMap<(DocId, XPathId), u32> {
        &self.doc_lengths
    }
    #[must_use]
    pub const fn doc_range(&self) -> Option<(DocId, DocId)> {
        self.doc_id_range
    }

    #[must_use]
    pub const fn bool_fields(&self) -> &BTreeMap<XPathId, BoolField> {
        &self.bool_fields
    }

    #[must_use]
    pub const fn numeric_fields(&self) -> &NumericFields {
        &self.numeric_fields
    }
    #[must_use]
    pub const fn text_fields(&self) -> &TextFields{
        &self.text_fields
    }

    #[must_use]
    pub const fn array_row_index(&self) -> &ArrayRowIndex {
        &self.array_row_index
    }

    #[must_use]
    pub fn lookup(&self, term: &str, xpath: XPathId) -> Option<&PostingList> {
        self.terms.get(&TermKey::new(term, xpath))
    }

    #[must_use]
    pub const fn terms(&self) -> &BTreeMap<TermKey, PostingList> {
        &self.terms
    }

    #[must_use]
    pub fn lookup_or_empty(&self, term: &str, xpath: XPathId) -> PostingList {
        self.lookup(term, xpath).cloned().unwrap_or_default()
    }

    #[timed(search)]
    #[must_use]
    pub fn lookup_prefix(&self, prefix: &str, xpath: XPathId) -> PostingList {
        let mut matches: Vec<(&str, &PostingList)> = Vec::new();
        for (key, postings) in self.terms.range(TermKey::new(prefix, xpath)..) {
            if key.xpath != xpath || !key.term.starts_with(prefix) {
                break;
            }
            matches.push((key.term.as_str(), postings));
        }
        capped_union(matches)
    }

    #[timed(search)]
    #[must_use]
    pub fn lookup_wildcard(&self, pattern: &WildcardPattern, xpath: XPathId) -> PostingList {
        if pattern.is_prefix_only() {
            return self.lookup_prefix(pattern.prefix(), xpath);
        }
        let prefix = pattern.prefix();
        let mut matches: Vec<(&str, &PostingList)> = Vec::new();
        for (key, postings) in self.terms.range(TermKey::new(prefix, xpath)..) {
            if key.xpath != xpath || (!prefix.is_empty() && !key.term.starts_with(prefix)) {
                break;
            }
            if pattern.matches(&key.term) {
                matches.push((key.term.as_str(), postings));
            }
        }
        capped_union(matches)
    }

    #[must_use]
    pub fn term_count(&self) -> usize {
        self.terms.len()
    }
    fn for_each_array_row(&self, visit: &mut dyn FnMut(DocId, XPathId)) {
    for (&document, &array_xpath) in self.array_row_index.row_to_doc().iter().zip(self.array_row_index.array_xpath()) {
        visit(document, array_xpath);
    }
}
}
impl AggregationValues for ImmutableSegment{
    fn text_values(&self, xpath: XPathId) -> Option<&dyn TextValues> {
        self.text_fields.field(xpath).map(|field| field as &dyn TextValues)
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