//! What every field of a candidate holds of the query (see `score_limits`).

use std::collections::HashMap;

use core_index::array_rows::RowMap;
use core_index::fuzzy::{FuzzySpec, select_expansions};
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::{DocId, XPathId};
use core_protocol::command_response_definitions::Fuzziness;
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::SearchHit;
use crate::ast::Query;
use crate::bm25::bm25_idf;
use crate::collector::top_k_with_any;
use crate::corpus_stats::FuzzyKey;
use crate::executor::retrieval::wand_hit_to_search_hit;
use crate::planner::{RankPlan, Tier};
use crate::ranking::RankedGroup;
use crate::resolver::FieldCtx;
use crate::score_limits::{ClauseMatch, FieldMatch};
use crate::scorer::{BoxScorer, Scorer};
use crate::scorers::TermScorer;
use crate::scorers::limit::{Form, WordField, WordScorer};

use super::QueryExecutor;
use super::fuzzy::{blended_doc_freq, fuzzy_options, plan_fuzzy_spec};
use super::term_lists::FormLists;

/// The field number and the lists of one form of a clause.
type FieldForm<'a> = (usize, FormLists<'a>);
const WALK_KEEP: usize = 100;
/// The word a clause was typed as; `None` when it is not one word.
fn typed_word(clause: &Query) -> Option<&str> {
    match clause {
        Query::Term(term) => Some(term),
        Query::Synonym(forms) => match &forms.first()?.query {
            Query::Term(term) => Some(term),
            _ => None,
        },
        _ => None,
    }
}

impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    /// The candidates with what each of their fields holds. All go in one tier, and
    /// `ranking::finalize` scores them.
    #[timed(search)]
    pub(super) fn limited_group(
        &self,
        plan: &RankPlan,
        ctxs: &[FieldCtx],
        mut hits: Vec<SearchHit>,
    ) -> RankedGroup {
        // cursors only move forward
        hits.sort_unstable_by_key(|hit| hit.doc_id);

        let mut slots: Vec<Vec<FieldMatch>> = hits
            .iter()
            .map(|_| {
                ctxs.iter()
                    .map(|ctx| {
                        let name_field = !ctx.row_keyed && ctx.exact_xpath.is_some();
                        FieldMatch::new(ctx.limits.into(), name_field)
                    })
                    .collect()
            })
            .collect();

        let clause_weights = self.match_clauses(plan, ctxs, &mut hits, &mut slots);
        self.measure_closeness(plan, ctxs, &mut hits, &mut slots);
        self.measure_names(plan, ctxs, &hits, &mut slots);
        self.find_corrected_names(ctxs, &hits, &mut slots);

        for hit in &mut hits {
            hit.tier = plan.ranks.relevance;
            hit.level = 0;
        }
        let limited: HashMap<DocId, Vec<FieldMatch>> =
            hits.iter().map(|hit| hit.doc_id).zip(slots).collect();
        RankedGroup {
            hits,
            clause_weights,
            fields: Some(limited),
        }
    }
    /// Every form of one query word in every field, how many of them are not corrections,
    /// and the word's idf.
    fn word_forms(
        &self,
        clause: &Query,
        ctxs: &[FieldCtx],
        plain_xpaths: &[XPathId],
        fuzzy: Option<FuzzySpec>,
    ) -> (Vec<FieldForm<'a>>, usize, f32) {
        let mut forms: Vec<FieldForm<'a>> = ctxs
            .iter()
            .enumerate()
            .flat_map(|(field, &ctx)| {
                self.clause_forms(clause, ctx)
                    .into_iter()
                    .map(move |form| (field, form))
            })
            .collect();
        let mut weight = self.clause_weight(&forms, ctxs);
        let typed_forms = forms.len();
        if let Some(spec) = fuzzy {
            let corrections = self.corrections(clause, ctxs, plain_xpaths, spec, weight);
            let corrected_weight = self.clause_weight(&corrections, ctxs);
            if corrected_weight > 0.0 {
                weight = corrected_weight;
            }
            forms.extend(corrections);
        }
        (forms, typed_forms, weight)
    }
    /// The candidates: the best documents of one walk by their word score, and the documents
    /// named by the query. `limited_group` then scores them in full.
    #[timed(search)]
    pub(super) fn walk_group(
        &self,
        plan: &RankPlan,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
    ) -> RankedGroup {
        let stats = self.stats();
        let index: &'a I = self.index;
        let plain_xpaths: Vec<XPathId> = ctxs
            .iter()
            .filter(|ctx| !ctx.row_keyed)
            .map(|ctx| ctx.xpath)
            .collect();
        let fuzzy = plan
            .tiers
            .iter()
            .any(|tier| matches!(tier, Tier::Fuzzy(_)))
            .then(|| plan_fuzzy_spec(plan));
        // without a source of partial matches every word is required
        let partial = plan
            .tiers
            .iter()
            .any(|tier| matches!(tier, Tier::AllButOne(_) | Tier::Any(_)));

        let words: Vec<(Vec<FieldForm<'a>>, f32)> = plan
            .clauses
            .iter()
            .map(|clause| {
                let (forms, _, weight) = self.word_forms(clause, ctxs, &plain_xpaths, fuzzy);
                (forms, weight)
            })
            .collect();
        let total: f32 = words.iter().map(|(_, weight)| weight).sum();
        let rows = RowMap::new(self.index.row_tables());
        let deleted = |doc: DocId| index.is_deleted(doc);
        let mut scorers: Vec<BoxScorer<'_>> = Vec::with_capacity(words.len());
        for (forms, weight) in &words {
            if *weight <= 0.0 {
                continue;
            }
            let fields: Vec<WordField<'_>> = ctxs
                .iter()
                .enumerate()
                // array fields hold rows, not documents: not walked yet
                .filter(|(_, ctx)| !ctx.row_keyed)
                .map(|(field, ctx)| WordField {
                    forms: forms
                        .iter()
                        .filter(|(number, _)| *number == field)
                        .filter_map(|(_, form)| TermScorer::new(&stats, form.as_ref(index, field)))
                        .map(|term| {
                            if ctx.row_keyed {
                                Form::array(term, &rows, &deleted)
                            } else {
                                Form::plain(term)
                            }
                        })
                        .collect(),
                    band: ctx.limits.into(),
                    name_field: !ctx.row_keyed && ctx.exact_xpath.is_some(),
                })
                .collect();
            scorers.push(Box::new(WordScorer::new(weight / total, fields)));
        }

        let mut found: HashMap<DocId, SearchHit> = HashMap::new();
        // a required word nothing holds: no document matches
        if partial || scorers.len() == plan.clauses.len() {
            let coverage = (!partial).then_some(1.0);
            let (walked, _) = top_k_with_any(
                &stats,
                &mut scorers,
                k.max(WALK_KEEP),
                coverage,
                restrict,
                0,
            );
            for hit in walked {
                let hit = wand_hit_to_search_hit(hit);
                found.insert(hit.doc_id, hit);
            }
        }

        // documents whose name is the query, or a run of its words
        let shares = self.name_shares(plan, ctxs, restrict);
        let mut named: RoaringTreemap = shares.keys().copied().collect();
        for tier in &plan.tiers {
            if let Tier::Name { keys, .. } = tier {
                named |= self.name_docs(keys, ctxs, false);
                named |= self.name_docs(keys, ctxs, true);
            }
        }
        if let Some(allowed) = restrict {
            named &= allowed;
        }
        for doc_id in named {
            found
                .entry(doc_id)
                .or_insert_with(|| SearchHit {
                    doc_id,
                    ..SearchHit::default()
                })
                .name_share = 1.0;
        }

        // how much of its title the query covers
        let exact = plan.tiers.iter().find_map(|tier| match tier {
            Tier::Exact(Query::Exact(raw)) => Some(raw.as_str()),
            _ => None,
        });
        for hit in found.values_mut() {
            hit.base = hit.score;
            hit.name_share = hit
                .name_share
                .max(shares.get(&hit.doc_id).copied().unwrap_or(0.0));
            if let Some(raw) = exact {
                hit.name_share = hit.name_share.max(self.exact_share(raw, hit.doc_id, ctxs));
            }
        }

        self.limited_group(plan, ctxs, found.into_values().collect())
    }
    /// Finds every clause in every field of the hits and returns the clauses' weights.
    fn match_clauses(
        &self,
        plan: &RankPlan,
        ctxs: &[FieldCtx],
        hits: &mut [SearchHit],
        slots: &mut [Vec<FieldMatch>],
    ) -> Vec<f32> {
        let stats = self.stats();
        let rows = RowMap::new(self.index.row_tables());
        let index: &'a I = self.index;
        let plain_xpaths: Vec<XPathId> = ctxs
            .iter()
            .filter(|ctx| !ctx.row_keyed)
            .map(|ctx| ctx.xpath)
            .collect();
        let fuzzy = plan
            .tiers
            .iter()
            .any(|tier| matches!(tier, Tier::Fuzzy(_)))
            .then(|| plan_fuzzy_spec(plan));

        for hit in hits.iter_mut() {
            hit.mask = 0;
        }
        let mut weights = Vec::with_capacity(plan.clauses.len());
        for (clause_index, clause) in plan.clauses.iter().enumerate() {
            let (forms, typed_forms, weight) = self.word_forms(clause, ctxs, &plain_xpaths, fuzzy);
            weights.push(weight);

            for (number, (field, form)) in forms.iter().enumerate() {
                let Some(&ctx) = ctxs.get(*field) else {
                    continue;
                };
                let name_field = !ctx.row_keyed && ctx.exact_xpath.is_some();
                let Some(mut scorer) = TermScorer::new(&stats, form.as_ref(index, *field)) else {
                    continue;
                };
                for (hit, fields) in hits.iter_mut().zip(slots.iter_mut()) {
                    let (found, quality) = if ctx.row_keyed {
                        best_row(&mut scorer, &stats, &rows, hit.doc_id)
                    } else {
                        scorer.advance_to(hit.doc_id);
                        if scorer.doc() == Some(hit.doc_id) {
                            scorer.evidence(&stats, name_field)
                        } else {
                            (0.0, 0.0)
                        }
                    };
                    if found <= 0.0 {
                        continue;
                    }
                    hit.mask |= 1u64 << clause_index;
                    if let Some(slot) = fields.get_mut(*field) {
                        slot.add(ClauseMatch {
                            clause: clause_index,
                            found,
                            quality,
                            corrected: number >= typed_forms,
                        });
                    }
                }
            }
        }
        for hit in hits.iter_mut() {
            hit.matched_terms = hit.mask.count_ones() as usize;
        }
        weights
    }

    /// The idf of a clause: of its commonest form in the field most documents have. The same
    /// on every shard. Array fields count rows, so they are used only when no other field has
    /// the clause. 0 when no document has it.
    fn clause_weight(&self, forms: &[FieldForm<'a>], ctxs: &[FieldCtx]) -> f32 {
        let stats = self.stats();
        for array_fields in [false, true] {
            let known: Vec<(u64, f32)> = forms
                .iter()
                .filter(|(field, _)| {
                    ctxs.get(*field)
                        .is_some_and(|ctx| ctx.row_keyed == array_fields)
                })
                .filter_map(|(_, form)| {
                    let docs = stats.doc_count(form.xpath);
                    let can_match = if form.any {
                        form.lists.iter().any(|&(_, doc_freq)| doc_freq > 0)
                    } else {
                        form.lists.iter().all(|&(_, doc_freq)| doc_freq > 0)
                    };
                    let idf: f32 = form
                        .lists
                        .iter()
                        .map(|&(_, doc_freq)| bm25_idf(doc_freq, docs))
                        .sum();
                    (can_match && idf > 0.0).then_some((docs, idf))
                })
                .collect();
            let largest = known.iter().map(|&(docs, _)| docs).max().unwrap_or(0);
            let weight = known
                .iter()
                .filter(|&&(docs, _)| docs == largest)
                .map(|&(_, idf)| idf)
                .reduce(f32::min);
            if let Some(weight) = weight {
                return weight;
            }
        }
        0.0
    }

    /// The typo corrections of a clause, as forms worth 1 / (1 + edits).
    fn corrections(
        &self,
        clause: &Query,
        ctxs: &[FieldCtx],
        plain_xpaths: &[XPathId],
        spec: FuzzySpec,
        weight: f32,
    ) -> Vec<FieldForm<'a>> {
        let Some(word) = typed_word(clause) else {
            return Vec::new();
        };
        if weight > 0.0 && self.likely_typo(word, plain_xpaths, spec).is_none() {
            return Vec::new();
        }
        let opts = fuzzy_options(word, Fuzziness::Auto, spec);
        let mut out = Vec::new();
        for (field, ctx) in ctxs.iter().enumerate() {
            let candidates = match self.corpus {
                Some(corpus) => corpus
                    .fuzzy(ctx.xpath, &FuzzyKey::new(word, opts))
                    .unwrap_or_default(),
                None => self.fuzzy_candidates(word, ctx.xpath, opts),
            };
            let expansions = select_expansions(
                word,
                candidates
                    .into_iter()
                    .map(|found| (found.term, found.edits, found.doc_freq)),
                spec.max_expansions,
            );
            let doc_freq = blended_doc_freq(&expansions);
            for expansion in expansions {
                // the typed word itself already is a form
                if expansion.edits == 0 && weight > 0.0 {
                    continue;
                }
                let (source, _) = self.term_source(&expansion.term, ctx.xpath);
                out.push((
                    field,
                    FormLists {
                        xpath: ctx.xpath,
                        lists: vec![(source, doc_freq)],
                        weight: 1000 / (1 + u16::from(expansion.edits)),
                        any: false,
                        phrase: None,
                    },
                ));
            }
        }
        out
    }
    /// How close the words are in every text field. Array fields get none: their words may be
    /// in different rows.
    fn measure_closeness(
        &self,
        plan: &RankPlan,
        ctxs: &[FieldCtx],
        hits: &mut [SearchHit],
        slots: &mut [Vec<FieldMatch>],
    ) {
        let (fields, xpaths): (Vec<usize>, Vec<XPathId>) = ctxs
            .iter()
            .enumerate()
            .filter(|(_, ctx)| !ctx.row_keyed)
            .map(|(field, ctx)| (field, ctx.xpath))
            .unzip();
        // `hits` is sorted by document
        let docs: Vec<DocId> = hits.iter().map(|hit| hit.doc_id).collect();
        self.apply_density(hits, &plan.terms, &xpaths, |doc, number, density| {
            let slot = docs
                .binary_search(&doc)
                .ok()
                .and_then(|at| slots.get_mut(at))
                .zip(fields.get(number))
                .and_then(|(fields, &field)| fields.get_mut(field));
            if let Some(slot) = slot
                && !slot.name_field
            {
                slot.extra = density;
            }
        });
    }

    /// A name field that is a name once typos are corrected ("Chiller" for "chiler"): no longer
    /// than the words it matches, at least one of them through a correction.
    fn find_corrected_names(
        &self,
        ctxs: &[FieldCtx],
        hits: &[SearchHit],
        slots: &mut [Vec<FieldMatch>],
    ) {
        let stats = self.stats();
        for (hit, fields) in hits.iter().zip(slots.iter_mut()) {
            for (slot, ctx) in fields.iter_mut().zip(ctxs) {
                if slot.name_field && slot.clauses.iter().any(|clause| clause.corrected) {
                    slot.corrected_name = stats
                        .doc_len(hit.doc_id, ctx.xpath)
                        .is_some_and(|len| len as usize <= slot.clauses.len());
                }
            }
        }
    }

    /// How much of the query the value of every name field is, and whether it is all of it.
    fn measure_names(
        &self,
        plan: &RankPlan,
        ctxs: &[FieldCtx],
        hits: &[SearchHit],
        slots: &mut [Vec<FieldMatch>],
    ) {
        let candidates: RoaringTreemap = hits
            .iter()
            .filter(|hit| hit.name_share > 0.0)
            .map(|hit| hit.doc_id)
            .collect();
        if candidates.is_empty() {
            return;
        }
        let exact = plan.tiers.iter().find_map(|tier| match tier {
            Tier::Exact(Query::Exact(raw)) => Some(raw.as_str()),
            _ => None,
        });
        for (field, ctx) in ctxs.iter().enumerate() {
            if ctx.row_keyed || ctx.exact_xpath.is_none() {
                continue;
            }
            let only = std::slice::from_ref(ctx);
            let shares = self.name_shares(plan, only, Some(&candidates));
            let (mut whole, mut qualified) = (RoaringTreemap::new(), RoaringTreemap::new());
            for tier in &plan.tiers {
                if let Tier::Name { keys, .. } = tier {
                    whole |= self.name_docs(keys, only, false);
                    qualified |= self.name_docs(keys, only, true);
                }
            }
            for (hit, fields) in hits.iter().zip(slots.iter_mut()) {
                if hit.name_share <= 0.0 {
                    continue;
                }
                let Some(slot) = fields.get_mut(field) else {
                    continue;
                };
                let same_name = whole.contains(hit.doc_id);
                slot.whole_value = same_name
                    && exact.is_some_and(|raw| self.exact_share(raw, hit.doc_id, only) >= 1.0);
                let named =
                    same_name || shares.contains_key(&hit.doc_id) || qualified.contains(hit.doc_id);
                let mut share: f32 = if named { 1.0 } else { 0.0 };
                if let Some(raw) = exact
                    && share < 1.0
                    && !slot.whole_value
                {
                    share = share.max(self.exact_share(raw, hit.doc_id, only));
                }
                slot.extra = share.min(1.0);
            }
        }
    }
}

/// The best array row of `doc` for one form. Rows are never added up, or long lists would win.
fn best_row(
    scorer: &mut TermScorer<'_>,
    stats: &dyn SearchStats,
    rows: &RowMap<'_>,
    doc: DocId,
) -> (f32, f32) {
    let Some(first) = rows.first_row_from(doc) else {
        return (0.0, 0.0);
    };
    let end = rows
        .first_row_from(doc.saturating_add(1))
        .unwrap_or(u64::MAX);
    scorer.advance_to(first);
    let mut best = (0.0f32, 0.0f32);
    while scorer.doc().is_some_and(|row| row < end) {
        let (found, quality) = scorer.evidence(stats, false);
        if (quality, found) > (best.1, best.0) {
            best = (found, quality);
        }
        scorer.next();
    }
    best
}
