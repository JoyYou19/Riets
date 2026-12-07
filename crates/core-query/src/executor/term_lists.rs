//! Reading posting lists: per term, per field, from this index or the prepared query.

use std::borrow::Cow;

use core_index::document::policy::ExactMode;
use core_index::posting::cursor::TermCursor;
use core_index::posting::{Posting, PostingCursor, PostingList};
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::{ArrayRowId, DocId, XPathId, exact_len_marker};
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::ast::PhraseTerm;
use crate::corpus_stats::{FieldTotals, LeafKey};
use crate::resolver::FieldCtx;
use crate::wand::{FieldTerms, FormRef, TermRef};

use super::QueryExecutor;
use super::rank::count_u32;

// One leaf query read in one field: the key its statistics are filed under, the field it was
// looked up in (the exact field for an exact match) and the postings it found.
pub(super) struct Leaf<'a> {
    pub(super) key: LeafKey,
    pub(super) xpath: XPathId,
    pub(super) postings: Cow<'a, PostingList>,
}

pub(super) enum ListSource<'a> {
    /// A list computed or already read (phrase, exact, prefix, a phrase form's words).
    Decoded(Cow<'a, PostingList>),
    /// A plain term in a field, opened as a cursor when it is used. `local` is how many
    /// documents of this index have it (metadata, nothing decoded).
    Term {
        term: String,
        xpath: XPathId,
        local: u32,
    },
}

impl ListSource<'_> {
    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Decoded(list) => list.is_empty(),
            Self::Term { local, .. } => *local == 0,
        }
    }

    /// A cursor over the list, with the largest weight in it.
    pub(super) fn open<'s, I: SearchIndex>(&'s self, index: &'s I) -> (TermCursor<'s>, u16) {
        match self {
            Self::Decoded(list) => (
                TermCursor::Slice(PostingCursor::new(list)),
                list.max_weight(),
            ),
            Self::Term { term, xpath, .. } => match index.term_cursor(term, *xpath) {
                Some(info) => (info.cursor, info.max_weight),
                None => (TermCursor::Empty, 0),
            },
        }
    }
}

pub(super) type LeafForms<'a> = Vec<(usize, FormLists<'a>)>;

pub(super) type FormCursors<'c> = (bool, Option<&'c Vec<u32>>, Vec<TermCursor<'c>>);

// One form of a query clause read in one field: its lists with the document frequency each is
// scored with (see `wand::FormRef`).
pub(super) struct FormLists<'a> {
    pub(super) xpath: XPathId,
    pub(super) lists: Vec<(ListSource<'a>, u32)>,
    pub(super) weight: u16,
    pub(super) any: bool,
    pub(super) phrase: Option<Vec<u32>>,
}

impl FormLists<'_> {
    /// The form as WAND reads it, counting for searched field number `field`.
    pub(super) fn as_ref<'s, I: SearchIndex>(&'s self, index: &'s I, field: usize) -> FormRef<'s> {
        FormRef {
            xpath: self.xpath,
            field,
            lists: self
                .lists
                .iter()
                .map(|(source, doc_freq)| {
                    let (cursor, max_weight) = source.open(index);
                    TermRef {
                        cursor,
                        doc_freq: *doc_freq,
                        max_weight,
                    }
                })
                .collect(),
            weight: self.weight,
            any: self.any,
            phrase: self.phrase.clone(),
        }
    }
}

impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    //row-keyed postings are per element/row fold a hit onto its document
    pub(super) fn fold_to_doc(&self, ctx: FieldCtx, id: DocId) -> Option<DocId> {
        if ctx.row_keyed {
            self.index.doc_of_row(ArrayRowId::from_raw(id))
        } else {
            Some(id)
        }
    }

    pub(super) fn field_totals(&self, xpath: XPathId) -> FieldTotals {
        FieldTotals {
            doc_count: self.index.doc_count(xpath),
            total_doc_len: self.index.total_doc_len(xpath),
        }
    }

    pub(super) fn leaf_doc_freq(&self, xpath: XPathId, key: &LeafKey, local: usize) -> u32 {
        self.corpus
            .and_then(|corpus| corpus.doc_freq(xpath, key))
            .unwrap_or_else(|| count_u32(local))
    }

    #[timed(search)]
    pub(super) fn fetch_term_list(
        &self,
        term: &str,
        xpath: XPathId,
    ) -> (Cow<'a, PostingList>, u32) {
        let key = LeafKey::Term(term.to_owned());
        let (postings, local_doc_freq) =
            if let Some(list) = self.prepared.and_then(|p| p.list(xpath, &key)) {
                (Cow::Borrowed(list), count_u32(list.len()))
            } else {
                let found = self.index.lookup_term(term, xpath);
                (Cow::Owned(found.postings), found.doc_freq)
            };
        let doc_freq = self.leaf_doc_freq(xpath, &key, local_doc_freq as usize);
        (postings, doc_freq)
    }

    /// How many documents of this index have `term` in `xpath`, from metadata.
    pub(super) fn local_doc_freq(&self, term: &str, xpath: XPathId) -> u32 {
        if term.is_empty() {
            0
        } else {
            self.index.doc_freq(term, xpath)
        }
    }

    /// The document frequency `term` is scored with: the whole search's when known.
    pub(super) fn term_doc_freq(&self, term: &str, xpath: XPathId) -> u32 {
        let local = self.local_doc_freq(term, xpath);
        self.leaf_doc_freq(xpath, &LeafKey::Term(term.to_owned()), local as usize)
    }

    /// `term` as a form list, read through a cursor when used.
    pub(super) fn term_source(&self, term: &str, xpath: XPathId) -> (ListSource<'a>, u32) {
        let local = self.local_doc_freq(term, xpath);
        let doc_freq = self.leaf_doc_freq(xpath, &LeafKey::Term(term.to_owned()), local as usize);
        (
            ListSource::Term {
                term: term.to_owned(),
                xpath,
                local,
            },
            doc_freq,
        )
    }

    /// A cursor over `term` in `xpath`; `Empty` when no document has it.
    pub(super) fn open_term_cursor(&self, term: &str, xpath: XPathId) -> TermCursor<'a> {
        if term.is_empty() {
            return TermCursor::Empty;
        }
        let index: &'a I = self.index;
        index
            .term_cursor(term, xpath)
            .map_or(TermCursor::Empty, |info| info.cursor)
    }

    /// A cursor over `term` in `xpath`, with the document frequency it is scored with.
    fn open_term(&self, term: &str, xpath: XPathId) -> Option<TermRef<'a>> {
        if term.is_empty() {
            return None;
        }
        let index: &'a I = self.index;
        let info = index.term_cursor(term, xpath)?;
        let key = LeafKey::Term(term.to_owned());
        let doc_freq = self.leaf_doc_freq(xpath, &key, info.doc_freq as usize);
        Some(TermRef {
            cursor: info.cursor,
            doc_freq,
            max_weight: info.max_weight,
        })
    }

    /// Cursors for every term in every field. With `require_all` (a conjunction) a field
    /// missing any term gets no terms, so it cannot match.
    pub(super) fn open_field_terms(
        &self,
        terms: &[&str],
        xpaths: &[XPathId],
        require_all: bool,
    ) -> Vec<FieldTerms<'a>> {
        xpaths
            .iter()
            .map(|&xpath| {
                let opened = terms.iter().map(|term| self.open_term(term, xpath));
                let terms = if require_all {
                    opened.collect::<Option<Vec<_>>>().unwrap_or_default()
                } else {
                    opened.flatten().collect()
                };
                FieldTerms { xpath, terms }
            })
            .collect()
    }

    pub(super) fn exact_token(token: &str, mode: ExactMode) -> String {
        if mode.lowercases() {
            token.to_lowercase()
        } else {
            token.to_owned()
        }
    }

    /// The exact-field phrase: marker + whitespace tokens, in order.
    pub(super) fn exact_field_terms(raw: &str, mode: ExactMode) -> Option<Vec<PhraseTerm>> {
        let raw = Self::exact_text(raw);
        let tokens: Vec<&str> = raw.split_whitespace().collect();
        if tokens.is_empty() {
            return None;
        }

        let mut terms = Vec::with_capacity(tokens.len() + 1);
        terms.push(PhraseTerm {
            text: exact_len_marker(tokens.len()),
            offset: 0,
        });
        for (index, token) in tokens.iter().enumerate() {
            terms.push(PhraseTerm {
                text: Self::exact_token(token, mode),
                offset: u32::try_from(index + 1).unwrap_or(u32::MAX),
            });
        }
        Some(terms)
    }
}

pub(super) fn posting_ids(postings: &PostingList) -> RoaringTreemap {
    RoaringTreemap::from_sorted_iter(postings.items().iter().map(|p| p.doc_id)).unwrap_or_default()
}

/// The postings of `docs` (sorted ascending) read through `cursor`, positions included.
pub(super) fn postings_of_cursor(mut cursor: TermCursor<'_>, docs: &[DocId]) -> PostingList {
    let mut items = Vec::new();
    let mut positions = Vec::new();
    for &doc in docs {
        cursor.advance_to(doc);
        match cursor.doc_id() {
            None => {
                break;
            }
            Some(found) if found == doc => {
                if cursor.positions_into(&mut positions).is_ok() {
                    items.push(Posting::with_weight(
                        doc,
                        positions.clone(),
                        cursor.weight(),
                    ));
                }
            }
            Some(_) => {}
        }
    }
    PostingList::from_sorted(items)
}
