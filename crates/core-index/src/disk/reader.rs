//WARN: Valter, luudzu piedod es atvicaju es centos Kristianu aptureet - Normunds

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
    io,
    path::Path,
    sync::Arc,
};

use bitpacking::{BitPacker, BitPacker4x};
use core_timing::timed;
use memmap2::Mmap;
use roaring::RoaringTreemap;

use crate::{
    array_rows::{ArrayRowIndex, NO_PARENT_ROW, RowTable},
    bkd::{Bkd, Slots},
    disk::{
        SegmentBytes,
        block_cursor::BlockCursor,
        codec::{DecodedBlock, decode_block, read_var_u32},
        format::{
            FOOTER_LEN, HEADER_LEN, MAGIC, NUMERIC_DENSE, NUMERIC_FIELD_HEADER_LENGTH,
            NUMERIC_NARROW_SLOTS, SKIP_ENTRY_LEN, SegmentFooter, SkipEntry, TEXT_DENSE,
            TEXT_FIELD_HEADER_LENGTH, VERSION, array_at,
        },
        writer::MergeSource,
    },
    document::indexed::BoolField,
    document_values::{DocValues, presence_word_count, sparse_block_count},
    fuzzy::{FuzzyExpansion, FuzzyOptions, rank_candidates},
    numeric_column::{Column, SlotMap, Word},
    numeric_values::{NumericBound, NumericField, NumericFields, NumericKind, NumericValue},
    posting::{Positions, Posting, PostingList, cursor::TermCursor, item::Offsets},
    search::{
        AggregationValues, SearchIndex, SearchNumeric, SearchStats, TermCursorInfo, TermPostings,
    },
    segment::build_field_stats,
    term_dict::{TERM_META_LEN, TermDict, TermDictionary, TermMeta},
    text_values::{TextDictionary, TextField, TextFields, TextValues},
    types::{ArrayRowId, DocId, FieldStats, TermKey, XPathId},
    wildcard::MAX_PATTERN_TERMS,
};

// Read only disk segment.
// Segmetn file layout is roughly [header][posting bytes][dictionary bytes][footer]
// the whole file is MMAPED we are cool 🤘
pub struct DiskSegment {
    mmap: Arc<Mmap>,
    dictionary: TermDictionary,
    doc_lengths: DocLengths,
    field_stats: BTreeMap<XPathId, FieldStats>,
    numeric_fields: NumericFields,
    text_fields: TextFields,
    bool_fields: BTreeMap<XPathId, BoolField>,
    doc_id_range: Option<(DocId, DocId)>,
    array_row_index: ArrayRowIndex,
}

impl SearchStats for DiskSegment {
    fn doc_count(&self, xpath: XPathId) -> u64 {
        self.field_stats.get(&xpath).map_or(0, |s| s.doc_count)
    }

    fn total_doc_len(&self, xpath: XPathId) -> u64 {
        self.field_stats.get(&xpath).map_or(0, |s| s.total_doc_len)
    }

    fn doc_len(&self, doc_id: DocId, xpath: XPathId) -> Option<u32> {
        self.doc_lengths.get(doc_id, xpath)
    }

    fn doc_range(&self) -> Option<(DocId, DocId)> {
        self.doc_id_range
    }
}

impl SearchNumeric for DiskSegment {
    fn numeric_range(
        &self,
        xpath: XPathId,
        lo: Option<NumericBound>,
        hi: Option<NumericBound>,
        out: &mut RoaringTreemap,
    ) {
        self.numeric_fields.range(xpath, lo, hi, out);
    }

    fn numeric_value(&self, xpath: XPathId, doc_id: DocId) -> Option<NumericValue> {
        self.numeric_fields.get(xpath, doc_id)
    }

    fn numeric_top(
        &self,
        xpath: XPathId,
        k: usize,
        descending: bool,
    ) -> Vec<(DocId, NumericValue)> {
        self.numeric_fields.top(xpath, k, descending)
    }

    fn numeric_bounds(&self, xpath: XPathId) -> (Option<NumericValue>, Option<NumericValue>) {
        self.numeric_fields.bounds(xpath)
    }
    fn numeric_entries(&self, xpath: XPathId, f: &mut dyn FnMut(DocId, NumericValue)) {
        self.numeric_fields.for_each(xpath, f);
    }
}

impl DiskSegment {
    #[timed(disk_io)]
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        // SAFETY: segment files are written under a temporary name, renamed into place and
        // never modified after; a replacement is a new inode, so the mapping cannot change
        // underneath us.
        let mmap = Arc::new(unsafe { Mmap::map(&file)? });

        validate_header(&mmap)?;

        let footer = read_footer(&mmap)?;
        validate_footer(&mmap, &footer)?;

        let doc_lengths = read_doc_lengths(&mmap, &footer)?;
        let field_stats = build_field_stats(doc_lengths.iter());

        let dictionary = read_term_dictionary(&mmap, &footer)?;
        let numeric_fields = read_numeric_fields(&mmap, &footer)?;
        let text_fields = read_text_fields(&mmap, &footer)?;
        let bool_fields = read_bool_points(&mmap, &footer)?;

        let doc_id_range =
            if footer.term_count == 0 && numeric_fields.is_empty() && text_fields.is_empty() {
                None
            } else {
                Some((footer.min_doc_id, footer.max_doc_id))
            };
        let array_row_index = read_array_row_index(&mmap, &footer)?;
        Ok(Self {
            mmap,
            dictionary,
            doc_lengths,
            field_stats,
            numeric_fields,
            text_fields,
            bool_fields,
            doc_id_range,
            array_row_index,
        })
    }

    #[must_use]
    pub const fn doc_lengths(&self) -> &DocLengths {
        &self.doc_lengths
    }
    #[must_use]
    pub const fn doc_range(&self) -> Option<(DocId, DocId)> {
        self.doc_id_range
    }

    #[must_use]
    pub const fn array_row_index(&self) -> &ArrayRowIndex {
        &self.array_row_index
    }

    #[must_use]
    pub const fn numeric_fields(&self) -> &NumericFields {
        &self.numeric_fields
    }
    #[must_use]
    pub const fn text_fields(&self) -> &TextFields {
        &self.text_fields
    }

    #[must_use]
    pub const fn bool_fields(&self) -> &BTreeMap<XPathId, BoolField> {
        &self.bool_fields
    }

    //bro yo zis so good function //now even better
    pub(crate) fn iter_terms(&self) -> impl Iterator<Item = (TermKey, MergeSource<'_>)> + '_ {
        let this = self;
        self.dictionary.fields().flat_map(move |(xpath, dict)| {
            dict.entries().into_iter().filter_map(move |(term, meta)| {
                let bytes = this.term_bytes(meta).unwrap_or_default();
                Some((TermKey::new(term, xpath), MergeSource::Disk { bytes, meta }))
            })
        })
    }
    //Decodes the postings and offsets
    #[timed(search)]
    fn read_postings(&self, meta: TermMeta) -> PostingList {
        let Some(bytes) = self.term_bytes(meta) else {
            return PostingList::default();
        };

        read_posting_list(bytes, meta).unwrap_or_default()
    }

    // Reads postings the same way as `read_postings`, but into a caller's buffer
    fn read_postings_into(&self, meta: TermMeta, out: &mut Vec<Posting>) {
        let Some(bytes) = self.term_bytes(meta) else {
            return;
        };

        drop(read_posting_list_into(bytes, meta, out));
    }

    /// The bytes of one term's region, or `None` when the meta points outside the file.
    fn term_bytes(&self, meta: TermMeta) -> Option<&[u8]> {
        let start = usize::try_from(meta.postings_offset).ok()?;
        let end = start.checked_add(meta.postings_len as usize)?;
        self.mmap.get(start..end)
    }
}

//gramatu tarps:
fn read_posting_list_into(bytes: &[u8], meta: TermMeta, out: &mut Vec<Posting>) -> io::Result<()> {
    //duplicate code
    let block_count = meta.block_count as usize;
    let skip_len = block_count
        .checked_mul(SKIP_ENTRY_LEN)
        .ok_or_else(|| invalid("skip table size overflow"))?;
    let truncated = || io::Error::new(io::ErrorKind::UnexpectedEof, "term region truncated");
    let (skip_table, rest) = bytes.split_at_checked(skip_len).ok_or_else(truncated)?;
    let (blocks, rest) = rest
        .split_at_checked(meta.block_len as usize)
        .ok_or_else(truncated)?;
    let (positions, offsets) = rest
        .split_at_checked(meta.positions_len as usize)
        .ok_or_else(truncated)?;

    let packer = BitPacker4x::new();
    let mut block = DecodedBlock::default();
    let mut position_at = 0usize;
    let mut offset_at = 0usize;

    out.reserve((meta.doc_freq as usize).min(offsets.len()));

    for index in 0..block_count {
        let entry = SkipEntry::read_at(skip_table, index)?;
        let start = entry.block_start_offset as usize;
        let block_bytes = blocks
            .get(start..)
            .ok_or_else(|| invalid("block offset past blocks area"))?;
        decode_block(packer, block_bytes, &entry, &mut block)?;

        for ((&doc, &term_freq), &weight) in block
            .docs
            .iter()
            .zip(&block.term_freq)
            .zip(&block.weights)
            .take(block.len)
        {
            let tf = term_freq as usize;

            let mut doc_positions = Positions::with_capacity(tf.min(positions.len()));
            let mut last_position = 0u32;
            for _ in 0..tf {
                last_position += read_var_u32(positions, &mut position_at)?;
                doc_positions.push(last_position);
            }

            let present = *offsets.get(offset_at).ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "missing offsets flag")
            })? != 0;
            offset_at += 1;

            let mut doc_offsets = Offsets::new();
            if present {
                doc_offsets.reserve(tf.min(offsets.len()));
                for _ in 0..tf {
                    let start_at = read_var_u32(offsets, &mut offset_at)?;
                    let len = read_var_u32(offsets, &mut offset_at)?;
                    doc_offsets.push((start_at, start_at + len));
                }
            }

            out.push(Posting::with_weight_and_offsets(
                doc,
                doc_positions,
                doc_offsets,
                weight,
            ));
        }
    }

    Ok(())
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn to_usize(value: u64) -> io::Result<usize> {
    usize::try_from(value).map_err(|_overflow| invalid("offset does not fit in usize"))
}

fn section<'a>(bytes: &'a [u8], offset: u64, len: u64, what: &str) -> io::Result<&'a [u8]> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{what} outside segment bounds"),
        )
    };
    let start = to_usize(offset)?;
    let end = start.checked_add(to_usize(len)?).ok_or_else(bad)?;
    if end > bytes.len().saturating_sub(FOOTER_LEN) {
        return Err(bad());
    }
    bytes.get(start..end).ok_or_else(bad)
}
// We need to search this segment for sure
impl SearchIndex for DiskSegment {
    #[timed(search)]
    fn lookup(&self, term: &str, xpath: XPathId) -> PostingList {
        match self.dictionary.get(xpath, term) {
            Some(meta) => self.read_postings(meta),
            None => PostingList::default(),
        }
    }
    #[timed(search)]
    fn lookup_term(&self, term: &str, xpath: XPathId) -> TermPostings {
        let Some(meta) = self.dictionary.get(xpath, term) else {
            return TermPostings {
                postings: PostingList::default(),
                doc_freq: 0,
                max_weight: 0,
            };
        };

        TermPostings {
            postings: self.read_postings(meta),
            doc_freq: meta.doc_freq,
            max_weight: meta.max_weight,
        }
    }

    fn resolve_array_rows(&self, rows: &RoaringTreemap) -> RoaringTreemap {
        rows.iter()
            .filter_map(|raw| self.array_row_index.doc_of(ArrayRowId::from_raw(raw)))
            .collect()
    }
    fn row_tables(&self) -> Vec<RowTable<'_>> {
        vec![self.array_row_index.table()]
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

    #[timed(search)]
    fn doc_freq(&self, term: &str, xpath: XPathId) -> u32 {
        self.dictionary
            .get(xpath, term)
            .map_or(0, |meta| meta.doc_freq)
    }
    fn terms(&self, xpath: XPathId) -> Vec<String> {
        self.dictionary
            .field(xpath)
            .map(|dict| {
                dict.entries()
                    .into_iter()
                    .map(|(term, _)| term)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    }
    fn term_cursor(&self, term: &str, xpath: XPathId) -> Option<TermCursorInfo<'_>> {
        let meta = self.dictionary.get(xpath, term)?;
        let cursor = BlockCursor::new(self.term_bytes(meta)?, meta).ok()?;
        Some(TermCursorInfo {
            cursor: TermCursor::Block(Box::new(cursor)),
            doc_freq: meta.doc_freq,
            max_weight: meta.max_weight,
        })
    }
    #[timed(search)]
    fn lookup_prefix(&self, prefix: &str, xpath: XPathId) -> PostingList {
        let Some(dict) = self.dictionary.field(xpath) else {
            return PostingList::default();
        };

        // min-heap on (doc_freq, Reverse(ord)): the top is the worst term kept so far
        let mut heap: BinaryHeap<Reverse<(u32, Reverse<u64>, TermMeta)>> =
            BinaryHeap::with_capacity(MAX_PATTERN_TERMS + 1);
        dict.prefix(prefix, |_, ord, meta| {
            heap.push(Reverse((meta.doc_freq, Reverse(ord), meta)));
            if heap.len() > MAX_PATTERN_TERMS {
                heap.pop();
            }
        });

        let mut postings = Vec::new();
        for Reverse((_, _, meta)) in heap {
            self.read_postings_into(meta, &mut postings);
        }

        PostingList::from_items(postings)
    }
    #[timed(search)]
    fn lookup_wildcard(
        &self,
        pattern: &crate::wildcard::WildcardPattern,
        xpath: XPathId,
    ) -> PostingList {
        if pattern.is_prefix_only() {
            return self.lookup_prefix(pattern.prefix(), xpath);
        }
        let Some(dict) = self.dictionary.field(xpath) else {
            return PostingList::default();
        };

        // min-heap on (doc_freq, Reverse(ord)): the top is the worst term kept so far
        let mut heap: BinaryHeap<Reverse<(u32, Reverse<u64>, TermMeta)>> =
            BinaryHeap::with_capacity(MAX_PATTERN_TERMS + 1);
        // prefix "" walks every term in the field, which a leading "*" needs
        dict.prefix(pattern.prefix(), |term, ord, meta| {
            let key = (meta.doc_freq, Reverse(ord));
            // full and not better than the worst kept: skip before running the pattern
            if heap.len() == MAX_PATTERN_TERMS
                && heap
                    .peek()
                    .is_some_and(|Reverse((freq, worst, _))| key <= (*freq, *worst))
            {
                return;
            }
            let Ok(text) = std::str::from_utf8(term) else {
                return;
            };
            if !pattern.matches(text) {
                return;
            }
            heap.push(Reverse((meta.doc_freq, Reverse(ord), meta)));
            if heap.len() > MAX_PATTERN_TERMS {
                heap.pop();
            }
        });

        let mut postings = Vec::new();
        for Reverse((_, _, meta)) in heap {
            self.read_postings_into(meta, &mut postings);
        }

        PostingList::from_items(postings)
    }

    fn lookup_fuzzy(&self, term: &str, xpath: XPathId, opts: FuzzyOptions) -> PostingList {
        let Some(dict) = self.dictionary.field(xpath) else {
            return PostingList::default();
        };

        let mut postings = Vec::new();

        for (_, meta) in dict.fuzzy(term, opts) {
            self.read_postings_into(meta, &mut postings);
        }

        PostingList::from_items(postings)
    }

    fn fuzzy_expansions(
        &self,
        term: &str,
        xpath: XPathId,
        opts: FuzzyOptions,
    ) -> Vec<FuzzyExpansion> {
        let Some(dict) = self.dictionary.field(xpath) else {
            return Vec::new();
        };
        let candidates: Vec<(String, u8, u32)> = dict
            .fuzzy_expansions(term, opts)
            .into_iter()
            .filter(|(expansion, _)| expansion.doc_freq > 0)
            .map(|(expansion, _)| (expansion.term, expansion.edits, expansion.doc_freq))
            .collect();
        rank_candidates(candidates)
    }
    fn prefix_terms(&self, prefix: &str, xpath: XPathId) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        if let Some(dict) = self.dictionary.field(xpath) {
            dict.prefix(prefix, |term, _, meta| {
                out.push((String::from_utf8_lossy(term).into_owned(), meta.doc_freq));
            });
        }
        out
    }
}

fn validate_footer(bytes: &[u8], footer: &SegmentFooter) -> io::Result<()> {
    if to_usize(footer.dictionary_offset)? < HEADER_LEN {
        return Err(invalid("dictionary starts before segment body"));
    }
    if to_usize(footer.numeric_fields_offset)? < HEADER_LEN {
        return Err(invalid("numeric fields start before segment body"));
    }
    section(
        bytes,
        footer.dictionary_offset,
        footer.dictionary_len,
        "dictionary",
    )?;
    section(
        bytes,
        footer.numeric_fields_offset,
        footer.numeric_fields_len,
        "numeric fields",
    )?;
    section(
        bytes,
        footer.text_fields_offset,
        footer.text_fields_len,
        "text fields",
    )?;
    section(
        bytes,
        footer.bool_fields_offset,
        footer.bool_fields_len,
        "bool fields",
    )?;
    section(
        bytes,
        footer.array_row_index_offset,
        footer.array_row_index_len,
        "array row index",
    )?;
    if footer.term_count == 0 && footer.dictionary_len != 4 {
        return Err(invalid("empty dictionary has invalid length"));
    }
    Ok(())
}

fn validate_header(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() < 12 + FOOTER_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "segment too small",
        ));
    }

    if bytes.first_chunk::<8>() != Some(&MAGIC) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad segment magic",
        ));
    }

    let version = read_u32_at(bytes, 8)?;
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported segment version",
        ));
    }

    Ok(())
}

fn read_footer(bytes: &[u8]) -> io::Result<SegmentFooter> {
    let start = bytes.len() - FOOTER_LEN;

    Ok(SegmentFooter {
        doc_lengths_offset: read_u64_at(bytes, start)?,
        doc_lengths_len: read_u64_at(bytes, start + 8)?,
        dictionary_offset: read_u64_at(bytes, start + 16)?,
        dictionary_len: read_u64_at(bytes, start + 24)?,
        numeric_fields_offset: read_u64_at(bytes, start + 32)?,
        numeric_fields_len: read_u64_at(bytes, start + 40)?,
        text_fields_offset: read_u64_at(bytes, start + 48)?,
        text_fields_len: read_u64_at(bytes, start + 56)?,
        term_count: read_u32_at(bytes, start + 64)?,
        min_doc_id: read_u64_at(bytes, start + 68)?,
        max_doc_id: read_u64_at(bytes, start + 76)?,
        array_row_index_offset: read_u64_at(bytes, start + 84)?,
        array_row_index_len: read_u64_at(bytes, start + 92)?,
        bool_fields_offset: read_u64_at(bytes, start + 100)?,
        bool_fields_len: read_u64_at(bytes, start + 108)?,
    })
}

/// The field lengths of a segment's documents. Scoring asks for one per scored posting, so a
/// field is a dense array over the segment's doc ids (a lookup is an index) unless a list of only
/// the documents that have it is smaller.
pub struct DocLengths {
    fields: Vec<(XPathId, FieldLengths)>,
}

enum FieldLengths {
    Dense { first: DocId, lens: Lens },
    Sparse(Vec<(DocId, u32)>),
}

//how many bytes
enum Lens {
    One(Vec<u8>),
    Two(Vec<u16>),
    Four(Vec<u32>),
}

impl Lens {
    /// Bytes per document for a field whose longest length is `longest`.
    const fn width_for(longest: u32) -> u64 {
        if longest < u8::MAX as u32 {
            1
        } else if longest < u16::MAX as u32 {
            2
        } else {
            4
        }
    }

    fn missing(width: u64, documents: usize) -> Self {
        match width {
            1 => Self::One(vec![u8::MAX; documents]),
            2 => Self::Two(vec![u16::MAX; documents]),
            _ => Self::Four(vec![u32::MAX; documents]),
        }
    }

    fn set(&mut self, at: usize, len: u32) {
        match self {
            Self::One(lens) => {
                if let (Some(slot), Ok(len)) = (lens.get_mut(at), u8::try_from(len)) {
                    *slot = len;
                }
            }
            Self::Two(lens) => {
                if let (Some(slot), Ok(len)) = (lens.get_mut(at), u16::try_from(len)) {
                    *slot = len;
                }
            }
            Self::Four(lens) => {
                if let Some(slot) = lens.get_mut(at) {
                    *slot = len;
                }
            }
        }
    }

    #[inline]
    fn get(&self, at: usize) -> Option<u32> {
        match self {
            Self::One(lens) => {
                let len = *lens.get(at)?;
                (len != u8::MAX).then_some(u32::from(len))
            }
            Self::Two(lens) => {
                let len = *lens.get(at)?;
                (len != u16::MAX).then_some(u32::from(len))
            }
            Self::Four(lens) => {
                let len = *lens.get(at)?;
                (len != u32::MAX).then_some(len)
            }
        }
    }

    const fn documents(&self) -> usize {
        match self {
            Self::One(lens) => lens.len(),
            Self::Two(lens) => lens.len(),
            Self::Four(lens) => lens.len(),
        }
    }
}

/// What the first pass learns about a field, to give it the right size before filling it.
struct FieldShape {
    documents: usize,
    first: DocId,
    last: DocId,
    longest: u32,
}

impl FieldShape {
    fn empty_lengths(&self) -> FieldLengths {
        let width = Lens::width_for(self.longest);
        let span = (self.last - self.first).saturating_add(1);
        let sparse_bytes = (self.documents as u64).saturating_mul(size_of::<(DocId, u32)>() as u64);
        match usize::try_from(span) {
            Ok(documents) if span.saturating_mul(width) <= sparse_bytes => FieldLengths::Dense {
                first: self.first,
                lens: Lens::missing(width, documents),
            },
            _ => FieldLengths::Sparse(Vec::with_capacity(self.documents)),
        }
    }
}

impl DocLengths {
    /// Goes over `entries` twice, so nothing but the result is held in memory.
    pub(crate) fn from_entries<Entries>(entries: impl Fn() -> Entries) -> Self
    where
        Entries: Iterator<Item = ((DocId, XPathId), u32)>,
    {
        let mut shapes: BTreeMap<XPathId, FieldShape> = BTreeMap::new();
        for ((doc, xpath), len) in entries() {
            let shape = shapes.entry(xpath).or_insert(FieldShape {
                documents: 0,
                first: doc,
                last: doc,
                longest: 0,
            });
            shape.documents += 1;
            shape.first = shape.first.min(doc);
            shape.last = shape.last.max(doc);
            shape.longest = shape.longest.max(len);
        }

        let mut fields: BTreeMap<XPathId, FieldLengths> = shapes
            .iter()
            .map(|(&xpath, shape)| (xpath, shape.empty_lengths()))
            .collect();
        for ((doc, xpath), len) in entries() {
            match fields.get_mut(&xpath) {
                Some(FieldLengths::Dense { first, lens }) => {
                    if let Ok(at) = usize::try_from(doc - *first) {
                        lens.set(at, len);
                    }
                }
                Some(FieldLengths::Sparse(docs)) => docs.push((doc, len)),
                None => {}
            }
        }
        for lengths in fields.values_mut() {
            if let FieldLengths::Sparse(docs) = lengths
                && !docs.is_sorted_by(|left, right| left.0 < right.0)
            {
                docs.sort_by_key(|&(doc, _)| doc);
                docs.dedup_by(|later, kept| {
                    let repeated = later.0 == kept.0;
                    if repeated {
                        kept.1 = later.1;
                    }
                    repeated
                });
            }
        }
        Self {
            fields: fields.into_iter().collect(),
        }
    }

    #[must_use]
    pub fn get(&self, doc_id: DocId, xpath: XPathId) -> Option<u32> {
        let at = self
            .fields
            .binary_search_by_key(&xpath, |(field, _)| *field)
            .ok()?;
        let (_, lengths) = self.fields.get(at)?;
        match lengths {
            FieldLengths::Dense { first, lens } => {
                lens.get(usize::try_from(doc_id.checked_sub(*first)?).ok()?)
            }
            FieldLengths::Sparse(docs) => {
                let at = docs.binary_search_by_key(&doc_id, |&(doc, _)| doc).ok()?;
                docs.get(at).map(|&(_, len)| len)
            }
        }
    }

    /// Every (document, field) length, field by field.
    pub fn iter(&self) -> impl Iterator<Item = ((DocId, XPathId), u32)> + '_ {
        self.fields.iter().flat_map(
            |(xpath, lengths)| -> Box<dyn Iterator<Item = ((DocId, XPathId), u32)> + '_> {
                let xpath = *xpath;
                match lengths {
                    FieldLengths::Dense { first, lens } => {
                        Box::new((0..lens.documents()).filter_map(move |at| {
                            Some(((*first + at as DocId, xpath), lens.get(at)?))
                        }))
                    }
                    FieldLengths::Sparse(docs) => {
                        Box::new(docs.iter().map(move |&(doc, len)| ((doc, xpath), len)))
                    }
                }
            },
        )
    }
}

fn read_doc_lengths(bytes: &[u8], footer: &SegmentFooter) -> io::Result<DocLengths> {
    let data = section(
        bytes,
        footer.doc_lengths_offset,
        footer.doc_lengths_len,
        "doc lengths",
    )?;
    let count = read_u32_at(data, 0)? as usize;
    // each entry is 16 bytes: doc id, field, length
    let entries = count
        .checked_mul(16)
        .and_then(|length| data.get(4..)?.get(..length))
        .ok_or_else(|| invalid("doc lengths past their section"))?;
    Ok(DocLengths::from_entries(|| {
        entries.as_chunks::<16>().0.iter().map(|entry| {
            let entry = u128::from_le_bytes(*entry);
            (
                (entry as DocId, (entry >> 64) as XPathId),
                (entry >> 96) as u32,
            )
        })
    }))
}

fn read_array_row_index(bytes: &[u8], footer: &SegmentFooter) -> io::Result<ArrayRowIndex> {
    let data = section(
        bytes,
        footer.array_row_index_offset,
        footer.array_row_index_len,
        "array row index",
    )?;
    let mut cursor = Cursor::new(data);
    let base = ArrayRowId::from_raw(cursor.read_u64()?);
    let count = cursor.read_u32()? as usize;
    let mut idx = ArrayRowIndex::new(base);
    idx.reserve(count.min(data.len() / 24));
    for i in 0..count {
        let doc = cursor.read_u64()?;
        let parent = cursor.read_u64()?;
        let element = cursor.read_u32()?;
        let array_xpath = cursor.read_u32()?;
        idx.push_row(
            ArrayRowId::from_raw(base.raw() + (i as u64)),
            array_xpath,
            doc,
            (parent != NO_PARENT_ROW.raw()).then_some(ArrayRowId::from_raw(parent)),
            element,
        );
    }
    Ok(idx)
}

// One field is [xpath][term_count][fst_len][fst bytes][TermMeta * term_count].
// The FST maps term bytes to an ord, and that ord indexes the metas array.
fn read_term_dictionary(mmap: &Arc<Mmap>, footer: &SegmentFooter) -> io::Result<TermDictionary> {
    let data = section(
        mmap,
        footer.dictionary_offset,
        footer.dictionary_len,
        "dictionary",
    )?;
    let base = to_usize(footer.dictionary_offset)?;
    let mut cursor = Cursor::new(data);
    let field_count = cursor.read_u32()? as usize;

    // Every field costs at least xpath + term_count + fst_len.
    if field_count.saturating_mul(16) > data.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dictionary field count exceeds section size",
        ));
    }

    let mut dictionary = TermDictionary::new();
    let mut term_count = 0usize;

    for _ in 0..field_count {
        let xpath = cursor.read_u32()?;
        let field_terms = cursor.read_u32()? as usize;
        let fst_len = to_usize(cursor.read_u64()?)?;

        let fst_start = base + cursor.offset;
        cursor.take(fst_len)?;
        let fst = SegmentBytes::Mapped {
            mmap: Arc::clone(mmap),
            start: fst_start,
            end: fst_start + fst_len,
        };

        let metas_len = field_terms.checked_mul(TERM_META_LEN).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "dictionary term count overflows",
            )
        })?;
        let metas_start = base + cursor.offset;
        // fails on a bogus count instead of reading past the section
        cursor.take(metas_len)?;
        let metas = SegmentBytes::Mapped {
            mmap: Arc::clone(mmap),
            start: metas_start,
            end: metas_start + metas_len,
        };

        dictionary.insert_field(xpath, TermDict::from_parts(fst, metas)?);
        term_count += field_terms;
    }

    if term_count != (footer.term_count as usize) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dictionary term count mismatch",
        ));
    }

    Ok(dictionary)
}

/// The numeric section. Every column is a view into the mmap: opening reads only the 48-byte
/// field headers and copies nothing.
fn read_numeric_fields(map: &Arc<Mmap>, footer: &SegmentFooter) -> io::Result<NumericFields> {
    let section_bytes = section(
        map,
        footer.numeric_fields_offset,
        footer.numeric_fields_len,
        "numeric fields",
    )?;
    let field_count = read_u32_at(section_bytes, 0)?;
    let mut columns = ColumnReader {
        map,
        section_bytes,
        section_offset: to_usize(footer.numeric_fields_offset)?,
        position: 8, // field_count u32 + reserved u32
    };
    let mut fields = NumericFields::default();

    for _ in 0..field_count {
        let header = columns.take_bytes(NUMERIC_FIELD_HEADER_LENGTH)?;
        let xpath = read_u32_at(header, 0)?;
        let kind = header
            .get(4)
            .copied()
            .and_then(NumericKind::from_byte)
            .ok_or_else(|| invalid("unknown numeric field kind"))?;
        let flags = header.get(5).copied().unwrap_or_default();
        let point_count = to_usize(read_u64_at(header, 8)?)?;
        let slot_map = SlotMap {
            first_doc_id: read_u64_at(header, 16)?,
            doc_id_span: read_u64_at(header, 24)?,
            first_row_id: read_u64_at(header, 32)?,
            row_id_span: read_u64_at(header, 40)?,
        };

        let narrow_slots = flags & NUMERIC_NARROW_SLOTS != 0;
        if !slot_map.is_valid() || (narrow_slots && !slot_map.fits_in_u32()) {
            return Err(invalid("corrupt numeric slot map"));
        }
        if point_count > 0 && slot_map.slot_count() == 0 {
            return Err(invalid("numeric points without slots"));
        }

        let bkd_values = columns.take::<u64>(point_count)?;
        let bkd_slots = if narrow_slots {
            let slots = Slots::Narrow(columns.take::<u32>(point_count)?);
            columns.skip_to_eight_bytes();
            slots
        } else {
            Slots::Wide(columns.take::<u64>(point_count)?)
        };
        let bkd = Bkd::from_columns(bkd_values, bkd_slots).map_err(invalid)?;

        let doc_values = if flags & NUMERIC_DENSE != 0 {
            let slot_count = to_usize(slot_map.slot_count())?;
            // the writer only picks dense at ≥ 50 % full: a bigger span means a corrupt header
            if slot_count > point_count.saturating_mul(2) {
                return Err(invalid("dense numeric field larger than its points"));
            }
            DocValues::Dense {
                presence_bits: columns
                    .take::<u64>(to_usize(presence_word_count(slot_map.slot_count()))?)?,
                values_by_slot: columns.take::<u64>(slot_count)?,
                value_count: point_count,
            }
        } else {
            let record_words = point_count
                .checked_mul(2)
                .ok_or_else(|| invalid("numeric column length overflow"))?;
            DocValues::Sparse {
                records: columns.take::<u64>(record_words)?,
                block_first_slots: columns.take::<u64>(sparse_block_count(point_count))?,
            }
        };

        let field = NumericField::from_parts(kind, slot_map, bkd, doc_values).map_err(invalid)?;
        fields.insert_field(xpath, field);
    }

    Ok(fields)
}
/// The text section. Doc value columns are views into the mmap; the dictionary is copied.
fn read_text_fields(map: &Arc<Mmap>, footer: &SegmentFooter) -> io::Result<TextFields> {
    let section_bytes = section(
        map,
        footer.text_fields_offset,
        footer.text_fields_len,
        "text fields",
    )?;
    let field_count = read_u32_at(section_bytes, 0)?;
    let mut columns = ColumnReader {
        map,
        section_bytes,
        section_offset: to_usize(footer.text_fields_offset)?,
        position: 8,
    };
    let mut fields = TextFields::default();

    for _ in 0..field_count {
        let header = columns.take_bytes(TEXT_FIELD_HEADER_LENGTH)?;
        let xpath = read_u32_at(header, 0)?;
        let flags = header.get(4).copied().unwrap_or_default();
        let point_count = to_usize(read_u64_at(header, 8)?)?;
        let value_count = to_usize(read_u64_at(header, 16)?)?;
        let slot_map = SlotMap {
            first_doc_id: read_u64_at(header, 24)?,
            doc_id_span: read_u64_at(header, 32)?,
            first_row_id: read_u64_at(header, 40)?,
            row_id_span: read_u64_at(header, 48)?,
        };
        if !slot_map.is_valid() || (point_count > 0 && slot_map.slot_count() == 0) {
            return Err(invalid("corrupt text slot map"));
        }

        let value_ends = columns.take::<u64>(value_count)?;
        let value_bytes_length = to_usize(value_ends.as_slice().last().copied().unwrap_or(0))?;
        let value_text = columns.take::<u8>(value_bytes_length)?;
        columns.skip_to_eight_bytes();
        let dictionary = TextDictionary::from_columns(value_ends, value_text).map_err(invalid)?;

        let doc_values = if flags & TEXT_DENSE != 0 {
            let slot_count = to_usize(slot_map.slot_count())?;
            if slot_count > point_count.saturating_mul(2) {
                return Err(invalid("dense text field larger than its points"));
            }
            DocValues::Dense {
                presence_bits: columns
                    .take::<u64>(to_usize(presence_word_count(slot_map.slot_count()))?)?,
                values_by_slot: columns.take::<u64>(slot_count)?,
                value_count: point_count,
            }
        } else {
            let record_words = point_count
                .checked_mul(2)
                .ok_or_else(|| invalid("text column length overflow"))?;
            DocValues::Sparse {
                records: columns.take::<u64>(record_words)?,
                block_first_slots: columns.take::<u64>(sparse_block_count(point_count))?,
            }
        };

        fields.insert_field(
            xpath,
            TextField::from_parts(slot_map, dictionary, doc_values),
        );
    }
    Ok(fields)
}
/// Walks the numeric section handing out mapped columns. Each length is checked against the
/// section before anything is mapped, so a corrupt count fails instead of reading past it.
struct ColumnReader<'a> {
    map: &'a Arc<Mmap>,
    section_bytes: &'a [u8],
    /// file offset of the section
    section_offset: usize,
    /// position inside the section
    position: usize,
}

impl<'a> ColumnReader<'a> {
    fn take_bytes(&mut self, byte_length: usize) -> io::Result<&'a [u8]> {
        let past_section = || invalid("numeric column past its section");
        let end = self
            .position
            .checked_add(byte_length)
            .ok_or_else(past_section)?;
        let bytes = self
            .section_bytes
            .get(self.position..end)
            .ok_or_else(past_section)?;
        self.position = end;
        Ok(bytes)
    }

    fn take<T: Word>(&mut self, length: usize) -> io::Result<Column<T>> {
        let column_start = self.section_offset + self.position;
        let byte_length = length
            .checked_mul(T::BYTES)
            .ok_or_else(|| invalid("numeric column length overflow"))?;
        self.take_bytes(byte_length)?;
        Column::mapped(self.map, column_start, length)
            .ok_or_else(|| invalid("numeric column outside the segment or misaligned"))
    }

    /// Skips the zero padding after a u32 column.
    const fn skip_to_eight_bytes(&mut self) {
        self.position = self.position.next_multiple_of(8);
    }
}

fn read_bool_points(
    bytes: &[u8],
    footer: &SegmentFooter,
) -> io::Result<BTreeMap<XPathId, BoolField>> {
    let data = section(
        bytes,
        footer.bool_fields_offset,
        footer.bool_fields_len,
        "bool fields",
    )?;
    let mut cursor = Cursor::new(data);
    let count = cursor.read_u32()? as usize;
    let mut fields = BTreeMap::new();
    for _ in 0..count {
        let xpath = cursor.read_u32()?;
        let true_len = to_usize(cursor.read_u64()?)?;
        let true_ids = RoaringTreemap::deserialize_from(cursor.take(true_len)?)?;
        let false_len = to_usize(cursor.read_u64()?)?;
        let false_ids = RoaringTreemap::deserialize_from(cursor.take(false_len)?)?;
        fields.insert(
            xpath,
            BoolField {
                true_ids,
                false_ids,
            },
        );
    }
    Ok(fields)
}

#[timed(search)]
fn read_posting_list(bytes: &[u8], meta: TermMeta) -> io::Result<PostingList> {
    let mut postings = Vec::new();

    read_posting_list_into(bytes, meta, &mut postings)?;

    Ok(PostingList::from_sorted_with_max_weight(
        postings,
        meta.max_weight,
    ))
}

fn read_u32_at(bytes: &[u8], offset: usize) -> io::Result<u32> {
    array_at(bytes, offset)
        .map(u32::from_le_bytes)
        .ok_or_else(|| invalid("read past end of segment"))
}

fn read_u64_at(bytes: &[u8], offset: usize) -> io::Result<u64> {
    array_at(bytes, offset)
        .map(u64::from_le_bytes)
        .ok_or_else(|| invalid("read past end of segment"))
}

// the most basic cursor for reading bytes, kind of hate it to be honest
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn read_array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let array = array_at(self.bytes, self.offset)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected eof"))?;
        self.offset += N;
        Ok(array)
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        self.read_array().map(u8::from_le_bytes)
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        self.read_array().map(u32::from_le_bytes)
    }

    fn read_u64(&mut self) -> io::Result<u64> {
        self.read_array().map(u64::from_le_bytes)
    }

    fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let eof = || io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected eof");
        let end = self.offset.checked_add(len).ok_or_else(eof)?;
        let slice = self.bytes.get(self.offset..end).ok_or_else(eof)?;
        self.offset = end;
        Ok(slice)
    }
}
impl AggregationValues for DiskSegment {
    fn text_values(&self, xpath: XPathId) -> Option<&dyn TextValues> {
        self.text_fields
            .field(xpath)
            .map(|field| field as &dyn TextValues)
    }
    fn for_each_array_row(&self, visit: &mut dyn FnMut(DocId, XPathId)) {
        for row in self.array_row_index.rows() {
            visit(row.doc, row.array_xpath);
        }
    }
}
