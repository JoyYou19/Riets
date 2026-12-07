//! Which terms matched where in a document, for highlighting.

use std::borrow::Cow;

use core_index::fuzzy::select_expansions;
use core_index::posting::{Posting, PostingList};
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::{ArrayRowId, DocId, XPathId, position_span, position_start};
use core_timing::timed;

use crate::MatchedTerm;
use crate::ast::{PhraseTerm, Query};
use crate::resolver::FieldCtx;

use super::QueryExecutor;
use super::evaluate::ctx_supports;
use super::fuzzy::{blended_doc_freq, fuzzy_options};
use super::rank::slot_of;

impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    #[timed(highlight)]
    #[must_use]
    pub fn matched_terms(
        &self,
        query: &Query,
        docs: &[DocId],
        ctxs: &[FieldCtx],
    ) -> Vec<Vec<MatchedTerm>> {
        // sorted by doc id: cursors only move forward, and row lookups binary search it
        let mut page: Vec<(DocId, usize)> = docs
            .iter()
            .copied()
            .enumerate()
            .map(|(slot, doc)| (doc, slot))
            .collect();
        page.sort_unstable_by_key(|&(doc, _)| doc);
        let mut out = vec![Vec::new(); docs.len()];
        self.collect_matched(query, &page, ctxs, &mut out);
        out
    }

    #[timed(highlight)]
    fn collect_matched(
        &self,
        query: &Query,
        page: &[(DocId, usize)],
        ctxs: &[FieldCtx],
        out: &mut [Vec<MatchedTerm>],
    ) {
        match query {
            //these shouldnt henerate matched highlights
            Query::Term(_) | Query::Prefix(_) | Query::Wildcard(_) => {
                for &ctx in ctxs {
                    if !ctx_supports(query, ctx) {
                        continue;
                    }
                    if ctx.row_keyed {
                        self.push_row_matches(query, page, ctx, out);
                    } else if let Query::Term(term) = query {
                        let weight = crate::bm25::bm25_idf(
                            self.term_doc_freq(term, ctx.xpath),
                            self.stats().doc_count(ctx.xpath),
                        );
                        // one cursor pass for the whole page
                        let postings = self.posting_for(term, ctx.xpath, page);
                        for &(_, slot) in page {
                            Self::push_leaf_matches(
                                postings.get(slot).and_then(Option::as_ref),
                                ctx.xpath,
                                weight,
                                out,
                                slot,
                                false,
                            );
                        }
                    } else if let Some(leaf) = self.leaf(query, ctx) {
                        // the pattern is expanded once, not once per hit
                        let doc_freq =
                            self.leaf_doc_freq(leaf.xpath, &leaf.key, leaf.postings.len());
                        let weight =
                            crate::bm25::bm25_idf(doc_freq, self.stats().doc_count(leaf.xpath));
                        let items = leaf.postings.items();
                        for &(doc_id, slot) in page {
                            let posting = items
                                .binary_search_by_key(&doc_id, |p| p.doc_id)
                                .ok()
                                .and_then(|i| items.get(i));
                            Self::push_leaf_matches(posting, ctx.xpath, weight, out, slot, false);
                        }
                    }
                }
            }
            Query::Exact(raw) => {
                self.collect_exact_matches(raw, page, ctxs, out);
            }
            Query::ExactField(raw) => {
                self.collect_exact_field_matches(raw, page, ctxs, out);
            }
            Query::Phrase(terms) => {
                for &ctx in ctxs {
                    if !ctx.searchable {
                        continue;
                    }
                    if ctx.row_keyed {
                        self.collect_phrase_row_keyed(terms, page, ctx, out);
                    } else {
                        self.collect_phrase(terms, page, ctx.xpath, out);
                    }
                }
            }
            Query::Fuzzy(raw, fuzziness, fuzzy_spec) => {
                let words = self.fuzzy_words(raw);
                for &ctx in ctxs {
                    if !ctx.searchable {
                        continue;
                    }
                    let doc_count = self.stats().doc_count(ctx.xpath);
                    for word in &words {
                        let opts = fuzzy_options(word, *fuzziness, *fuzzy_spec);
                        let candidates = self
                            .fuzzy_candidates(word, ctx.xpath, opts)
                            .into_iter()
                            .map(|e| (e.term, e.edits, e.doc_freq));
                        // expansions are chosen once per word, not once per hit
                        let expansions =
                            select_expansions(word, candidates, fuzzy_spec.max_expansions);
                        let blended = blended_doc_freq(&expansions);
                        for expansion in expansions {
                            let weight = crate::bm25::bm25_idf(blended, doc_count)
                                * crate::bm25::fuzzy_decay(expansion.edits);
                            if ctx.row_keyed {
                                let list = self.index.lookup(&expansion.term, ctx.xpath);
                                for posting in list.items() {
                                    if posting.positions.is_empty() {
                                        continue;
                                    }
                                    let row = ArrayRowId::from_raw(posting.doc_id);
                                    let Some(doc) = self.index.doc_of_row(row) else {
                                        continue;
                                    };
                                    let Some(slot) = slot_of(page, doc) else {
                                        continue;
                                    };
                                    if let Some(matches) = out.get_mut(slot) {
                                        matches.push(MatchedTerm {
                                            xpath: ctx.xpath,
                                            row_id: Some(row),
                                            row_path: Vec::new(),
                                            positions: posting.positions.to_vec(),
                                            offsets: posting.offsets.to_vec(),
                                            weight,
                                            exact: false,
                                        });
                                    }
                                }
                            } else {
                                let postings = self.posting_for(&expansion.term, ctx.xpath, page);
                                for &(_, slot) in page {
                                    Self::push_leaf_matches(
                                        postings.get(slot).and_then(Option::as_ref),
                                        ctx.xpath,
                                        weight,
                                        out,
                                        slot,
                                        false,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            Query::Wand(children)
            | Query::And(children)
            | Query::Or(children)
            | Query::SameElement(children) => {
                for child in children {
                    self.collect_matched(child, page, ctxs, out);
                }
            }
            Query::Synonym(forms) => {
                for form in forms {
                    self.collect_matched(&form.query, page, ctxs, out);
                }
            }
            //these kind of dont procude highlightable-shit
            Query::Range(_) | Query::Bool(_) | Query::MatchAll | Query::Not(_) => {}
        }
    }

    fn push_leaf_matches(
        posting: Option<&Posting>,
        xpath: XPathId,
        weight: f32,
        out: &mut [Vec<MatchedTerm>],
        slot: usize,
        exact: bool,
    ) {
        if let Some(p) = posting
            && !p.positions.is_empty()
            && let Some(matches) = out.get_mut(slot)
        {
            matches.push(MatchedTerm {
                xpath,
                row_id: None,
                positions: p.positions.to_vec(),
                row_path: Vec::new(),
                weight,
                offsets: p.offsets.to_vec(),
                exact,
            });
        }
    }

    //row-keyed postings have array_row_id we need to match it to the correct dovument
    #[timed(highlight)]
    fn push_row_matches(
        &self,
        query: &Query,
        page: &[(DocId, usize)],
        ctx: FieldCtx,
        out: &mut [Vec<MatchedTerm>],
    ) {
        let Some(leaf) = self.leaf(query, ctx) else {
            return;
        };
        //compute the relavance same as search with bm25
        let doc_freq = self.leaf_doc_freq(leaf.xpath, &leaf.key, leaf.postings.len());
        let weight = crate::bm25::bm25_idf(doc_freq, self.stats().doc_count(leaf.xpath));

        for posting in leaf.postings.items() {
            if posting.positions.is_empty() {
                continue;
            }
            let row = ArrayRowId::from_raw(posting.doc_id);
            let Some(doc) = self.index.doc_of_row(row) else {
                continue;
            };
            // the page is sorted by doc id, so the slot is a binary search away
            let Some(slot) = slot_of(page, doc) else {
                continue;
            };
            let Some(matches) = out.get_mut(slot) else {
                continue;
            };
            matches.push(MatchedTerm {
                xpath: ctx.xpath,
                row_id: Some(row),
                row_path: Vec::new(),
                positions: posting.positions.to_vec(),
                weight,
                offsets: posting.offsets.to_vec(),
                exact: false,
            });
        }
    }

    //kind of stupid that we need this, but a phrase match needs to return offsets as a single byte span
    //not multiple ones
    fn push_phrase_matches(
        terms: &[PhraseTerm],
        xpath: XPathId,
        row_id: Option<ArrayRowId>,
        weight: f32,
        word_postings: &[Option<Posting>],
        out: &mut Vec<MatchedTerm>,
    ) {
        let Some(postings) = word_postings
            .iter()
            .map(Option::as_ref)
            .collect::<Option<Vec<&Posting>>>()
        else {
            return;
        };
        let (Some(&first), Some(&last)) = (postings.first(), postings.last()) else {
            return;
        };
        let position_lists: Vec<&[u32]> = postings
            .iter()
            .map(|posting| posting.positions.as_slice())
            .collect();
        let Some((first_list, later_lists)) = position_lists.split_first() else {
            return;
        };
        let phrase_offsets: Vec<u32> = terms.iter().map(|t| t.offset).collect();
        let has_offsets = !first.offsets.is_empty();

        for &first_pos in *first_list {
            let mut matched: Vec<u32> = Vec::with_capacity(terms.len());
            matched.push(first_pos);
            let mut next = position_start(first_pos) + position_span(first_pos);
            let mut ok = true;

            for (list, pair) in later_lists.iter().zip(phrase_offsets.windows(2)) {
                let gap = match pair {
                    [previous, current] => current.saturating_sub(*previous).saturating_sub(1),
                    _ => 0,
                };
                let want = next + gap;
                let at = list.partition_point(|&p| position_start(p) < want);
                match list.get(at) {
                    Some(&p) if position_start(p) == want => {
                        matched.push(p);
                        next = want + position_span(p);
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                continue;
            }

            if has_offsets {
                let (Some(&first_enc), Some(&last_enc)) = (matched.first(), matched.last()) else {
                    continue;
                };
                let (start, _) =
                    Self::offset_for(&first.positions, &first.offsets, position_start(first_enc))
                        .unwrap_or((0, 0));
                let (_, end) =
                    Self::offset_for(&last.positions, &last.offsets, position_start(last_enc))
                        .unwrap_or((0, 0));
                out.push(MatchedTerm {
                    xpath,
                    positions: Vec::new(),
                    row_path: Vec::new(),
                    row_id,
                    weight,
                    offsets: vec![(start, end)],
                    exact: false,
                });
            } else {
                out.push(MatchedTerm {
                    xpath,
                    row_id,
                    row_path: Vec::new(),
                    positions: matched,
                    weight,
                    offsets: Vec::new(),
                    exact: false,
                });
            }
        }
    }

    fn collect_exact_matches(
        &self,
        raw: &str,
        page: &[(DocId, usize)],
        ctxs: &[FieldCtx],
        out: &mut [Vec<MatchedTerm>],
    ) {
        let raw = Self::exact_text(raw);
        let mut unique: Vec<&str> = Vec::new();
        for token in raw.split_whitespace() {
            if !unique.contains(&token) {
                unique.push(token);
            }
        }

        for &ctx in ctxs {
            let (Some(xpath), Some(mode)) = (ctx.exact_xpath, ctx.exact) else {
                continue;
            };
            for token in &unique {
                let term = Self::exact_token(token, mode);
                let weight = crate::bm25::bm25_idf(
                    self.term_doc_freq(&term, xpath),
                    self.stats().doc_count(xpath),
                );

                if ctx.row_keyed {
                    let list = self.index.lookup(&term, xpath);
                    for posting in list.items() {
                        if posting.positions.is_empty() {
                            continue;
                        }
                        let row = ArrayRowId::from_raw(posting.doc_id);
                        let Some(doc) = self.index.doc_of_row(row) else {
                            continue;
                        };
                        let Some(slot) = slot_of(page, doc) else {
                            continue;
                        };
                        if let Some(matches) = out.get_mut(slot) {
                            matches.push(MatchedTerm {
                                xpath: ctx.xpath,
                                row_id: Some(row),
                                row_path: Vec::new(),
                                positions: posting.positions.to_vec(),
                                offsets: posting.offsets.to_vec(),
                                weight,
                                exact: true,
                            });
                        }
                    }
                } else {
                    let postings = self.posting_for(&term, xpath, page);
                    for &(_, slot) in page {
                        Self::push_leaf_matches(
                            postings.get(slot).and_then(Option::as_ref),
                            ctx.xpath,
                            weight,
                            out,
                            slot,
                            true,
                        );
                    }
                }
            }
        }
    }

    fn collect_exact_field_matches(
        &self,
        raw: &str,
        page: &[(DocId, usize)],
        ctxs: &[FieldCtx],
        out: &mut [Vec<MatchedTerm>],
    ) {
        for &ctx in ctxs {
            let (Some(xpath), Some(mode)) = (ctx.exact_xpath, ctx.exact) else {
                continue;
            };
            let Some(terms) = Self::exact_field_terms(raw, mode) else {
                continue;
            };
            // terms[0] is the marker; the rest are the user's tokens
            let query_terms = &terms[1..];
            if query_terms.is_empty() {
                continue;
            }

            for posting in self.exact_field_postings(raw, ctx) {
                if posting.positions.is_empty() {
                    continue;
                }

                if ctx.row_keyed {
                    // the row is the whole element; highlight all its query tokens
                    let row = ArrayRowId::from_raw(posting.doc_id);
                    let Some(doc) = self.index.doc_of_row(row) else {
                        continue;
                    };
                    let Some(slot) = slot_of(page, doc) else {
                        continue;
                    };
                    for term in query_terms {
                        let list = self.index.lookup(&term.text, xpath);
                        let Some(token_posting) =
                            list.items().iter().find(|p| p.doc_id == posting.doc_id)
                        else {
                            continue;
                        };
                        if token_posting.positions.is_empty() {
                            continue;
                        }
                        let weight = crate::bm25::bm25_idf(
                            self.term_doc_freq(&term.text, xpath),
                            self.stats().doc_count(xpath),
                        );
                        if let Some(matches) = out.get_mut(slot) {
                            matches.push(MatchedTerm {
                                xpath: ctx.xpath,
                                row_id: Some(row),
                                row_path: Vec::new(),
                                positions: token_posting.positions.to_vec(),
                                offsets: token_posting.offsets.to_vec(),
                                weight,
                                exact: true,
                            });
                        }
                    }
                } else {
                    let Some(slot) = slot_of(page, posting.doc_id) else {
                        continue;
                    };

                    // Phrase postings carry the marker positions. Each marker is one
                    // matched element; its tokens are marker+1 ..= marker+n.
                    let span = u32::try_from(query_terms.len()).unwrap_or(u32::MAX);
                    for term in query_terms {
                        let list = self.index.lookup(&term.text, xpath);
                        let Some(token_posting) =
                            list.items().iter().find(|p| p.doc_id == posting.doc_id)
                        else {
                            continue;
                        };
                        if token_posting.positions.is_empty() {
                            continue;
                        }

                        let mut positions = Vec::new();
                        let mut offsets = Vec::new();
                        for (index, position) in token_posting.positions.iter().enumerate() {
                            let start = position_start(*position);
                            let inside_element = posting.positions.iter().any(|marker| {
                                let marker = position_start(*marker);
                                start > marker && start <= marker.saturating_add(span)
                            });
                            if inside_element {
                                positions.push(*position);
                                if let Some(offset) = token_posting.offsets.get(index) {
                                    offsets.push(*offset);
                                }
                            }
                        }
                        if positions.is_empty() {
                            continue;
                        }

                        let weight = crate::bm25::bm25_idf(
                            self.term_doc_freq(&term.text, xpath),
                            self.stats().doc_count(xpath),
                        );
                        if let Some(matches) = out.get_mut(slot) {
                            matches.push(MatchedTerm {
                                xpath: ctx.xpath,
                                row_id: None,
                                row_path: Vec::new(),
                                positions,
                                offsets,
                                weight,
                                exact: true,
                            });
                        }
                    }
                }
            }
        }
    }

    fn collect_phrase(
        &self,
        terms: &[PhraseTerm],
        page: &[(DocId, usize)],
        xpath: XPathId,
        out: &mut [Vec<MatchedTerm>],
    ) {
        if terms.is_empty() {
            return;
        }
        let doc_count = self.stats().doc_count(xpath);
        let mut weight = 0.0f32; // maybe int
        let mut by_word: Vec<Vec<Option<Posting>>> = terms
            .iter()
            .map(|t| {
                weight += crate::bm25::bm25_idf(self.term_doc_freq(&t.text, xpath), doc_count);
                self.posting_for(&t.text, xpath, page)
            })
            .collect();
        for &(_, slot) in page {
            let word_postings: Vec<Option<Posting>> = by_word
                .iter_mut()
                .map(|word| word.get_mut(slot).and_then(Option::take))
                .collect();
            if let Some(matches) = out.get_mut(slot) {
                Self::push_phrase_matches(terms, xpath, None, weight, &word_postings, matches);
            }
        }
    }

    fn collect_phrase_row_keyed(
        &self,
        terms: &[PhraseTerm],
        page: &[(DocId, usize)],
        ctx: FieldCtx,
        out: &mut [Vec<MatchedTerm>],
    ) {
        if terms.is_empty() {
            return;
        }
        let xpath = ctx.xpath;
        let doc_count = self.stats().doc_count(xpath);
        let lists: Vec<(Cow<'a, PostingList>, u32)> = terms
            .iter()
            .map(|t| self.fetch_term_list(&t.text, xpath))
            .collect();
        let weight: f32 = lists
            .iter()
            .map(|(_, df)| crate::bm25::bm25_idf(*df, doc_count))
            .sum();
        let Some((first_list, _)) = lists.first() else {
            return;
        };

        for posting in first_list.items() {
            let row_id = posting.doc_id;
            let Some(doc) = self.index.doc_of_row(ArrayRowId::from_raw(row_id)) else {
                continue;
            };
            let Some(slot) = slot_of(page, doc) else {
                continue;
            };
            let word_postings: Vec<Option<Posting>> = terms
                .iter()
                .map(|t| {
                    self.posting_for(&t.text, xpath, &[(row_id, 0)])
                        .pop()
                        .flatten()
                })
                .collect();
            if let Some(matches) = out.get_mut(slot) {
                Self::push_phrase_matches(
                    terms,
                    xpath,
                    Some(ArrayRowId::from_raw(row_id)),
                    weight,
                    &word_postings,
                    matches,
                );
            }
        }
    }
}
