//! Ranking in tiers: retrieval, the cascade, name shares, density and features.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use ahash::{HashSet, HashSetExt};
use core_index::analyzer::text_analyzer::{NAME_KEY, QUALIFIED_NAME_KEY};
use core_index::array_rows::RowMap;
use core_index::posting::Posting;
use core_index::posting::cursor::TermCursor;
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::{DocId, XPathId, position_start};
use core_protocol::command_response_definitions::MatchMode;
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::ast::{PhraseTerm, Query};
use crate::executor::retrieval::{BuiltScorer, has_scorer_tree};
use crate::planner::{RankPlan, Tier};
use crate::ranking::{ANY_POOL_SIZE, MAX_CLAUSES, MIN_COVERAGE, POOL_SIZE, RankedGroup, finalize};
use crate::resolver::FieldCtx;
use crate::wand::WandHit;
use crate::{ScoredPosting, SearchHit};

use super::evaluate::query_has_exact;
use super::fuzzy::plan_fuzzy_spec;
use super::phrase::{OUT_OF_ORDER, min_cover_span, phrase_matches};
use super::retrieval::{grouped_parts, top_k_from_hits, wand_hit_to_search_hit};
use super::term_lists::{FormCursors, FormLists, LeafForms, postings_of_cursor};
use super::{EvalMode, EvalOutcome, QueryExecutor};

impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    #[must_use]
    pub fn rank(
        &self,
        query: Option<&Query>,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
        match_mode: MatchMode,
        plan: &RankPlan,
    ) -> Vec<SearchHit> {
        finalize(
            vec![self.rank_features(query, ctxs, k, restrict, match_mode, plan)],
            k,
        )
    }

    //now rank has multiple methods basically it works the same
    pub fn rank_retrieve(
        &self,
        query: Option<&Query>,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
        match_mode: MatchMode, // plan: RankPlan
    ) -> Vec<SearchHit> {
        if k == 0
            || restrict.is_some_and(RoaringTreemap::is_empty)
            || self.index.doc_range().is_none()
        {
            return Vec::new();
        }
        let unscored = |doc_id: DocId| SearchHit {
            doc_id,
            matched_terms: 0,
            weight_sum: 0,
            distance_factor: 1.0,
            score: 0.0,
            tier: 0,
            ..SearchHit::default()
        };

        //no query
        let Some(query) = query else {
            //filter-only search: every score is 0, so the top k are the first k ids
            return restrict.map_or_else(Vec::new, |allowed| {
                allowed.iter().take(k).map(unscored).collect()
            });
        };

        //explicit match_all
        if matches!(query, Query::MatchAll) {
            return restrict.map_or_else(
                || {
                    self.index.doc_range().map_or_else(Vec::new, |(min, max)| {
                        (min..=max)
                            .filter(|id| !self.index.is_deleted(*id))
                            .take(k)
                            .map(unscored)
                            .collect()
                    })
                },
                |allowed| allowed.iter().take(k).map(unscored).collect(),
            );
        }

        if let Query::Exact(raw) = query {
            return self.exact_hits(raw, ctxs, k, restrict);
        }
        if let Query::ExactField(raw) = query {
            return self.exact_field_hits(raw, ctxs, k, restrict);
        }

        let filtered: Vec<FieldCtx>;
        let ctxs: &[FieldCtx] = if query_has_exact(query) {
            ctxs
        } else {
            filtered = ctxs.iter().copied().filter(|ctx| ctx.searchable).collect();
            &filtered
        };

        let mut by_doc: HashMap<DocId, SearchHit> = HashMap::new();

        match match_mode {
            MatchMode::BestFields => {
                //flat term queries rank all the plain fields together: cutting every field to
                //its own top k before adding the fields up drops contributions, and then a
                //document's score depends on k
                let plain_xpaths: Vec<XPathId> = ctxs
                    .iter()
                    .filter(|ctx| !ctx.row_keyed)
                    .map(|ctx| ctx.xpath)
                    .collect();
                let flat_hits = if plain_xpaths.is_empty() {
                    None
                } else {
                    self.execute_top_k_retrieval(query, &plain_xpaths, k, restrict)
                        .or_else(|| {
                            let plain: Vec<FieldCtx> =
                                ctxs.iter().copied().filter(|ctx| !ctx.row_keyed).collect();
                            self.execute_grouped_retrieval(
                                query, &plain, k, restrict, false, None, None, None,
                            )
                        })
                };
                let ranked_flat = flat_hits.is_some();
                for h in flat_hits.into_iter().flatten() {
                    let hit = wand_hit_to_search_hit(h);
                    by_doc
                        .entry(hit.doc_id)
                        .and_modify(|e| {
                            e.score += hit.score;
                            e.matched_terms = e.matched_terms.saturating_add(hit.matched_terms);
                            e.distance_factor = e.distance_factor.max(hit.distance_factor);
                        })
                        .or_insert(hit);
                }

                for &ctx in ctxs {
                    if ranked_flat && !ctx.row_keyed {
                        continue;
                    }
                    self.rank_single_field(query, ctx, k, restrict, &mut by_doc);
                }
            }
            MatchMode::CrossFields => {
                let flat_fields = ctxs.iter().all(|ctx| !ctx.row_keyed);
                // for "any word" queries both modes score the same (each field's match adds up), so
                // take WAND top-k instead of scoring every document that has one of the words
                if flat_fields && matches!(query, Query::Wand(_) | Query::Term(_)) {
                    return self.rank_retrieve(
                        Some(query),
                        ctxs,
                        k,
                        restrict,
                        MatchMode::BestFields,
                    );
                }
                // fuzzy over plain fields: one clause per word, its expansions in every field, a
                // document needing every word somewhere (the same rule `execute_scored_fuzzy`
                // applies), walked to the top k instead of scoring every match
                if flat_fields && matches!(query, Query::Fuzzy(..)) {
                    let xpaths: Vec<XPathId> = ctxs.iter().map(|ctx| ctx.xpath).collect();
                    if let Some(hits) = self.execute_top_k_retrieval(query, &xpaths, k, restrict) {
                        return hits.into_iter().map(wand_hit_to_search_hit).collect();
                    }
                }
                // flat queries (words and synonym groups, all of them or any of them): one
                // document at a time, instead of scoring every match and cutting to k after
                if flat_fields
                    && let Some(hits) = self
                        .execute_grouped_retrieval(query, ctxs, k, restrict, true, None, None, None)
                {
                    return hits.into_iter().map(wand_hit_to_search_hit).collect();
                }

                // nested shapes and array fields: a scorer tree instead of scoring every match
                let stats = self.stats();
                let rows = RowMap::new(self.index.row_tables());
                let mut leaves: Vec<LeafForms<'a>> = Vec::new();
                self.collect_leaves(query, ctxs, &mut leaves);
                let mut at = 0usize;
                match self.build_scorer(query, ctxs, &leaves, &mut at, &rows, &stats) {
                    BuiltScorer::Scorer(mut root) => {
                        return root
                            .top_k(&stats, k, restrict)
                            .into_iter()
                            .map(wand_hit_to_search_hit)
                            .collect();
                    }
                    BuiltScorer::NoMatch => return Vec::new(),
                    BuiltScorer::Unsupported => {}
                }
                return top_k_from_hits(self.cross_field_hits(query, ctxs, restrict), k);
            }
        }

        top_k_from_hits(by_doc.into_values(), k)
    }

    /// Every document `query` matches across the fields, scored (the `CrossFields` ranking before
    /// it is cut to k), so the cascade can take several tiers' top hits from one evaluation.
    fn cross_field_hits(
        &self,
        query: &Query,
        ctxs: &[FieldCtx],
        restrict: Option<&RoaringTreemap>,
    ) -> Vec<SearchHit> {
        let EvalOutcome::Scored(scored) = self.evaluate(query, ctxs, EvalMode::Rank) else {
            return Vec::new();
        };
        let mut by_doc: HashMap<DocId, SearchHit> = HashMap::with_capacity(scored.len());
        for p in scored {
            if !restrict.is_none_or(|a| a.contains(p.doc_id)) {
                continue;
            }
            let hit = search_hit_from_scored(&p);
            by_doc
                .entry(p.doc_id)
                .and_modify(|e| {
                    e.score += hit.score;
                    e.matched_terms = e.matched_terms.saturating_add(hit.matched_terms);
                    e.distance_factor = e.distance_factor.max(hit.distance_factor);
                })
                .or_insert(hit);
        }
        by_doc.into_values().collect()
    }

    /// The documents whose whole value in a name field is one of `keys`: level 0 the value as
    /// written, level 1 the value without its qualifier ("Tom Holland (author)").
    pub(super)fn name_docs(&self, keys: &[String], ctxs: &[FieldCtx], qualified: bool) -> RoaringTreemap {
        let marker = if qualified {
            QUALIFIED_NAME_KEY
        } else {
            NAME_KEY
        };
        let mut docs = RoaringTreemap::new();
        for ctx in ctxs.iter().filter(|ctx| !ctx.row_keyed) {
            let Some(xpath) = ctx.exact_xpath else {
                continue;
            };
            for key in keys {
                self.index
                    .doc_ids_into(&format!("{marker}{key}"), xpath, &mut docs);
            }
        }
        docs
    }

    /// Runs the plan's tiers. The name and exact tiers are hard tiers: what the query names
    /// comes first. Every other kind (phrase, fuzzy, all, all-but-one, any) is a source of
    /// candidates for the one relevance tier, where every hit is measured the same way: its raw
    /// BM25, the clauses it matches, how close its words are and how much of the query its name
    /// holds. `ranking::finalize` turns that into the score. Tiers are positions in the
    /// configured order (`plan.ranks`), so every group and shard numbers them the same.
    #[timed(search)]
    fn rank_cascade(
        &self,
        plan: &RankPlan,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
        match_mode: MatchMode,
    ) -> RankedGroup {
        let plain_xpaths: Vec<XPathId> = ctxs
            .iter()
            .filter(|ctx| !ctx.row_keyed)
            .map(|ctx| ctx.xpath)
            .collect();
        // under CrossFields a structured query is evaluated once (every match, scored) and each
        // source takes its own top hits from that. Not for flat queries: `rank_retrieve` ranks
        // those one document at a time, faster than scoring every match even once
        let flat_fields = ctxs.iter().all(|ctx| !ctx.row_keyed);
        let shared_query: Option<&Query> = match match_mode {
            MatchMode::CrossFields => plan.tiers.iter().find_map(|tier| match tier {
                Tier::All(query)
                    if !(matches!(query, Query::Wand(_) | Query::Term(_))
                        || has_scorer_tree(query, flat_fields)) =>
                {
                    Some(query)
                }
                _ => None,
            }),
            MatchMode::BestFields => None,
        };
        // the ranked pool: for a flat query of several words over plain fields (cross_fields),
        // the documents covering enough of the query's weight, in one WAND walk
        let pool_parts: Option<&Vec<Query>> = match match_mode {
            MatchMode::CrossFields if flat_fields => {
                plan.tiers.iter().find_map(|tier| match tier {
                    Tier::All(Query::And(parts))
                        if parts.len() >= 2
                            && grouped_parts(&Query::Wand(parts.clone()), false).is_some() =>
                    {
                        Some(parts)
                    }
                    _ => None,
                })
            }
            _ => None,
        };
        let mut shared_hits: Option<Vec<SearchHit>> = None;
        let mut ranked = |query: &Query,
                          fetch: usize,
                          allowed: Option<&RoaringTreemap>|
         -> Vec<SearchHit> {
            match shared_query {
                Some(shared) if shared == query => {
                    let all = shared_hits
                        .get_or_insert_with(|| self.cross_field_hits(shared, ctxs, restrict));
                    match allowed {
                        Some(allowed) => top_k_from_hits(
                            all.iter()
                                .filter(|hit| allowed.contains(hit.doc_id))
                                .cloned(),
                            fetch,
                        ),
                        None => top_k_from_hits(all.iter().cloned(), fetch),
                    }
                }
                _ => self.rank_retrieve(Some(query), ctxs, fetch, allowed.or(restrict), match_mode),
            }
        };

        // every document once, at its best (tier, level), with its highest raw score
        let keep = |found: &mut HashMap<DocId, SearchHit>, mut hit: SearchHit| {
            hit.base = hit.score;
            match found.entry(hit.doc_id) {
                Entry::Occupied(mut slot) => {
                    let known = slot.get_mut();
                    if (hit.tier, hit.level) < (known.tier, known.level) {
                        known.tier = hit.tier;
                        known.level = hit.level;
                    }
                    known.base = known.base.max(hit.base);
                    known.score = known.base;
                    known.name_share = known.name_share.max(hit.name_share);
                    known.matched_terms = known.matched_terms.max(hit.matched_terms);
                }
                Entry::Vacant(slot) => {
                    slot.insert(hit);
                }
            }
        };
        let mut found: HashMap<DocId, SearchHit> = HashMap::new();

        // hard tiers: what the query names
        let mut named_count = 0usize;
        for tier in &plan.tiers {
            let fetch = k.saturating_sub(named_count);
            if fetch == 0 {
                break;
            }
            match tier {
                Tier::Name { keys, score_with } => {
                    let mut named: HashSet<DocId> = HashSet::new();
                    for (level, qualified) in [(0u8, false), (1u8, true)] {
                        let docs = self.name_docs(keys, ctxs, qualified);
                        let fresh: RoaringTreemap = docs
                            .into_iter()
                            .filter(|doc| {
                                !named.contains(doc)
                                    && restrict.is_none_or(|limit| limit.contains(*doc))
                            })
                            .collect();
                        if fresh.is_empty() {
                            continue;
                        }
                        named.extend(fresh.iter());
                        let wanted = fetch.min(usize::try_from(fresh.len()).unwrap_or(usize::MAX));
                        let mut level_hits = ranked(score_with, wanted, Some(&fresh));
                        if level_hits.len() < wanted {
                            let scored: HashSet<DocId> =
                                level_hits.iter().map(|hit| hit.doc_id).collect();
                            let mut rest: Vec<DocId> =
                                fresh.iter().filter(|doc| !scored.contains(doc)).collect();
                            rest.sort_unstable();
                            rest.truncate(wanted - level_hits.len());
                            level_hits.extend(rest.into_iter().map(|doc_id| SearchHit {
                                doc_id,
                                ..SearchHit::default()
                            }));
                        }
                        for mut hit in level_hits {
                            hit.tier = plan.ranks.name;
                            hit.level = level;
                            hit.name_share = 1.0;
                            keep(&mut found, hit);
                        }
                    }
                }
                Tier::Exact(query) => {
                    // a title holding every typed token: a strong candidate, scored with the
                    // rest, its name share how much of the title the query covers
                    let Query::Exact(raw) = query else {
                        continue;
                    };
                    for mut hit in ranked(query, fetch, None) {
                        hit.tier = plan.ranks.relevance;
                        hit.level = 0;
                        hit.name_share = self.exact_share(raw, hit.doc_id, ctxs);
                        keep(&mut found, hit);
                    }
                    // not a hard tier: does not count toward filling the page
                    continue;
                }
                _ => {
                    continue;
                }
            }
            named_count = found.len();
        }

        // when the hard tiers already fill the page and come first, nothing the relevance
        // sources find could be shown
        let below_hard = plan.tiers.iter().all(|tier| match tier {
            Tier::Name { .. } => plan.ranks.name < plan.ranks.relevance,
            _ => true,
        });
        let filled = named_count >= k || (plan.stop_after > 0 && named_count >= plan.stop_after);
        let has_sources = plan
            .tiers
            .iter()
            .any(|tier| !matches!(tier, Tier::Name { .. } | Tier::Exact(_)));

        if has_sources && !(filled && below_hard) {
            // every document already found may come back from a source too
            let fetch = k.saturating_add(found.len());
            let mut relevance: HashMap<DocId, SearchHit> = HashMap::new();
            for tier in &plan.tiers {
                let hits = match tier {
                    Tier::Name { .. } | Tier::Exact(_) => {
                        continue;
                    }
                    Tier::All(_) if pool_parts.is_some() => {
                        let pool_query = Query::Wand(pool_parts.cloned().unwrap_or_default());
                        // the pool admits partial matches only when the plan has a source for them
                        let partial_allowed = plan
                            .tiers
                            .iter()
                            .any(|tier| matches!(tier, Tier::AllButOne(_) | Tier::Any(_)));
                        let min_coverage = if partial_allowed { MIN_COVERAGE } else { 1.0 };
                        // the "any word" source from the same walk, when the plan has one
                        let any_k = if plan.tiers.iter().any(|tier| matches!(tier, Tier::Any(_))) {
                            fetch.max(ANY_POOL_SIZE)
                        } else {
                            0
                        };
                        let mut any_hits: Vec<WandHit> = Vec::new();
                        let pool_hits = self
                            .execute_grouped_retrieval(
                                &pool_query,
                                ctxs,
                                fetch.max(POOL_SIZE),
                                restrict,
                                true,
                                Some(min_coverage),
                                None,
                                (any_k > 0).then_some((&mut any_hits, any_k)),
                            )
                            .unwrap_or_default();
                        // the relevance sources share one tier and `keep` keeps a doc's best
                        // score, so both lists can go in here whatever the tiers' order
                        pool_hits
                            .into_iter()
                            .chain(any_hits)
                            .map(wand_hit_to_search_hit)
                            .collect()
                    }
                    // the pool already admits documents missing a word
                    Tier::AllButOne(_) | Tier::Any(_) if pool_parts.is_some() => {
                        continue;
                    }
                    // the pool's walk already took the "any word" documents
                    Tier::AllButOne(Query::Wand(parts)) => {
                        // an OR of the words' ANDs, each with one word left out
                        let alternatives: Vec<Query> = (0..parts.len())
                            .map(|left_out| {
                                Query::And(
                                    parts
                                        .iter()
                                        .enumerate()
                                        .filter(|(index, _)| *index != left_out)
                                        .map(|(_, part)| part.clone())
                                        .collect(),
                                )
                            })
                            .collect();
                        ranked(&Query::Or(alternatives), fetch, None)
                    }
                    // flat query over plain fields: the AND walked once, with the phrase as a
                    // clause that must match, instead of collecting the phrase's documents first
                    Tier::Phrase { terms, score_with }
                        if matches!(match_mode, MatchMode::CrossFields)
                            && flat_fields
                            && grouped_parts(score_with, false)
                                .is_some_and(|(conjunctive, _)| conjunctive) =>
                    {
                        self.execute_grouped_retrieval(
                            score_with,
                            ctxs,
                            fetch,
                            restrict,
                            true,
                            None,
                            Some(terms.as_slice()),
                            None,
                        )
                        .map(|hits| hits.into_iter().map(wand_hit_to_search_hit).collect())
                        .unwrap_or_default()
                    }
                    Tier::Phrase { terms, score_with } => {
                        let matched = self.phrase_docs(terms, ctxs);
                        let allowed: RoaringTreemap = match restrict {
                            Some(limit) => {
                                matched.iter().filter(|doc| limit.contains(**doc)).collect()
                            }
                            None => matched.into_iter().collect(),
                        };
                        if allowed.is_empty() {
                            continue;
                        }
                        ranked(score_with, fetch, Some(&allowed))
                    }
                    Tier::Fuzzy(Query::Fuzzy(raw, _, spec))
                        if self.all_words_known(raw, &plain_xpaths, *spec) =>
                    {
                        continue;
                    }
                    // a larger pool, so pages with more words survive until they are scored
                    Tier::Any(query) => ranked(query, fetch.max(ANY_POOL_SIZE), None),
                    Tier::All(query) | Tier::AllButOne(query) | Tier::Fuzzy(query) => {
                        ranked(query, fetch, None)
                    }
                };
                for mut hit in hits {
                    hit.tier = plan.ranks.relevance;
                    hit.level = 0;
                    keep(&mut relevance, hit);
                }
            }

            // A document whose name is a run of the query's words is what the query is about:
            // "Vera Wang was born in March" is about Vera Wang. Every candidate is checked,
            // wherever it came from, and named documents no source found are added.
            let shares = self.name_shares(plan, ctxs, restrict);
            let missing: RoaringTreemap = shares
                .keys()
                .copied()
                .filter(|doc| !relevance.contains_key(doc))
                .collect();
            if !missing.is_empty() {
                let missing_count = usize::try_from(missing.len()).unwrap_or(usize::MAX);
                let scored: Vec<SearchHit> = match pool_parts {
                    Some(parts) => self
                        .execute_grouped_retrieval(
                            &Query::Wand(parts.clone()),
                            ctxs,
                            missing_count,
                            Some(&missing),
                            true,
                            None,
                            None,
                            None,
                        )
                        .map(|hits| hits.into_iter().map(wand_hit_to_search_hit).collect())
                        .unwrap_or_default(),
                    None if plan.clauses.len() >= 2 => ranked(
                        &Query::Wand(plan.clauses.clone()),
                        missing_count,
                        Some(&missing),
                    ),
                    None => match plan.clauses.first() {
                        Some(clause) => ranked(clause, missing_count, Some(&missing)),
                        None => Vec::new(),
                    },
                };
                let scored_docs: HashSet<DocId> = scored.iter().map(|hit| hit.doc_id).collect();
                let unscored =
                    missing
                        .iter()
                        .filter(|doc| !scored_docs.contains(doc))
                        .map(|doc_id| SearchHit {
                            doc_id,
                            ..SearchHit::default()
                        });
                for mut hit in scored.into_iter().chain(unscored) {
                    hit.tier = plan.ranks.relevance;
                    hit.level = 0;
                    keep(&mut relevance, hit);
                }
            }
            for (doc, mut hit) in relevance {
                hit.name_share = shares.get(&doc).copied().unwrap_or(0.0);
                keep(&mut found, hit);
            }
        }

        let mut hits: Vec<SearchHit> = found.into_values().collect();
        let clause_weights = self.clause_masks(&plan.clauses, ctxs, &mut hits);
        self.apply_density(&mut hits, &plan.terms, &plain_xpaths, |_, _, _| {});
        RankedGroup {
            hits,
            clause_weights,
            fields:None
        }
    }

    /// Sets each hit's `mask` (the clauses it matches in some plain field, by any form) and
    /// returns each clause's weight: the idf of its form in the field most documents have (the
    /// lowest there), as WAND weighs coverage. A clause no document has weighs 0, so an unknown
    /// word never counts against coverage. Empty when there is nothing to measure.
    #[timed(search)]
    pub(super) fn name_shares(
        &self,
        plan: &RankPlan,
        ctxs: &[FieldCtx],
        restrict: Option<&RoaringTreemap>,
    ) -> HashMap<DocId, f32> {
        let mut shares: HashMap<DocId, f32> = HashMap::new();
        if plan.words.is_empty() {
            return shares;
        }
        let stats = self.stats();
        let spec = plan_fuzzy_spec(plan);
        let plain_xpaths: Vec<XPathId> = ctxs
            .iter()
            .filter(|ctx| !ctx.row_keyed)
            .map(|ctx| ctx.xpath)
            .collect();
        let weight_of = |word: &str| -> f32 {
            // a likely typo weighs as its correction would: a village named like the typo
            // ("Holand") must not hold most of the query's weight because the typo is rare
            let correction = self.likely_typo(word, &plain_xpaths, spec);
            ctxs.iter()
                .filter(|ctx| !ctx.row_keyed)
                .filter_map(|ctx| {
                    let doc_freq =
                        correction.unwrap_or_else(|| self.term_doc_freq(word, ctx.xpath));
                    let docs = stats.doc_count(ctx.xpath);
                    (doc_freq > 0 && docs > 0).then(|| crate::bm25::bm25_idf(doc_freq, docs))
                })
                .reduce(f32::min)
                .unwrap_or(0.0)
        };
        let mut weights: HashMap<&str, f32> = plan
            .words
            .iter()
            .map(|word| (word.as_str(), weight_of(word)))
            .collect();
        // a word no document has (a typo nothing corrected) still is part of the query: it
        // weighs as much as the rarest known word, so a name holding only the others is partial
        let rarest = weights.values().copied().fold(0.0f32, f32::max);
        for weight in weights.values_mut() {
            if *weight == 0.0 {
                *weight = rarest;
            }
        }
        let total: f32 = plan.words.iter().map(|word| weights[word.as_str()]).sum();
        if total > 0.0 {
            // the documents a run names, plain and qualified, within the filter
            let named_by = |key: &String| -> Vec<DocId> {
                [false, true]
                    .into_iter()
                    .flat_map(|qualified| {
                        self.name_docs(std::slice::from_ref(key), ctxs, qualified)
                    })
                    .filter(|doc| restrict.is_none_or(|limit| limit.contains(*doc)))
                    .collect()
            };
            // longer runs first: a word of a name some page has ("modine" in "matthew modine")
            // belongs to that name, so the page "Modine" is not what the query is about. A word
            // no longer name holds is still a name ("iraq" in "Iraq has borders").
            let (longer, single): (Vec<&String>, Vec<&String>) =
                plan.named_runs.iter().partition(|key| key.contains(' '));
            let mut runs: Vec<(&String, Vec<DocId>)> = Vec::with_capacity(plan.named_runs.len());
            let mut in_a_name: HashSet<&str> = HashSet::new();
            for key in longer {
                let docs = named_by(key);
                if !docs.is_empty() {
                    in_a_name.extend(key.split(' '));
                }
                runs.push((key, docs));
            }
            for key in single {
                if !in_a_name.contains(key.as_str()) {
                    runs.push((key, named_by(key)));
                }
            }
            for (key, docs) in runs {
                let held: f32 = key.split(' ').filter_map(|word| weights.get(word)).sum();
                let share = (held / total).min(1.0);
                for doc in docs {
                    let best = shares.entry(doc).or_insert(0.0);
                    *best = best.max(share);
                }
            }
        }

        shares
    }

    /// How much of a document's exact value the typed tokens cover: 1 when the title is the
    /// query's tokens and nothing else, less the more words it has beyond them. Best over the
    /// exact fields; 0 when no length is known.
    pub(super)fn exact_share(&self, raw: &str, doc: DocId, ctxs: &[FieldCtx]) -> f32 {
        let tokens: HashSet<&str> = Self::exact_text(raw).split_whitespace().collect();
        if tokens.is_empty() {
            return 0.0;
        }
        let stats = self.stats();
        ctxs.iter()
            .filter(|ctx| !ctx.row_keyed)
            .filter_map(|ctx| Some((ctx.exact_xpath?, ctx.exact?)))
            // only a field that holds every token for this document says how much of it matched
            .filter(|&(xpath, mode)| {
                tokens.iter().all(|token| {
                    let mut cursor = self.open_term_cursor(&Self::exact_token(token, mode), xpath);
                    cursor.advance_to(doc);
                    cursor.doc_id() == Some(doc)
                })
            })
            .filter_map(|(xpath, _)| stats.doc_len(doc, xpath))
            .filter(|&len| len > 0)
            .map(|len| (f32_of(count_u32(tokens.len())) / f32_of(len)).min(1.0))
            .fold(0.0, f32::max)
    }

    #[timed(search)]
    fn clause_masks(
        &self,
        clauses: &[Query],
        ctxs: &[FieldCtx],
        hits: &mut [SearchHit],
    ) -> Vec<f32> {
        for hit in hits.iter_mut() {
            hit.mask = 0;
        }
        if clauses.is_empty() || clauses.len() > MAX_CLAUSES {
            return Vec::new();
        }
        let stats = self.stats();
        let mut weights = Vec::with_capacity(clauses.len());
        let mut clause_forms: Vec<Vec<FormLists<'a>>> = Vec::with_capacity(clauses.len());
        for clause in clauses {
            let forms: Vec<FormLists<'a>> = ctxs
                .iter()
                .filter(|ctx| !ctx.row_keyed)
                .flat_map(|&ctx| self.clause_forms(clause, ctx))
                .filter(|form| {
                    !form.lists.is_empty()
                        && (if form.any {
                            form.lists.iter().any(|(list, _)| !list.is_empty())
                        } else {
                            form.lists.iter().all(|(list, _)| !list.is_empty())
                        })
                })
                .collect();
            let largest = forms
                .iter()
                .map(|form| stats.doc_count(form.xpath))
                .max()
                .unwrap_or(0);
            let weight = forms
                .iter()
                .filter(|form| stats.doc_count(form.xpath) == largest)
                .map(|form| {
                    form.lists
                        .iter()
                        .map(|(_, doc_freq)| crate::bm25::bm25_idf(*doc_freq, largest))
                        .sum::<f32>()
                })
                .reduce(f32::min)
                .unwrap_or(0.0);
            weights.push(weight);
            clause_forms.push(forms);
        }
        let mut order: Vec<usize> = (0..hits.len()).collect();
        order.sort_unstable_by_key(|&i| hits.get(i).map(|hit| hit.doc_id));

        let index: &'a I = self.index;
        for (clause_index, forms) in clause_forms.iter().enumerate() {
            let mut cursors: Vec<FormCursors<'_>> = forms
                .iter()
                .map(|form| {
                    (
                        form.any,
                        form.phrase.as_ref(),
                        form.lists
                            .iter()
                            .map(|(source, _)| source.open(index).0)
                            .collect(),
                    )
                })
                .collect();
            for &i in &order {
                let Some(hit) = hits.get_mut(i) else {
                    continue;
                };
                let doc = hit.doc_id;
                let on = |cursor: &mut TermCursor<'_>| {
                    cursor.advance_to(doc);
                    cursor.doc_id() == Some(doc)
                };
                let matched = cursors.iter_mut().any(|(any, phrase, form)| {
                    if *any {
                        return form.iter_mut().any(on);
                    }
                    if !form.iter_mut().all(on) {
                        return false;
                    }
                    let Some(offsets) = phrase else {
                        return true;
                    };
                    let mut buffers: Vec<Vec<u32>> = vec![Vec::new(); form.len()];
                    let read = form
                        .iter_mut()
                        .zip(buffers.iter_mut())
                        .all(|(cursor, buffer)| cursor.positions_into(buffer).is_ok());
                    let lists: Vec<&[u32]> = buffers.iter().map(Vec::as_slice).collect();
                    read && phrase_matches(&lists, offsets)
                });
                if matched {
                    hit.mask |= 1u64 << clause_index;
                }
            }
        }
        for hit in hits.iter_mut() {
            hit.matched_terms = hit.mask.count_ones() as usize;
        }

        weights
    }

    /// A phrase scored like the AND of its words, on the documents where the words form the
    /// phrase.
    pub(super) fn score_phrase_as_words(
        &self,
        terms: &[PhraseTerm],
        ctxs: &[FieldCtx],
    ) -> Vec<ScoredPosting> {
        let mut matched: Vec<DocId> = self.phrase_docs(terms, ctxs).into_iter().collect();
        if matched.is_empty() {
            return Vec::new();
        }
        matched.sort_unstable();

        let stats = self.stats();
        let mut acc: HashMap<DocId, ScoredPosting> = HashMap::new();
        let mut doc_len: HashMap<DocId, Option<u32>> = HashMap::new();
        let mut scored: Vec<ScoredPosting> = Vec::new();
        for ctx in ctxs.iter().filter(|ctx| !ctx.row_keyed) {
            doc_len.clear();
            for term in terms {
                let doc_freq = self.term_doc_freq(&term.text, ctx.xpath);
                let kept =
                    postings_of_cursor(self.open_term_cursor(&term.text, ctx.xpath), &matched);
                scored.clear();
                crate::bm25::score_term_into(
                    &stats,
                    &kept,
                    ctx.xpath,
                    doc_freq,
                    &mut doc_len,
                    &mut scored,
                );
                for hit in scored.clone() {
                    match acc.entry(hit.doc_id) {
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
        acc.into_values().collect()
    }

    /// Documents containing the phrase in at least one plain field.
    fn phrase_docs(&self, terms: &[PhraseTerm], ctxs: &[FieldCtx]) -> HashSet<DocId> {
        let phrase = Query::Phrase(terms.to_vec());
        let mut docs = HashSet::new();
        for &ctx in ctxs.iter().filter(|ctx| !ctx.row_keyed) {
            if let Some(leaf) = self.leaf(&phrase, ctx) {
                docs.extend(leaf.postings.items().iter().map(|p| p.doc_id));
            }
        }
        docs
    }

    /// Multiplies each hit's score by 1 + `DENSITY_BOOST` × how close together its words are, in
    /// its best field: the span of the words as typed against the span they take in the field
    /// (1 when they form the phrase), times the share of the query's words the field holds, so
    /// a page with two of four words side by side gets less than one with all four. A field
    /// needs at least two of the words to count; hits without one keep their score.
    pub(super) fn apply_density(
        &self,
        hits: &mut [SearchHit],
        terms: &[PhraseTerm],
        xpaths: &[XPathId],
        mut on_field: impl FnMut(DocId, usize, f32),
    ) {
        for hit in hits.iter_mut() {
            hit.distance_factor = 0.0;
        }

        if terms.len() < 2 || hits.is_empty() {
            return;
        }

        // hits in doc id order, so every cursor only moves forward
        let mut order: Vec<usize> = (0..hits.len()).collect();
        order.sort_unstable_by_key(|&i| hits.get(i).map(|hit| hit.doc_id));

        // every word's cursor in every field
        let mut fields: Vec<Vec<TermCursor<'a>>> = xpaths
            .iter()
            .map(|&xpath| {
                terms
                    .iter()
                    .map(|term| self.open_term_cursor(&term.text, xpath))
                    .collect()
            })
            .collect();

        let mut buffers: Vec<Vec<u32>> = vec![Vec::new(); terms.len()];
        let mut held: Vec<usize> = Vec::with_capacity(terms.len());

        for &i in &order {
            let Some(hit) = hits.get_mut(i) else {
                continue;
            };
            let doc = hit.doc_id;
            let mut best: Option<f32> = None;
             for (field, cursors) in fields.iter_mut().enumerate() {
                // the words this field of the document holds, in the order they were typed
                held.clear();
                for (t, (cursor, buffer)) in cursors.iter_mut().zip(buffers.iter_mut()).enumerate()
                {
                    cursor.advance_to(doc);
                    if cursor.doc_id() == Some(doc) && cursor.positions_into(buffer).is_ok() {
                        held.push(t);
                    }
                }
                if held.len() < 2 {
                    continue;
                }
                let positions: Vec<&[u32]> = held
                    .iter()
                    .filter_map(|&t| buffers.get(t))
                    .map(Vec::as_slice)
                    .collect();
                let Some(span) = min_cover_span(&positions) else {
                    continue;
                };
                let offsets: Vec<u32> = held
                    .iter()
                    .filter_map(|&t| terms.get(t))
                    .map(|term| term.offset)
                    .collect();
                // the span of these words as typed, stopword gaps included ("king of the hill" -> 4)
                let first = offsets.iter().copied().min().unwrap_or(0);
                let last = offsets.iter().copied().max().unwrap_or(0);
                let ideal = (last - first).saturating_add(1);
                let mut closeness = (f32_of(ideal) / f32_of(span.max(1))).min(1.0);
                // full credit only for the words in the order they were typed
                if !phrase_matches(&positions, &offsets) {
                    closeness *= OUT_OF_ORDER;
                }
                let density =
                    (closeness * f32_of(count_u32(held.len()))) / f32_of(count_u32(terms.len()));
                    on_field(doc, field, density);
                best = Some(best.map_or(density, |known| known.max(density)));
            }
            hit.distance_factor = best.unwrap_or(0.0);
        }
    }

    /// The candidates of one analyzer group with their raw evidence, not yet scored: several
    /// groups are merged by `ranking::finalize` before anything is scored.
    #[must_use]
    pub fn rank_features(
        &self,
        query: Option<&Query>,
        ctxs: &[FieldCtx],
        k: usize,
        restrict: Option<&RoaringTreemap>,
        match_mode: MatchMode,
        plan: &RankPlan,
    ) -> RankedGroup {
        if plan.tiers.is_empty() {
            let hits = self
                .rank_retrieve(query, ctxs, k, restrict, match_mode)
                .into_iter()
                .map(|mut hit| {
                    hit.base = hit.score;
                    hit.distance_factor = 0.0;
                    hit.mask = 0;
                    hit.name_share = 0.0;
                    hit
                })
                .collect();
            return RankedGroup {
                hits,
                clause_weights: Vec::new(),
                fields:None
            };
        }
        let words_only = (1..=MAX_CLAUSES).contains(&plan.clauses.len())
            && ctxs.iter().all(|ctx| !ctx.row_keyed)
            && plan
                .clauses
                .iter()
                .all(|clause| matches!(clause, Query::Term(_) | Query::Synonym(_)));
        if words_only {
            return self.walk_group(plan, ctxs, k, restrict);
        }
        self.rank_cascade(plan, ctxs, k, restrict, match_mode)
    }

    fn rank_single_field(
        &self,
        query: &Query,
        ctx: FieldCtx,
        k: usize,
        restrict: Option<&RoaringTreemap>,
        by_doc: &mut HashMap<DocId, SearchHit>,
    ) {
        if !ctx.row_keyed {
            if let Some(hits) = self.execute_top_k_retrieval(query, &[ctx.xpath], k, restrict) {
                for h in hits {
                    let hit = wand_hit_to_search_hit(h);
                    by_doc
                        .entry(hit.doc_id)
                        .and_modify(|e| {
                            e.score += hit.score;
                            e.matched_terms = e.matched_terms.saturating_add(hit.matched_terms);
                            e.distance_factor = e.distance_factor.max(hit.distance_factor);
                        })
                        .or_insert(hit);
                }
                return;
            }

            // nested shapes: a scorer tree, not a full evaluate
            let stats = self.stats();
            let mut leaves: Vec<LeafForms<'a>> = Vec::new();
            self.collect_leaves(query, &[ctx], &mut leaves);
            let mut at = 0usize;
            let rows = RowMap::new(self.index.row_tables());
            match self.build_scorer(query, &[ctx], &leaves, &mut at, &rows, &stats) {
                BuiltScorer::Scorer(mut root) => {
                    for h in root.top_k(&stats, k, restrict) {
                        let hit = wand_hit_to_search_hit(h);
                        by_doc
                            .entry(hit.doc_id)
                            .and_modify(|e| {
                                e.score += hit.score;
                                e.matched_terms = e.matched_terms.saturating_add(hit.matched_terms);
                                e.distance_factor = e.distance_factor.max(hit.distance_factor);
                            })
                            .or_insert(hit);
                    }
                    return;
                }
                BuiltScorer::NoMatch => return,
                BuiltScorer::Unsupported => {}
            }
        }

        let EvalOutcome::Scored(scored) = self.evaluate(query, &[ctx], EvalMode::Rank) else {
            return;
        };

        for p in scored {
            if !restrict.is_none_or(|a| a.contains(p.doc_id)) {
                continue;
            }
            let hit = search_hit_from_scored(&p);
            by_doc
                .entry(p.doc_id)
                .and_modify(|e| {
                    e.score += hit.score;
                    e.matched_terms = e.matched_terms.saturating_add(hit.matched_terms);
                    e.distance_factor = e.distance_factor.max(hit.distance_factor);
                })
                .or_insert(hit);
        }
    }

    //helpers for highlights
    /// `term`'s posting for one document, read through a cursor: only the block holding the
    /// document is decoded, and only that document's positions and offsets are read.
    pub(super) fn posting_for(
        &self,
        term: &str,
        xpath: XPathId,
        page: &[(DocId, usize)],
    ) -> Vec<Option<Posting>> {
        let mut found: Vec<Option<Posting>> = vec![None; page.len()];
        let mut cursor = self.open_term_cursor(term, xpath);
        for &(doc_id, slot) in page {
            cursor.advance_to(doc_id);
            match cursor.doc_id() {
                None => {
                    break;
                }
                Some(at) if at != doc_id => {
                    continue;
                }
                Some(_) => {}
            }
            let mut positions = Vec::new();
            let mut offsets = Vec::new();
            if cursor.positions_into(&mut positions).is_err()
                || cursor.offsets_into(&mut offsets).is_err()
            {
                continue;
            }
            if let Some(entry) = found.get_mut(slot) {
                *entry = Some(Posting::with_weight_and_offsets(
                    doc_id,
                    positions,
                    offsets,
                    cursor.weight(),
                ));
            }
        }
        found
    }

    pub(super) fn offset_for(
        positions: &[u32],
        offsets: &[(u32, u32)],
        pos: u32,
    ) -> Option<(u32, u32)> {
        let idx = positions
            .binary_search_by_key(&pos, |p| position_start(*p))
            .ok()?;
        offsets.get(idx).copied()
    }
}

pub(super) fn slot_of(page: &[(DocId, usize)], doc: DocId) -> Option<usize> {
    let at = page.binary_search_by_key(&doc, |&(d, _)| d).ok()?;
    page.get(at).map(|&(_, slot)| slot)
}

pub(super) fn count_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

#[allow(
    clippy::cast_precision_loss,
    reason = "scores and counts are far below 2^24 where it matters"
)]
const fn f32_of(n: u32) -> f32 {
    n as f32
}

#[allow(
    clippy::cast_precision_loss,
    reason = "scores are only compared at f32 precision"
)]
pub(super) const fn score_to_f32(score: u64) -> f32 {
    score as f32
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "decay is in 0..=1, float to int `as` saturates"
)]
pub(super) fn decay_score(score: u64, decay: f32) -> u64 {
    ((score as f32) * decay) as u64
}

pub(super) fn search_hit_from_scored(p: &ScoredPosting) -> SearchHit {
    SearchHit {
        doc_id: p.doc_id,
        matched_terms: p.matched_terms,
        weight_sum: u32::try_from(p.score / 1000).unwrap_or(u32::MAX),
        distance_factor: p.density,
        score: (score_to_f32(p.score) / 1000.0) * p.density,
        tier: 0,
        ..SearchHit::default()
    }
}
