//! Top-k retrieval with WAND scorers.

use std::collections::BinaryHeap;

use core_index::array_rows::RowMap;
use core_index::document::policy::ExactMode;
use core_index::fuzzy::select_expansions;
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::XPathId;
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::ast::{PhraseTerm, Query};
use crate::resolver::FieldCtx;
use crate::scorer::BoxScorer;
use crate::scorers::{AndScorer, OrScorer, RowScorer, SynonymScorer, TermScorer};
use crate::wand::{
    FieldClauses, FormRef, WandHit, conjunctive_top_k_grouped, conjunctive_top_k_multi_field,
    wand_top_k_grouped, wand_top_k_grouped_with_any, wand_top_k_multi_field,
};
use crate::{ScoredPosting, SearchHit, TopHit, rank_order};

use super::QueryExecutor;
use super::evaluate::ctx_supports;
use super::fuzzy::{MAX_FUZZY_WORDS, blended_doc_freq, fuzzy_options};
use super::rank::score_to_f32;
use super::term_lists::{FormLists, LeafForms, ListSource};
/// What a query turned into for the top-k walk.
pub(super) enum BuiltScorer<'s> {
    Scorer(BoxScorer<'s>),
    /// No document in this index can match.
    NoMatch,
    /// No scorer exists for this query: it has to go through `evaluate`.
    Unsupported,
}
impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    //WAND/conjunctive fast path for flat term lists (skips the general traversal)
    pub(super) fn execute_top_k_retrieval(
        &self,
        query: &Query,
        xpaths: &[XPathId],
        k: usize,
        restrict: Option<&RoaringTreemap>,
    ) -> Option<Vec<WandHit>> {
        //disjunctive flat-term cases (Term / Wand / Or) -> additive WAND
        if let Some(terms) = additive_terms(query) {
            return Some(wand_top_k_multi_field(
                &self.stats(),
                self.open_field_terms(&terms, xpaths, false),
                k,
                restrict,
            ));
        }

        // conjunctive flat-term case (And) -> conjunctive top-k
        if let Query::And(parts) = query
            && parts.iter().all(|p| matches!(p, Query::Term(_)))
            && xpaths.len() == 1
        {
            let terms: Vec<&str> = parts
                .iter()
                .filter_map(|p| match p {
                    Query::Term(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();

            return Some(conjunctive_top_k_multi_field(
                &self.stats(),
                self.open_field_terms(&terms, xpaths, true),
                k,
                restrict,
            ));
        }
        // fuzzy: one clause per typed word, its forms the word's expansions in every field,
        // each weighted down by its edits; a doc must hold every word
        if let Query::Fuzzy(raw, fuzziness, spec) = query {
            let words = self.fuzzy_words(raw);
            if words.is_empty() || words.len() >= MAX_FUZZY_WORDS {
                return Some(Vec::new());
            }

            let forms: Vec<LeafForms<'a>> = words
                .iter()
                .map(|word| {
                    let opts = fuzzy_options(word, *fuzziness, *spec);
                    xpaths
                        .iter()
                        .enumerate()
                        .flat_map(|(field, &xpath)| {
                            let candidates = self
                                .fuzzy_candidates(word, xpath, opts)
                                .into_iter()
                                .map(|e| (e.term, e.edits, e.doc_freq));
                            let expansions =
                                select_expansions(word, candidates, spec.max_expansions);
                            let blended = blended_doc_freq(&expansions);
                            expansions.into_iter().map(move |expansion| {
                                let local = self.local_doc_freq(&expansion.term, xpath);
                                (
                                    field,
                                    FormLists {
                                        xpath,
                                        lists: vec![(
                                            ListSource::Term {
                                                term: expansion.term,
                                                xpath,
                                                local,
                                            },
                                            blended,
                                        )],
                                        weight: 1000 / (1 + u16::from(expansion.edits)),
                                        any: false,
                                        phrase: None,
                                    },
                                )
                            })
                        })
                        .collect()
                })
                .collect();

            // a word with no expansion in this index: no document holds every word
            if forms.iter().any(|word_forms| {
                word_forms.iter().all(|(_, form)| {
                    form.lists
                        .first()
                        .is_none_or(|(source, _)| source.is_empty())
                })
            }) {
                return Some(Vec::new());
            }

            let index: &'a I = self.index;
            let clauses = FieldClauses {
                clauses: forms
                    .iter()
                    .map(|word_forms| {
                        word_forms
                            .iter()
                            .map(|(field, form)| form.as_ref(index, *field))
                            .collect()
                    })
                    .collect(),
            };
            return Some(wand_top_k_grouped(
                &self.stats(),
                vec![clauses],
                k,
                Some(1.0),
                restrict,
            ));
        }
        None
    }

    pub(super) fn execute_grouped_retrieval(
        &self,
        query: &Query,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
        cross_fields: bool,
        coverage: Option<f32>,
        required_phrase: Option<&[PhraseTerm]>,
        // also the top `.1` docs holding any part, by plain score, into `.0` (WAND only)
        any: Option<(&mut Vec<WandHit>, usize)>,
    ) -> Option<Vec<WandHit>> {
        let (conjunctive, parts) = grouped_parts(query, !cross_fields)?;
        // a required phrase filters an AND; in an OR it would mean something else
        if required_phrase.is_some() && (!conjunctive || !cross_fields) {
            return None;
        }
        // the forms of every part, each with the field it counts for
        let lists: Vec<Vec<LeafForms<'a>>> = if cross_fields {
            // one clause per part, its forms in every field (a field's forms next to each other)
            let mut clauses: Vec<LeafForms<'a>> = parts
                .iter()
                .map(|part| {
                    ctxs.iter()
                        .enumerate()
                        .flat_map(|(field, &ctx)| {
                            self.clause_forms(part, ctx)
                                .into_iter()
                                .map(move |form| (field, form))
                        })
                        .collect()
                })
                .collect();
            // the phrase in some plain field: one more clause that must match but scores
            // nothing (weight 0), so the documents keep the AND's score
            if let Some(terms) = required_phrase {
                clauses.push(
                    ctxs.iter()
                        .enumerate()
                        .filter(|(_, ctx)| !ctx.row_keyed)
                        .map(|(field, ctx)| {
                            (
                                field,
                                FormLists {
                                    xpath: ctx.xpath,
                                    lists: terms
                                        .iter()
                                        .map(|term| self.term_source(&term.text, ctx.xpath))
                                        .collect(),
                                    weight: 0,
                                    any: false,
                                    phrase: Some(terms.iter().map(|term| term.offset).collect()),
                                },
                            )
                        })
                        .collect(),
                );
            }
            vec![clauses]
        } else {
            ctxs.iter()
                .enumerate()
                .map(|(field, &ctx)| {
                    parts
                        .iter()
                        .map(|part| {
                            self.clause_forms(part, ctx)
                                .into_iter()
                                .map(|form| (field, form))
                                .collect()
                        })
                        .collect()
                })
                .collect()
        };
        let index: &'a I = self.index;
        let fields: Vec<FieldClauses<'_>> = lists
            .iter()
            .map(|clauses| FieldClauses {
                clauses: clauses
                    .iter()
                    .map(|forms| {
                        forms
                            .iter()
                            .map(|(field, form)| form.as_ref(index, *field))
                            .collect()
                    })
                    .collect(),
            })
            .collect();
        let stats = self.stats();
        Some(if conjunctive {
            conjunctive_top_k_grouped(&stats, fields, k, restrict)
        } else {
            match any {
                Some((out, any_k)) => {
                    let (hits, any_hits) =
                        wand_top_k_grouped_with_any(&stats, fields, k, coverage, restrict, any_k);
                    *out = any_hits;
                    hits
                }
                None => wand_top_k_grouped(&stats, fields, k, coverage, restrict),
            }
        })
    }

    //walks the query in the same order and records every leaf's forms.
    pub(super) fn collect_leaves(
        &self,
        query: &Query,
        ctxs: &[FieldCtx],
        out: &mut Vec<LeafForms<'a>>,
    ) {
        match query {
            Query::And(parts) | Query::Or(parts) | Query::Wand(parts) => {
                for part in parts {
                    self.collect_leaves(part, ctxs, out);
                }
            }
            _ => {
                let mut forms = Vec::new();
                for (field, &ctx) in ctxs.iter().enumerate() {
                    forms.extend(
                        self.clause_forms(query, ctx)
                            .into_iter()
                            .map(|form| (field, form)),
                    );
                }
                out.push(forms);
            }
        }
    }

    //rebuilds the same traversal as a scorer tree, reading the leaves in order.
    /// Rebuilds the same traversal as a scorer tree, reading the leaves in order.
    ///
    /// Every part is always visited, even once the result is known: each leaf moves `at`, and a
    /// skipped one would give its forms to the next leaf.
    pub(super) fn build_scorer<'s, S: SearchStats>(
        &'s self,
        query: &Query,
        ctxs: &[FieldCtx],
        leaves: &'s [LeafForms<'a>],
        at: &mut usize,
        rows: &'s RowMap<'s>,
        stats: &'s S,
    ) -> BuiltScorer<'s> {
        match query {
            Query::And(parts) => {
                let mut children = Vec::with_capacity(parts.len());
                let mut no_match = false;
                let mut unsupported = false;
                for part in parts {
                    match self.build_scorer(part, ctxs, leaves, at, rows, stats) {
                        BuiltScorer::Scorer(child) => children.push(child),
                        BuiltScorer::NoMatch => no_match = true,
                        BuiltScorer::Unsupported => unsupported = true,
                    }
                }
                // one part that cannot match decides it, whatever the others are
                if no_match {
                    BuiltScorer::NoMatch
                } else if unsupported {
                    BuiltScorer::Unsupported
                } else {
                    BuiltScorer::Scorer(Box::new(AndScorer::new(children)))
                }
            }
            Query::Or(parts) | Query::Wand(parts) => {
                let mut children = Vec::with_capacity(parts.len());
                let mut unsupported = false;
                for part in parts {
                    match self.build_scorer(part, ctxs, leaves, at, rows, stats) {
                        BuiltScorer::Scorer(child) => children.push(child),
                        BuiltScorer::NoMatch => {}
                        BuiltScorer::Unsupported => unsupported = true,
                    }
                }
                if unsupported {
                    BuiltScorer::Unsupported
                } else if children.is_empty() {
                    BuiltScorer::NoMatch
                } else {
                    BuiltScorer::Scorer(Box::new(OrScorer::new(children, None)))
                }
            }
            _ => {
                let Some(forms) = leaves.get(*at) else {
                    return BuiltScorer::Unsupported;
                };
                *at += 1;
                let mut built: Vec<(usize, BoxScorer<'s>)> = Vec::with_capacity(forms.len());
                for (field, form) in forms {
                    let row_keyed = ctxs.get(*field).is_some_and(|ctx| ctx.row_keyed);
                    // its words may be in different rows of the document, which a row scorer cannot see
                    if row_keyed && form.lists.len() > 1 && !form.any && form.phrase.is_none() {
                        return BuiltScorer::Unsupported;
                    }
                    let Some(term) = TermScorer::new(stats, form.as_ref(self.index, *field)) else {
                        continue;
                    };
                    let scorer: BoxScorer<'s> = if row_keyed {
                        Box::new(RowScorer::new(term, self.index, rows))
                    } else {
                        Box::new(term)
                    };
                    built.push((*field, scorer));
                }
                match SynonymScorer::new(built) {
                    Some(scorer) => BuiltScorer::Scorer(Box::new(scorer)),
                    None if empty_means_no_match(query) => BuiltScorer::NoMatch,
                    None => BuiltScorer::Unsupported,
                }
            }
        }
    }

    /// The forms of one part of a flat query in one field, read and weighted the way
    /// `eval_synonym` scores them.
    pub(super) fn clause_forms(&self, part: &Query, ctx: FieldCtx) -> Vec<FormLists<'a>> {
        let Query::Synonym(forms) = part else {
            return self.leaf_form(part, ctx, None, 1000).into_iter().collect();
        };

        let mut out = Vec::with_capacity(forms.len());
        // the typed word's document frequency, the lowest the other words are scored with
        let mut floor = None;
        for (index, form) in forms.iter().enumerate() {
            if !ctx_supports(&form.query, ctx) {
                continue;
            }
            if matches!(form.query, Query::Exact(_))
                && matches!(ctx.exact, Some(ExactMode::CaseInsensitive))
            {
                continue;
            }

            let built = match &form.query {
                Query::Term(_) => self.leaf_form(&form.query, ctx, floor, form.weight),
                // a phrase form adds up its words' scores on the documents where they form the
                // phrase, the way the typed words' AND does: the two compete on the same scale
                Query::Phrase(terms) => Some(FormLists {
                    xpath: ctx.xpath,
                    lists: terms
                        .iter()
                        .map(|term| self.term_source(&term.text, ctx.xpath))
                        .collect(),
                    weight: form.weight,
                    any: false,
                    phrase: Some(terms.iter().map(|term| term.offset).collect()),
                }),
                Query::Exact(raw) => ctx.exact_xpath.and_then(|xpath| {
                    let mode = ctx.exact.unwrap_or(ExactMode::CaseInsensitive);
                    let raw = Self::exact_text(raw);
                    let mut tokens: Vec<String> = Vec::new();
                    for token in raw.split_whitespace() {
                        let token = Self::exact_token(token, mode);
                        if !tokens.contains(&token) {
                            tokens.push(token);
                        }
                    }
                    if tokens.is_empty() {
                        return None;
                    }
                    let lists = tokens
                        .iter()
                        .map(|term| self.term_source(term, xpath))
                        .collect();
                    Some(FormLists {
                        xpath,
                        lists,
                        weight: form.weight,
                        any: false,
                        phrase: None,
                    })
                }),
                Query::ExactField(raw) => ctx.exact_xpath.and_then(|xpath| {
                    let mode = ctx.exact.unwrap_or(ExactMode::CaseInsensitive);
                    let terms = Self::exact_field_terms(raw, mode)?;
                    let lists = terms
                        .iter()
                        .map(|term| self.term_source(&term.text, xpath))
                        .collect();
                    let offsets = terms.iter().map(|term| term.offset).collect();
                    Some(FormLists {
                        xpath,
                        lists,
                        weight: form.weight,
                        any: false,
                        phrase: Some(offsets),
                    })
                }),
                Query::And(words) => {
                    let lists: Option<Vec<(ListSource<'a>, u32)>> = words
                        .iter()
                        .map(|word| {
                            if let Query::Term(term) = word {
                                Some(self.term_source(term, ctx.xpath))
                            } else {
                                let leaf = self.leaf(word, ctx)?;
                                let doc_freq =
                                    self.leaf_doc_freq(leaf.xpath, &leaf.key, leaf.postings.len());
                                Some((ListSource::Decoded(leaf.postings), doc_freq))
                            }
                        })
                        .collect();
                    lists.map(|lists| FormLists {
                        xpath: ctx.xpath,
                        lists,
                        weight: form.weight,
                        any: false,
                        phrase: None,
                    })
                }
                Query::Wand(words) if words.iter().all(|word| matches!(word, Query::Term(_))) => {
                    let lists = words
                        .iter()
                        .filter_map(|word| match word {
                            Query::Term(term) => Some(self.term_source(term, ctx.xpath)),
                            _ => None,
                        })
                        .collect();
                    Some(FormLists {
                        xpath: ctx.xpath,
                        lists,
                        weight: form.weight,
                        any: true,
                        phrase: None,
                    })
                }
                _ => None,
            };
            if index == 0 && matches!(form.query, Query::Term(_)) {
                floor = built
                    .as_ref()
                    .and_then(|form| form.lists.first())
                    .map(|(_, doc_freq)| *doc_freq)
                    .filter(|&doc_freq| doc_freq > 0);
            }
            out.extend(built);
        }
        out
    }

    fn leaf_form(
        &self,
        query: &Query,
        ctx: FieldCtx,
        min_doc_freq: Option<u32>,
        weight: u16,
    ) -> Option<FormLists<'a>> {
        if !ctx_supports(query, ctx) {
            return None;
        }
        let (xpath, source, own) = if let Query::Term(term) = query {
            let (source, own) = self.term_source(term, ctx.xpath);
            (ctx.xpath, source, own)
        } else {
            let leaf = self.leaf(query, ctx)?;
            let own = self.leaf_doc_freq(leaf.xpath, &leaf.key, leaf.postings.len());
            (leaf.xpath, ListSource::Decoded(leaf.postings), own)
        };
        let doc_freq = min_doc_freq.map_or(own, |floor| own.max(floor));
        Some(FormLists {
            xpath,
            lists: vec![(source, doc_freq)],
            weight,
            any: false,
            phrase: None,
        })
    }
}

#[timed(search)]
pub(super) fn top_k_from_hits(
    hits: impl IntoIterator<Item = SearchHit>,
    k: usize,
) -> Vec<SearchHit> {
    let mut heap: BinaryHeap<TopHit> = BinaryHeap::with_capacity(k + 1);

    for hit in hits {
        heap.push(TopHit(hit));

        if heap.len() > k {
            heap.pop();
        }
    }

    let mut sorted: Vec<SearchHit> = heap.into_iter().map(|hit| hit.0).collect();
    sorted.sort_by(rank_order);
    sorted
}

pub(super) fn merge_scored(a: &[ScoredPosting], b: &[ScoredPosting], out: &mut Vec<ScoredPosting>) {
    let mut left = a.iter().peekable();
    let mut right = b.iter().peekable();

    while let (Some(&x), Some(&y)) = (left.peek(), right.peek()) {
        match x.doc_id.cmp(&y.doc_id) {
            std::cmp::Ordering::Less => {
                out.push(x.clone());
                left.next();
            }
            std::cmp::Ordering::Greater => {
                out.push(y.clone());
                right.next();
            }
            std::cmp::Ordering::Equal => {
                let mut merged = x.clone();
                merged.score = merged.score.saturating_add(y.score);
                merged.matched_terms = merged.matched_terms.saturating_add(y.matched_terms);
                out.push(merged);
                left.next();
                right.next();
            }
        }
    }

    out.extend(left.cloned());
    out.extend(right.cloned());
}

pub(super) fn wand_hit_to_search_hit(hit: WandHit) -> SearchHit {
    let raw = score_to_f32(hit.raw) / 1000.0;
    SearchHit {
        doc_id: hit.doc_id,
        matched_terms: hit.matched_terms,
        weight_sum: u32::try_from(hit.raw / 1000).unwrap_or(u32::MAX),
        score: raw,
        base: raw,
        ..SearchHit::default()
    }
}

pub(super) fn grouped_parts(query: &Query, needs_group: bool) -> Option<(bool, Vec<&Query>)> {
    let (conjunctive, parts): (bool, Vec<&Query>) = match query {
        Query::Synonym(_) => (false, vec![query]),
        Query::Wand(parts) | Query::Or(parts) => (false, parts.iter().collect()),
        Query::And(parts) => (true, parts.iter().collect()),
        _ => {
            return None;
        }
    };
    let form_fits = |form: &Query| match form {
        Query::Term(_) | Query::Phrase(_) | Query::Exact(_) => true,
        Query::And(words) | Query::Wand(words) => {
            words.iter().all(|word| matches!(word, Query::Term(_)))
        }
        _ => false,
    };
    let fits = parts.iter().all(|part| {
        match part {
            // a prefix or wildcard is one decoded list (`leaf_form`), read through a cursor
            Query::Term(_) | Query::Prefix(_) | Query::Wildcard(_) => true,
            Query::Synonym(forms) => forms.iter().all(|form| form_fits(&form.query)),
            _ => false,
        }
    });
    // only plain words go the additive WAND way; anything else needs the grouped path
    let has_group = parts.iter().any(|part| {
        matches!(
            part,
            Query::Synonym(_) | Query::Prefix(_) | Query::Wildcard(_)
        )
    });
    (fits && (has_group || !needs_group)).then_some((conjunctive, parts))
}
fn empty_means_no_match(query: &Query) -> bool {
    match query {
        Query::Term(_) | Query::Prefix(_) | Query::Wildcard(_) | Query::Phrase(_) => true,
        Query::Synonym(_) => grouped_parts(query, false).is_some(),
        _ => false,
    }
}
/// Whether `build_scorer` can handle the whole query, so nothing has to score every match.
pub(super) fn has_scorer_tree(query: &Query, flat_fields: bool) -> bool {
    match query {
        Query::And(parts) | Query::Or(parts) | Query::Wand(parts) => {
            parts.iter().all(|part| has_scorer_tree(part, flat_fields))
        }
        Query::Term(_) | Query::Prefix(_) | Query::Wildcard(_) | Query::Phrase(_) => true,
        // in an array field, a form's words may be in different rows
        Query::Synonym(forms) => {
            grouped_parts(query, false).is_some()
                && (flat_fields
                    || forms
                        .iter()
                        .all(|form| !matches!(form.query, Query::And(_) | Query::Exact(_))))
        }
        _ => false,
    }
}
fn additive_terms(query: &Query) -> Option<Vec<&str>> {
    match query {
        Query::Term(term) => Some(vec![term.as_str()]),
        Query::Wand(parts) if parts.iter().all(|part| matches!(part, Query::Term(_))) => Some(
            parts
                .iter()
                .filter_map(|part| match part {
                    Query::Term(term) => Some(term.as_str()),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    }
}
