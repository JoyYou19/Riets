//! `$exact` lookups: whole-value matches of a field.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use core_index::document::policy::ExactMode;
use core_index::posting::cursor::TermCursor;
use core_index::posting::{Posting, PostingList};
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::{DocId, XPathId, position_start};
use roaring::RoaringTreemap;

use crate::ast::Query;
use crate::resolver::FieldCtx;
use crate::{ScoredPosting, SearchHit, rank_order};

use super::QueryExecutor;
use super::rank::search_hit_from_scored;
use super::term_lists::postings_of_cursor;

impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    pub(super) fn exact_text(raw: &str) -> &str {
        let raw = raw.trim();
        raw.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(raw)
    }

    /// Adds one field's score for a token to the document's entry.
    fn add_exact_hit(docs: &mut HashMap<DocId, ScoredPosting>, hit: ScoredPosting) {
        match docs.entry(hit.doc_id) {
            Entry::Vacant(slot) => {
                slot.insert(hit);
            }
            Entry::Occupied(mut slot) => {
                let known = slot.get_mut();
                known.score = known.score.saturating_add(hit.score);
                known.matched_terms = known.matched_terms.saturating_add(hit.matched_terms);
                known.density = known.density.max(hit.density);
            }
        }
    }

    /// `exact`: every whitespace token in some exact field. The rarest token is read in full;
    /// every other token only for the documents that still hold all tokens before it.
    pub(super) fn exact_scored(&self, raw: &str, ctxs: &[FieldCtx]) -> Vec<ScoredPosting> {
        let raw = Self::exact_text(raw);
        let mut unique: Vec<&str> = Vec::new();
        //remove duplicate tokens
        for token in raw.split_whitespace() {
            if !unique.contains(&token) {
                unique.push(token);
            }
        }
        if unique.is_empty() {
            return Vec::new();
        }

        let exact_ctxs: Vec<(FieldCtx, XPathId, ExactMode)> = ctxs
            .iter()
            .filter_map(|&ctx| Some((ctx, ctx.exact_xpath?, ctx.exact?)))
            .collect();
        if exact_ctxs.is_empty() {
            return Vec::new();
        }

        // rarest first: a token no document has ends the search before anything is read
        let mut ordered: Vec<(&str, u64)> = Vec::with_capacity(unique.len());
        for token in unique {
            let count: u64 = exact_ctxs
                .iter()
                .map(|&(_, xpath, mode)| {
                    u64::from(self.term_doc_freq(&Self::exact_token(token, mode), xpath))
                })
                .sum();
            if count == 0 {
                return Vec::new();
            }
            ordered.push((token, count));
        }
        ordered.sort_by_key(|&(_, count)| count);

        let synthetic_of = |ctx: FieldCtx, xpath: XPathId| FieldCtx {
            xpath,
            exact_xpath: None,
            row_keyed: ctx.row_keyed,
            searchable: true,
            exact: None,
            limits: ctx.limits,
        };

        let Some(((first, _), rest)) = ordered.split_first() else {
            return Vec::new();
        };

        // the rarest token, read in full
        let mut merged: HashMap<DocId, ScoredPosting> = HashMap::new();
        for &(ctx, xpath, mode) in &exact_ctxs {
            let term = Self::exact_token(first, mode);
            for hit in self.score_leaf(&Query::Term(term), &[synthetic_of(ctx, xpath)], &[]) {
                Self::add_exact_hit(&mut merged, hit);
            }
        }
        if merged.is_empty() {
            return Vec::new();
        }

        // every other token, only on the documents still in the running
        let stats = self.stats();
        let mut doc_len: HashMap<DocId, Option<u32>> = HashMap::new();
        let mut scored: Vec<ScoredPosting> = Vec::new();
        for &(token, _) in rest {
            let mut candidates: Vec<DocId> = merged.keys().copied().collect();
            // the cursor only moves forward
            candidates.sort_unstable();

            let mut token_docs: HashMap<DocId, ScoredPosting> = HashMap::new();
            for &(ctx, xpath, mode) in &exact_ctxs {
                let term = Self::exact_token(token, mode);
                if ctx.row_keyed {
                    // postings are rows, not documents: read the whole list as before
                    for hit in self.score_leaf(&Query::Term(term), &[synthetic_of(ctx, xpath)], &[])
                    {
                        Self::add_exact_hit(&mut token_docs, hit);
                    }
                    continue;
                }
                let list = postings_of_cursor(self.open_term_cursor(&term, xpath), &candidates);
                if list.is_empty() {
                    continue;
                }
                scored.clear();
                doc_len.clear();
                crate::bm25::score_term_into(
                    &stats,
                    &list,
                    xpath,
                    self.term_doc_freq(&term, xpath),
                    &mut doc_len,
                    &mut scored,
                );
                for hit in scored.clone() {
                    Self::add_exact_hit(&mut token_docs, hit);
                }
            }

            merged.retain(|doc, _| token_docs.contains_key(doc));
            for (doc, hit) in &mut merged {
                if let Some(other) = token_docs.get(doc) {
                    hit.score = hit.score.saturating_add(other.score);
                    hit.matched_terms = hit.matched_terms.saturating_add(other.matched_terms);
                    hit.density = hit.density.max(other.density);
                }
            }
            if merged.is_empty() {
                return Vec::new();
            }
        }

        merged.into_values().collect()
    }

    //Filter-mode `exact`: document ids only.
    //Filter-mode `exact`: document ids only. Rarest token first; stops as soon as nothing is left.
    pub(super) fn exact_docs(
        &self,
        raw: &str,
        ctxs: &[FieldCtx],
        restrict: Option<&RoaringTreemap>,
    ) -> RoaringTreemap {
        let raw = Self::exact_text(raw);
        let mut unique: Vec<&str> = Vec::new();
        for token in raw.split_whitespace() {
            if !unique.contains(&token) {
                unique.push(token);
            }
        }

        let exact_ctxs: Vec<(FieldCtx, XPathId, ExactMode)> = ctxs
            .iter()
            .filter_map(|&ctx| Some((ctx, ctx.exact_xpath?, ctx.exact?)))
            .collect();
        if unique.is_empty() || exact_ctxs.is_empty() {
            return RoaringTreemap::new();
        }

        let mut ordered: Vec<(&str, u64)> = Vec::with_capacity(unique.len());
        for token in unique {
            let count: u64 = exact_ctxs
                .iter()
                .map(|&(_, xpath, mode)| {
                    u64::from(self.term_doc_freq(&Self::exact_token(token, mode), xpath))
                })
                .sum();
            if count == 0 {
                return RoaringTreemap::new();
            }
            ordered.push((token, count));
        }
        ordered.sort_by_key(|&(_, count)| count);

        let mut result: Option<RoaringTreemap> = None;
        for (token, _) in ordered {
            let mut docs = RoaringTreemap::new();
            for &(ctx, xpath, mode) in &exact_ctxs {
                let term = Self::exact_token(token, mode);
                let mut ids = RoaringTreemap::new();
                self.index.doc_ids_into(&term, xpath, &mut ids);
                if ctx.row_keyed {
                    // row ids: fold each onto its document
                    for row in &ids {
                        if let Some(doc) = self.fold_to_doc(ctx, row) {
                            docs.insert(doc);
                        }
                    }
                } else {
                    docs |= ids;
                }
            }
            if let Some(limit) = restrict {
                docs &= limit;
            }
            if docs.is_empty() {
                return RoaringTreemap::new();
            }
            let next = match result {
                Some(current) => current & docs,
                None => docs,
            };
            if next.is_empty() {
                return RoaringTreemap::new();
            }
            result = Some(next);
        }
        result.unwrap_or_default()
    }

    /// `exact-field`: whole value/element as marker + token phrase.
    pub(super) fn exact_field_scored(&self, raw: &str, ctxs: &[FieldCtx]) -> Vec<ScoredPosting> {
        let mut best: HashMap<DocId, ScoredPosting> = HashMap::new();

        for &ctx in ctxs {
            let Some(exact_xpath) = ctx.exact_xpath else {
                continue;
            };
            let postings = self.exact_field_postings(raw, ctx);
            if postings.is_empty() {
                continue;
            }

            let list = PostingList::from_items(postings);
            let mut doc_len = HashMap::new();
            let mut scored = Vec::new();
            crate::bm25::score_term_into(
                &self.stats(),
                &list,
                exact_xpath,
                u32::try_from(list.len()).unwrap_or(u32::MAX),
                &mut doc_len,
                &mut scored,
            );

            for mut hit in scored {
                let Some(doc) = self.fold_to_doc(ctx, hit.doc_id) else {
                    continue;
                };
                hit.doc_id = doc;
                match best.entry(doc) {
                    Entry::Vacant(slot) => {
                        slot.insert(hit);
                    }
                    Entry::Occupied(slot) => {
                        if hit.score > slot.get().score {
                            *slot.into_mut() = hit;
                        }
                    }
                }
            }
        }
        best.into_values().collect()
    }

    pub(super) fn exact_field_docs(
        &self,
        raw: &str,
        ctxs: &[FieldCtx],
        restrict: Option<&RoaringTreemap>,
    ) -> RoaringTreemap {
        let mut docs_out = RoaringTreemap::new();
        for &ctx in ctxs {
            for posting in self.exact_field_postings(raw, ctx) {
                let Some(doc) = self.fold_to_doc(ctx, posting.doc_id) else {
                    continue;
                };
                if restrict.is_none_or(|r| r.contains(doc)) {
                    docs_out.insert(doc);
                }
            }
        }
        docs_out
    }

    pub(super) fn exact_hits(
        &self,
        raw: &str,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
    ) -> Vec<SearchHit> {
        let mut hits: Vec<SearchHit> = self
            .exact_scored(raw, ctxs)
            .into_iter()
            .filter(|p| restrict.is_none_or(|r| r.contains(p.doc_id)))
            .map(|p| search_hit_from_scored(&p))
            .collect();
        hits.sort_unstable_by(rank_order);
        hits.truncate(k);
        hits
    }

    /// `exact-field` postings in one field: the length marker, then each token at its place
    /// after it. Every list is read through a cursor from the rarest one; positions are read
    /// only where the marker and every token are on the same posting.
    pub(super) fn exact_field_postings(&self, raw: &str, ctx: FieldCtx) -> Vec<Posting> {
        let (Some(xpath), Some(mode)) = (ctx.exact_xpath, ctx.exact) else {
            return Vec::new();
        };
        let Some(terms) = Self::exact_field_terms(raw, mode) else {
            return Vec::new();
        };
        // terms[0] is the marker, terms[1..] the tokens in order
        if terms.len() < 2 {
            return Vec::new();
        }

        // every list with its count; one nobody has ends it before anything is read
        let mut order: Vec<(usize, u32)> = Vec::with_capacity(terms.len());
        for (index, term) in terms.iter().enumerate() {
            let count = self.term_doc_freq(&term.text, xpath);
            if count == 0 {
                return Vec::new();
            }
            order.push((index, count));
        }
        // rarest first: it drives the walk, the others only jump to its postings
        order.sort_by_key(|&(_, count)| count);

        let mut cursors: Vec<TermCursor<'a>> = terms
            .iter()
            .map(|term| self.open_term_cursor(&term.text, xpath))
            .collect();

        let mut out = Vec::new();
        let mut marker_positions: Vec<u32> = Vec::new();
        let mut token_positions: Vec<Vec<u32>> = vec![Vec::new(); terms.len() - 1];
        let mut offsets: Vec<(u32, u32)> = Vec::new();

        let Some(&(driver, _)) = order.first() else {
            return Vec::new();
        };

        'walk: while let Some(mut target) = cursors.get(driver).and_then(TermCursor::doc_id) {
            // leapfrog: move every list to `target`; a list past it moves the target forward
            let mut settled = false;
            while !settled {
                settled = true;
                for &(index, _) in &order {
                    let Some(cursor) = cursors.get_mut(index) else {
                        break 'walk;
                    };
                    cursor.advance_to(target);
                    match cursor.doc_id() {
                        None => break 'walk,
                        Some(found) if found > target => {
                            target = found;
                            settled = false;
                            break;
                        }
                        Some(_) => {}
                    }
                }
            }

            // every list is on `target`: check the tokens sit right after a marker
            let read_marker = cursors
                .first_mut()
                .is_some_and(|cursor| cursor.positions_into(&mut marker_positions).is_ok());
            let read_tokens = cursors
                .iter_mut()
                .skip(1)
                .zip(token_positions.iter_mut())
                .all(|(cursor, buffer)| cursor.positions_into(buffer).is_ok());

            if read_marker && read_tokens {
                let matched: Vec<u32> = marker_positions
                    .iter()
                    .copied()
                    .filter(|&marker_position| {
                        let base = position_start(marker_position);
                        token_positions
                            .iter()
                            .enumerate()
                            .all(|(index, positions)| {
                                let want = base
                                    .saturating_add(1)
                                    .saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
                                positions
                                    .iter()
                                    .any(|position| position_start(*position) == want)
                            })
                    })
                    .collect();

                if !matched.is_empty()
                    && let Some(marker) = cursors.first_mut()
                {
                    let mut posting = Posting::with_weight(target, matched, marker.weight());
                    if marker.offsets_into(&mut offsets).is_ok() && !offsets.is_empty() {
                        posting.offsets = offsets.clone().into();
                    }
                    out.push(posting);
                }
            }

            // past this posting: the driver moves on, the others follow on the next round
            if let Some(cursor) = cursors.get_mut(driver) {
                cursor.next();
            }
        }
        out
    }

    pub(super) fn exact_field_hits(
        &self,
        raw: &str,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
    ) -> Vec<SearchHit> {
        let mut hits: Vec<SearchHit> = self
            .exact_field_scored(raw, ctxs)
            .into_iter()
            .filter(|p| restrict.is_none_or(|r| r.contains(p.doc_id)))
            .map(|p| search_hit_from_scored(&p))
            .collect();
        hits.sort_unstable_by(rank_order);
        hits.truncate(k);
        hits
    }
}
