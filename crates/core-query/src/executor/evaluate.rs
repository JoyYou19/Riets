//! Boolean evaluation of a query tree into posting lists.

use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use ahash::HashSet;
use core_index::posting::cursor::TermCursor;
use core_index::posting::{Posting, PostingList};
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::{ARRAY_ROW_FLAG, ArrayRowId, DocId, XPathId};
use core_protocol::command_response_definitions::MatchMode;
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::ScoredPosting;
use crate::ast::{PhraseTerm, Query, SynonymAlternative};
use crate::corpus_stats::LeafKey;
use crate::resolver::{FieldCtx, SameElementBinding};

use super::phrase::phrase_here;
use super::retrieval::merge_scored;
use super::term_lists::{Leaf, posting_ids};
use super::{EvalMode, EvalOutcome, QueryExecutor};

impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    //Lookup a term
    #[timed(search)]
    fn execute_term(&self, term: &str, xpath: XPathId) -> Option<PostingList> {
        if term.is_empty() {
            return None;
        }

        Some(self.index.lookup(term, xpath))
    }

    // Prefix query, so for example if we do dat* would find database etc.
    #[timed(search)]
    fn execute_prefix(&self, prefix: &str, xpath: XPathId) -> Option<PostingList> {
        if prefix.is_empty() {
            return None;
        }

        Some(self.index.lookup_prefix(prefix, xpath))
    }

    // Wildcard query
    #[timed(search)]
    fn execute_wildcard(&self, pattern: &str, xpath: XPathId) -> PostingList {
        let pattern = core_index::wildcard::WildcardPattern::parse(pattern);
        self.index.lookup_wildcard(&pattern, xpath)
    }

    // Phrase query,
    // ["rust", "document"]
    // A document matches only if rust and database appear in it in order rust + database so
    // position and position + 1
    #[timed(search)]
    fn execute_phrase(&self, terms: &[PhraseTerm], xpath: XPathId) -> PostingList {
        if terms.is_empty() {
            return PostingList::default();
        }

        let mut cursors: Vec<TermCursor<'a>> = terms
            .iter()
            .map(|term| self.open_term_cursor(&term.text, xpath))
            .collect();
        if cursors.iter().any(TermCursor::is_exhausted) {
            return PostingList::default();
        }

        let offsets: Vec<u32> = terms.iter().map(|term| term.offset).collect();

        // Walk the rarest word's documents; phrase matching still uses word 0 as the driver.
        let rarest = terms
            .iter()
            .enumerate()
            .min_by_key(|(_, term)| self.local_doc_freq(&term.text, xpath))
            .map_or(0, |(i, _)| i);

        let mut result = Vec::new();

        while let Some(doc_id) = cursors.get(rarest).and_then(TermCursor::doc_id) {
            let mut skip_to = None;
            for (i, cursor) in cursors.iter_mut().enumerate() {
                if i == rarest {
                    continue;
                }
                cursor.advance_to(doc_id);
                match cursor.doc_id() {
                    Some(d) if d == doc_id => {}
                    Some(d) => {
                        skip_to = Some(skip_to.map_or(d, |known: DocId| known.max(d)));
                    }
                    None => {
                        return PostingList::from_items(result);
                    }
                }
            }

            if let Some(target) = skip_to {
                if let Some(driver) = cursors.get_mut(rarest) {
                    driver.advance_to(target);
                }
                continue;
            }

            if phrase_here(&mut cursors, &offsets) {
                let mut positions = Vec::new();
                if let Some(first) = cursors.first_mut()
                    && first.positions_into(&mut positions).is_ok()
                {
                    result.push(Posting::with_weight(doc_id, positions, first.weight()));
                }
            }

            if let Some(driver) = cursors.get_mut(rarest) {
                driver.next();
            }
        }

        PostingList::from_items(result)
    }

    //sitaa funkcija darija kipa exact bet kip arii phrase kas nu nav pareizi, sim jabut exact,
    //jauana logika viss ko izdara ir nonem "xxx" -> xxx

    #[timed(search)]
    fn execute_exact(&self, raw: &str, xpath: XPathId) -> PostingList {
        let raw = raw.trim();

        // incase someone did phrase + exact we can be forgiving and drop the ""
        let raw = raw
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(raw);

        let words: Vec<&str> = raw.split_whitespace().collect();
        match words.as_slice() {
            [] => PostingList::default(),
            [only] => self.index.lookup(only, xpath),
            _ => self.index.lookup(raw, xpath),
        }
    }

    fn ascend(&self, rows: RoaringTreemap, levels: u32) -> RoaringTreemap {
        let mut rows = rows;
        for _ in 0..levels {
            rows = rows
                .into_iter()
                .filter_map(|raw| self.index.parent_of_row(ArrayRowId::from_raw(raw)))
                .map(ArrayRowId::raw)
                .collect();
        }
        rows
    }
    /// Every live document `query` matches. An array row counts as its document, so one word may
    /// be in an array and another in a plain field.
    #[timed(search)]
    #[must_use]
    pub fn matched_documents(
        &self,
        query: &Query,
        ctxs: &[FieldCtx],
        match_mode: MatchMode,
    ) -> RoaringTreemap {
        let matches = match match_mode {
            MatchMode::CrossFields => self.documents_matching(query, ctxs),
            // every word has to be in the same field
            MatchMode::BestFields => {
                let mut documents = RoaringTreemap::new();
                for ctx in ctxs {
                    documents |= self.documents_matching(query, std::slice::from_ref(ctx));
                }
                documents
            }
        };
        matches & self.live_docs()
    }

    fn documents_matching(&self, query: &Query, ctxs: &[FieldCtx]) -> RoaringTreemap {
        match query {
            Query::And(parts) => {
                let mut remaining_parts = parts.iter();
                let Some(first_part) = remaining_parts.next() else {
                    return RoaringTreemap::new();
                };
                let mut documents = self.documents_matching(first_part, ctxs);
                for part in remaining_parts {
                    if documents.is_empty() {
                        break;
                    }
                    documents &= self.documents_matching(part, ctxs);
                }
                documents
            }
            Query::Or(parts) | Query::Wand(parts) => {
                let mut documents = RoaringTreemap::new();
                for part in parts {
                    documents |= self.documents_matching(part, ctxs);
                }
                documents
            }
            leaf => {
                let mut documents = match self.evaluate(leaf, ctxs, EvalMode::Filter) {
                    EvalOutcome::Docs(documents) => documents,
                    EvalOutcome::Scored(hits) => hits.into_iter().map(|hit| hit.doc_id).collect(),
                };
                // array fields give row ids: replace them with their documents
                if documents
                    .max()
                    .is_some_and(|highest| highest >= ARRAY_ROW_FLAG)
                {
                    let rows: RoaringTreemap = documents
                        .iter()
                        .filter(|id| id & ARRAY_ROW_FLAG != 0)
                        .collect();
                    documents.remove_range(ARRAY_ROW_FLAG..);
                    documents |= self.index.resolve_array_rows(&rows);
                }
                documents
            }
        }
    }
    #[timed(search)]
    #[must_use]
    pub fn evaluate(&self, query: &Query, ctxs: &[FieldCtx], mode: EvalMode) -> EvalOutcome {
        match query {
            Query::Term(_) | Query::Prefix(_) | Query::Wildcard(_) | Query::Phrase(_) => {
                self.eval_leaf(query, ctxs, mode)
            }

            Query::Exact(raw) => match mode {
                EvalMode::Filter => EvalOutcome::Docs(self.exact_docs(raw, ctxs, None)),
                EvalMode::Rank => EvalOutcome::Scored(self.exact_scored(raw, ctxs)),
            },
            Query::ExactField(raw) => match mode {
                EvalMode::Filter => EvalOutcome::Docs(self.exact_field_docs(raw, ctxs, None)),
                EvalMode::Rank => EvalOutcome::Scored(self.exact_field_scored(raw, ctxs)),
            },

            Query::Fuzzy(v, fz, spec) => match mode {
                EvalMode::Filter => {
                    let mut out = RoaringTreemap::new();
                    for &ctx in ctxs {
                        if !ctx.searchable {
                            continue;
                        }
                        out |= self.execute_fuzzy(v, ctx.xpath, *fz, *spec);
                    }
                    EvalOutcome::Docs(out)
                }
                EvalMode::Rank => {
                    let ctxs: Vec<FieldCtx> =
                        ctxs.iter().copied().filter(|ctx| ctx.searchable).collect();
                    EvalOutcome::Scored(self.execute_scored_fuzzy(v, &ctxs, *fz, *spec))
                }
            },
            Query::Range(r) => {
                let mut out = RoaringTreemap::new();
                for &ctx in ctxs {
                    self.index.numeric_range(ctx.xpath, r.lo, r.hi, &mut out);
                }
                EvalOutcome::Docs(out)
            }
            Query::Bool(b) => {
                let mut out = RoaringTreemap::new();
                for &ctx in ctxs {
                    self.index.union_bool_ids(ctx.xpath, *b, &mut out);
                }
                EvalOutcome::Docs(out)
            }

            Query::Wand(parts) | Query::Or(parts) => self.eval_union(parts, ctxs, mode),
            Query::And(parts) => self.eval_and(parts, ctxs, mode),
            Query::Synonym(forms) => self.eval_synonym(forms, ctxs, mode),

            Query::SameElement(_) => EvalOutcome::Docs(RoaringTreemap::new()),

            Query::Not(inner) => {
                //hard exclusion: live docs minus those matching the inner
                let live = match self.evaluate(&Query::MatchAll, ctxs, EvalMode::Filter) {
                    EvalOutcome::Docs(docs) => docs,
                    EvalOutcome::Scored(_) => RoaringTreemap::new(),
                };
                let excluded = match self.evaluate(inner, ctxs, EvalMode::Filter) {
                    EvalOutcome::Docs(docs) => docs,
                    EvalOutcome::Scored(hits) => hits.into_iter().map(|hit| hit.doc_id).collect(),
                };
                EvalOutcome::Docs(live - excluded)
            }

            // every live document (inside an AND, a NOT or a filter it means "no restriction")
            Query::MatchAll => EvalOutcome::Docs(self.live_docs()),
        }
    }

    /// What a leaf query reads in one field.
    /// The key a leaf query's list is filed under and the field it is read from (the exact field
    /// for an exact match); `None` for anything that is not a leaf.
    pub(super) fn leaf_key(query: &Query, ctx: FieldCtx) -> Option<(LeafKey, XPathId)> {
        if !ctx_supports(query, ctx) {
            return None;
        }
        Some(match query {
            Query::Term(v) => (LeafKey::Term(v.clone()), ctx.xpath),
            Query::Prefix(v) => (LeafKey::Prefix(v.clone()), ctx.xpath),
            Query::Wildcard(p) => (LeafKey::Wildcard(p.clone()), ctx.xpath),
            Query::Phrase(phrase) => (LeafKey::Phrase(phrase.clone()), ctx.xpath),
            Query::Exact(_) | Query::ExactField(_) => return None,
            _ => {
                return None;
            }
        })
    }

    pub(super) fn leaf(&self, query: &Query, ctx: FieldCtx) -> Option<Leaf<'a>> {
        let (key, xpath) = Self::leaf_key(query, ctx)?;
        let postings = match self.prepared.and_then(|p| p.list(xpath, &key)) {
            Some(list) => Cow::Borrowed(list),
            None => Cow::Owned(self.fetch_leaf(query, xpath)),
        };
        Some(Leaf {
            key,
            xpath,
            postings,
        })
    }

    pub(super) fn fetch_leaf(&self, query: &Query, xpath: XPathId) -> PostingList {
        match query {
            Query::Term(v) => self.execute_term(v, xpath).unwrap_or_default(),
            Query::Prefix(v) => self.execute_prefix(v, xpath).unwrap_or_default(),
            Query::Wildcard(p) => self.execute_wildcard(p, xpath),
            Query::Phrase(phrase) => self.execute_phrase(phrase, xpath),
            Query::Exact(v) => self.execute_exact(v, xpath),
            _ => PostingList::default(),
        }
    }

    fn eval_leaf(&self, query: &Query, ctxs: &[FieldCtx], mode: EvalMode) -> EvalOutcome {
        match mode {
            EvalMode::Filter => {
                let mut out = RoaringTreemap::new();
                for &ctx in ctxs {
                    if !ctx_supports(query, ctx) {
                        continue;
                    }
                    match query {
                        Query::Term(term) => self.index.doc_ids_into(term, ctx.xpath, &mut out),
                        _ => {
                            if let Some(leaf) = self.leaf(query, ctx) {
                                out |= posting_ids(&leaf.postings);
                            }
                        }
                    }
                }
                EvalOutcome::Docs(out)
            }
            EvalMode::Rank => EvalOutcome::Scored(self.score_leaf(query, ctxs, &[])),
        }
    }

    /// Scores a leaf in every field of `ctxs` and adds the fields up. `min_doc_freqs[i]`, when
    /// set, is the lowest document frequency the leaf is scored with in `ctxs[i]`.
    pub(super) fn score_leaf(
        &self,
        query: &Query,
        ctxs: &[FieldCtx],
        min_doc_freqs: &[Option<u32>],
    ) -> Vec<ScoredPosting> {
        let stats = self.stats();
        let mut acc: Vec<ScoredPosting> = Vec::new();
        let mut merged: Vec<ScoredPosting> = Vec::new();
        let mut doc_len: HashMap<DocId, Option<u32>> = HashMap::new();
        let mut scored: Vec<ScoredPosting> = Vec::new();

        for (index, &ctx) in ctxs.iter().enumerate() {
            let Some(leaf) = self.leaf(query, ctx) else {
                continue;
            };
            let own = self.leaf_doc_freq(leaf.xpath, &leaf.key, leaf.postings.len());
            let doc_freq = min_doc_freqs
                .get(index)
                .copied()
                .flatten()
                .map_or(own, |floor| own.max(floor));

            scored.clear();
            doc_len.clear();
            crate::bm25::score_term_into(
                &stats,
                &leaf.postings,
                leaf.xpath,
                doc_freq,
                &mut doc_len,
                &mut scored,
            );

            // Fold row-keyed postings onto their document, dropping rows that have no parent.
            let mut field_scored: Vec<ScoredPosting> = scored
                .clone()
                .into_iter()
                .filter_map(|mut hit| {
                    self.fold_to_doc(ctx, hit.doc_id).map(|doc| {
                        hit.doc_id = doc;
                        hit
                    })
                })
                .collect();

            field_scored.sort_by_key(|h| h.doc_id);

            // Multiple array rows can fold onto the same document: merge them now.
            if field_scored.len() > 1 {
                let mut deduped: Vec<ScoredPosting> = Vec::with_capacity(field_scored.len());
                for hit in field_scored {
                    if let Some(last) = deduped.last_mut()
                        && last.doc_id == hit.doc_id
                    {
                        last.score = last.score.saturating_add(hit.score);
                        last.matched_terms = last.matched_terms.saturating_add(hit.matched_terms);
                    } else {
                        deduped.push(hit);
                    }
                }
                field_scored = deduped;
            }

            merged.clear();
            merge_scored(&acc, &field_scored, &mut merged);
            std::mem::swap(&mut acc, &mut merged);
        }

        acc
    }

    /// A synonym group counts as one part of the query: a document scores by the best weighted
    /// form it contains.
    /// The typed form scores exactly as it would without the dictionary, so no document the
    /// typed words find loses score. Another single-word form is scored with the larger of its
    /// own document frequency and the typed word's (in each field, from all shards when the
    /// search has their statistics), so it never gets a larger idf than either: a rare form
    /// (`viii` for 8) cannot outrank the typed word, and a common one (`water` for H2O) cannot
    /// borrow the rare typed word's idf.
    fn eval_synonym(
        &self,
        forms: &[SynonymAlternative],
        ctxs: &[FieldCtx],
        mode: EvalMode,
    ) -> EvalOutcome {
        if mode == EvalMode::Filter {
            let mut out = RoaringTreemap::new();
            for form in forms {
                if let EvalOutcome::Docs(docs) = self.evaluate(&form.query, ctxs, EvalMode::Filter)
                {
                    out |= docs;
                }
            }
            return EvalOutcome::Docs(out);
        }

        let typed_doc_freqs: Vec<Option<u32>> = match forms.first().map(|form| &form.query) {
            Some(Query::Term(typed)) => ctxs
                .iter()
                .map(|&ctx| {
                    let doc_freq = self.term_doc_freq(typed, ctx.xpath);
                    (doc_freq > 0).then_some(doc_freq)
                })
                .collect(),
            _ => Vec::new(),
        };

        let mut best: HashMap<DocId, ScoredPosting> = HashMap::new();
        for form in forms {
            let scored = match &form.query {
                Query::Term(_) => self.score_leaf(&form.query, ctxs, &typed_doc_freqs),
                // scored like its words, so "world war ii" weighs as much as "world war 2" typed
                Query::Phrase(terms) => self.score_phrase_as_words(terms, ctxs),
                other => match self.evaluate(other, ctxs, EvalMode::Rank) {
                    EvalOutcome::Scored(scored) => scored,
                    EvalOutcome::Docs(_) => {
                        continue;
                    }
                },
            };
            for mut hit in scored {
                hit.score = hit.score.saturating_mul(u64::from(form.weight)) / 1000;
                match best.entry(hit.doc_id) {
                    Entry::Vacant(e) => {
                        e.insert(hit);
                    }
                    Entry::Occupied(mut e) => {
                        if hit.score > e.get().score {
                            e.insert(hit);
                        }
                    }
                }
            }
        }
        EvalOutcome::Scored(best.into_values().collect())
    }

    fn eval_union(&self, parts: &[Query], ctxs: &[FieldCtx], mode: EvalMode) -> EvalOutcome {
        match mode {
            EvalMode::Filter => {
                let mut out = RoaringTreemap::new();
                for part in parts {
                    if let EvalOutcome::Docs(docs) = self.evaluate(part, ctxs, EvalMode::Filter) {
                        out |= docs;
                    }
                }
                EvalOutcome::Docs(out)
            }
            EvalMode::Rank => EvalOutcome::Scored(self.score_union(parts, ctxs)),
        }
    }

    fn score_union(&self, parts: &[Query], ctxs: &[FieldCtx]) -> Vec<ScoredPosting> {
        let mut by_doc: HashMap<DocId, ScoredPosting> = HashMap::new();
        for part in parts {
            if let EvalOutcome::Scored(scored) = self.evaluate(part, ctxs, EvalMode::Rank) {
                for hit in scored {
                    match by_doc.entry(hit.doc_id) {
                        Entry::Vacant(e) => {
                            e.insert(hit);
                        }
                        Entry::Occupied(mut e) => {
                            let cur = e.get_mut();
                            cur.score = cur.score.saturating_add(hit.score);
                            cur.matched_terms = cur.matched_terms.saturating_add(hit.matched_terms);
                        }
                    }
                }
            }
        }
        by_doc.into_values().collect()
    }

    //AND logic: filter = row-level intersection, rank = doc-level intersection + additive scores
    fn eval_and(&self, parts: &[Query], ctxs: &[FieldCtx], mode: EvalMode) -> EvalOutcome {
        match mode {
            EvalMode::Filter => {
                let mut candidates: Option<RoaringTreemap> = None;
                for part in parts {
                    if let EvalOutcome::Docs(docs) = self.evaluate(part, ctxs, EvalMode::Filter) {
                        candidates = Some(match candidates {
                            Some(cur) => cur & docs,
                            None => docs,
                        });
                        if candidates.as_ref().is_some_and(RoaringTreemap::is_empty) {
                            return EvalOutcome::Docs(RoaringTreemap::new());
                        }
                    }
                }
                EvalOutcome::Docs(candidates.unwrap_or_default())
            }
            EvalMode::Rank => {
                let mut scored_parts: Vec<Vec<ScoredPosting>> = Vec::with_capacity(parts.len());
                let mut restrict: Option<RoaringTreemap> = None;

                for part in parts {
                    match self.evaluate(part, ctxs, EvalMode::Rank) {
                        EvalOutcome::Scored(scored) if !scored.is_empty() => {
                            scored_parts.push(scored);
                        }
                        EvalOutcome::Docs(docs) => {
                            restrict = Some(match restrict {
                                Some(cur) => cur & docs,
                                None => docs,
                            });
                        }
                        EvalOutcome::Scored(_) => {
                            return EvalOutcome::Scored(Vec::new());
                        }
                    }
                }

                if scored_parts.is_empty() {
                    return EvalOutcome::Scored(Vec::new());
                }

                scored_parts.sort_by_key(Vec::len);
                let mut by_size = scored_parts.iter();
                let Some(smallest) = by_size.next() else {
                    return EvalOutcome::Scored(Vec::new());
                };
                let mut candidates: HashSet<DocId> = smallest.iter().map(|p| p.doc_id).collect();

                for scored in by_size {
                    let docs: HashSet<DocId> = scored
                        .iter()
                        .map(|p| p.doc_id)
                        .filter(|doc| candidates.contains(doc))
                        .collect();
                    candidates = docs;
                    if candidates.is_empty() {
                        return EvalOutcome::Scored(Vec::new());
                    }
                }

                // apply filter-only restriction
                if let Some(restrict) = restrict {
                    candidates.retain(|doc| restrict.contains(*doc));
                    if candidates.is_empty() {
                        return EvalOutcome::Scored(Vec::new());
                    }
                }

                let mut by_doc: HashMap<DocId, ScoredPosting> =
                    HashMap::with_capacity(candidates.len());
                for scored in scored_parts {
                    for hit in scored {
                        if !candidates.contains(&hit.doc_id) {
                            continue;
                        }
                        match by_doc.entry(hit.doc_id) {
                            Entry::Vacant(e) => {
                                e.insert(hit);
                            }
                            Entry::Occupied(mut e) => {
                                let cur = e.get_mut();
                                cur.score = cur.score.saturating_add(hit.score);
                                cur.matched_terms =
                                    cur.matched_terms.saturating_add(hit.matched_terms);
                            }
                        }
                    }
                }
                EvalOutcome::Scored(by_doc.into_values().collect())
            }
        }
    }

    //walk same_element bindings recursively (mirrors Query::SameElement nesting)
    pub(super) fn same_element_rows(
        &self,
        children: &[Query],
        binding: &SameElementBinding,
    ) -> RoaringTreemap {
        let mut rows: Option<RoaringTreemap> = None;
        for (child, clause) in children.iter().zip(&binding.clauses) {
            let r: RoaringTreemap = match &clause.nested {
                Some(nested) => {
                    let Query::SameElement(inner_children) = child else {
                        continue;
                    };
                    self.same_element_rows(inner_children, nested)
                }
                None => match self.evaluate(child, &[clause.ctx], EvalMode::Filter) {
                    EvalOutcome::Docs(d) => d,
                    EvalOutcome::Scored(_) => RoaringTreemap::new(),
                },
            };
            let r = self.ascend(r, clause.depth.saturating_sub(binding.depth));
            rows = Some(match rows {
                Some(cur) => cur & r,
                None => r,
            });
        }
        rows.unwrap_or_default()
    }
}

pub(super) const fn ctx_supports(query: &Query, ctx: FieldCtx) -> bool {
    match query {
        Query::Exact(_) | Query::ExactField(_) => ctx.exact.is_some(),
        Query::Term(_)
        | Query::Prefix(_)
        | Query::Wildcard(_)
        | Query::Phrase(_)
        | Query::Fuzzy(..) => ctx.searchable,
        // Range/Bool are filters and MatchAll is unrestricted; combinators are
        // resolved by their leaves.
        _ => true,
    }
}

pub(super) fn query_has_exact(query: &Query) -> bool {
    match query {
        Query::Exact(_) | Query::ExactField(_) => true,
        Query::And(parts) | Query::Or(parts) | Query::Wand(parts) | Query::SameElement(parts) => {
            parts.iter().any(query_has_exact)
        }
        Query::Not(inner) => query_has_exact(inner),
        Query::Synonym(forms) => forms
            .first()
            .is_some_and(|form| query_has_exact(&form.query)),
        _ => false,
    }
}
