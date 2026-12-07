//! Typos: fuzzy expansions, scored fuzzy search and the typo checks.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use core_index::analyzer::text_analyzer::Analyzer;
use core_index::fuzzy::{
    DEFAULT_MAX_EXPANSIONS, DEFAULT_PREFIX_LENGTH, FuzzyExpansion, FuzzyOptions, FuzzySpec,
    TYPO_MAX_DOC_FREQ, TYPO_RATIO, select_expansions,
};
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_index::types::{DocId, XPathId};
use core_protocol::command_response_definitions::Fuzziness;
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::ScoredPosting;
use crate::ast::Query;
use crate::corpus_stats::FuzzyKey;
use crate::planner::{RankPlan, Tier};
use crate::resolver::FieldCtx;

use super::QueryExecutor;
use super::rank::decay_score;

//fuzzy const
// A fuzzy query with more words than this matches nothing (one bit per word is tracked).
pub(super) const MAX_FUZZY_WORDS: usize = 64;

impl<I> QueryExecutor<'_, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    /// The words `word` can be changed into, with the number of documents each is in: from every
    /// shard when the search has statistics, from this index otherwise.
    pub(super) fn fuzzy_candidates(
        &self,
        word: &str,
        xpath: XPathId,
        opts: FuzzyOptions,
    ) -> Vec<FuzzyExpansion> {
        self.corpus
            .and_then(|corpus| corpus.fuzzy(xpath, &FuzzyKey::new(word, opts)))
            .unwrap_or_else(|| self.index.fuzzy_expansions(word, xpath, opts))
    }

    //Kindof the fuzzy entry point the whole porno logic starts here
    #[timed(search)]

    /// Documents holding every word of `raw` (through any chosen expansion), as ids only.
    pub(super) fn execute_fuzzy(
        &self,
        raw: &str,
        xpath: XPathId,
        fuzziness: Fuzziness,
        spec: FuzzySpec,
    ) -> RoaringTreemap {
        let mut result: Option<RoaringTreemap> = None;
        for word in self.fuzzy_words(raw) {
            let opts = fuzzy_options(&word, fuzziness, spec);
            let candidates = self
                .fuzzy_candidates(&word, xpath, opts)
                .into_iter()
                .map(|e| (e.term, e.edits, e.doc_freq));
            let mut docs = RoaringTreemap::new();
            for pick in select_expansions(&word, candidates, spec.max_expansions) {
                self.index.doc_ids_into(&pick.term, xpath, &mut docs);
            }
            result = Some(match result {
                Some(current) => current & docs,
                None => docs,
            });
            if result.as_ref().is_some_and(RoaringTreemap::is_empty) {
                break;
            }
        }
        result.unwrap_or_default()
    }

    //Splits the string into fuzzable words split by white space and lowercased
    #[timed(search)]
    pub(super) fn fuzzy_words(&self, raw: &str) -> Vec<String> {
        fuzzable_words(self.analyzer, raw)
    }

    #[timed(search)]
    pub(super) fn execute_scored_fuzzy(
        &self,
        raw: &str,
        ctxs: &[FieldCtx],
        fuzziness: Fuzziness,
        spec: FuzzySpec,
    ) -> Vec<ScoredPosting> {
        //"butman and robin" -> "butman" "robin"
        let words = self.fuzzy_words(raw);

        if words.is_empty() {
            return Vec::new();
        }

        //blad ja kaads iedeva 64 vardu queriju mums overflow notiks fuck that shit fuzzy taapat
        //buutu par leenu
        if words.len() >= MAX_FUZZY_WORDS {
            return Vec::new();
        }

        // doc_id -> (scored_hit + a 0000000011 number that represents how many words matched in the
        // query with X changes)
        let mut acc: HashMap<DocId, (ScoredPosting, u64)> = HashMap::new();

        //caching look-up-ed values since its the slow part cause some fuzzed expansions could lead
        //to a different document
        let mut scored_buf: Vec<ScoredPosting> = Vec::new();
        let mut doc_len: HashMap<DocId, Option<u32>> = HashMap::new();

        for (word_index, word) in words.iter().enumerate() {
            //how many edits for this word
            let opts = fuzzy_options(word, fuzziness, spec);
            let bit = 1u64 << word_index;

            //word can land in ANY field, a doc passes when every word hit somewhere
            for &ctx in ctxs {
                // lengths are per field (see score_leaf)
                doc_len.clear();
                //guess words based on max edit count, from the words of every shard
                let candidates = self
                    .fuzzy_candidates(word, ctx.xpath, opts)
                    .into_iter()
                    .map(|e| (e.term, e.edits, e.doc_freq));
                let expansions = select_expansions(word, candidates, spec.max_expansions);
                let blended = blended_doc_freq(&expansions);
                //one word counts onces per firled so "Spiderman" and "Spidermen" count as one match not two
                let mut best_in_field: HashMap<DocId, ScoredPosting> = HashMap::new();
                //iterate all possible hits
                for expansion in expansions {
                    //                      the long function needs wand kip
                    let postings = self.index.lookup(&expansion.term, ctx.xpath);

                    scored_buf.clear();
                    let true_df = blended;
                    //BM25 scoring
                    crate::bm25::score_term_into(
                        &self.stats(),
                        &postings,
                        ctx.xpath,
                        true_df,
                        &mut doc_len,
                        &mut scored_buf,
                    );

                    let decay = crate::bm25::fuzzy_decay(expansion.edits);

                    for mut scored in scored_buf.clone() {
                        //apply the edit decay to the score
                        scored.score = decay_score(scored.score, decay);

                        //row-keyed postings are per element: fold onto the document
                        let Some(doc) = self.fold_to_doc(ctx, scored.doc_id) else {
                            continue;
                        };
                        scored.doc_id = doc;

                        match best_in_field.entry(doc) {
                            Entry::Occupied(mut slot) => {
                                if scored.score > slot.get().score {
                                    slot.insert(scored);
                                }
                            }
                            Entry::Vacant(slot) => {
                                slot.insert(scored);
                            }
                        }
                    }
                }

                // add this word's best match in this field to each document's total
                for (doc, scored) in best_in_field {
                    match acc.entry(doc) {
                        Entry::Occupied(mut slot) => {
                            let (hit, mask) = slot.get_mut();
                            if scored.score > hit.score {
                                hit.density = hit.density.max(scored.density);
                            }
                            hit.score = hit.score.saturating_add(scored.score);
                            // a word found in a second field is still one matched word
                            if (*mask & bit) == 0 {
                                hit.matched_terms = hit.matched_terms.saturating_add(1);
                            }
                            *mask |= bit;
                        }
                        Entry::Vacant(slot) => {
                            slot.insert((scored, bit));
                        }
                    }
                }
            }
        }
        let all_words = (1u64 << words.len()) - 1;

        acc.into_values()
            .filter(|(_, mask)| *mask == all_words)
            .map(|(hit, _)| hit)
            .collect()
    }

    pub(super) fn all_words_known(&self, raw: &str, xpaths: &[XPathId], spec: FuzzySpec) -> bool {
        self.fuzzy_words(raw).iter().all(|word| {
            xpaths
                .iter()
                .any(|&xpath| self.term_doc_freq(word, xpath) > 0)
                && self.likely_typo(word, xpaths, spec).is_none()
        })
    }

    /// The document count of the likely correction when `word` looks like a typo: the word is
    /// rare, and a candidate within the fuzzy edits is far more common ("holand", a few villages,
    /// next to "holland"). `None` for an unknown word (fuzzy's case already) and a common one.
    pub(super) fn likely_typo(
        &self,
        word: &str,
        xpaths: &[XPathId],
        spec: FuzzySpec,
    ) -> Option<u32> {
        let own = xpaths
            .iter()
            .map(|&xpath| self.term_doc_freq(word, xpath))
            .max()
            .unwrap_or(0);
        if own == 0 || own > TYPO_MAX_DOC_FREQ {
            return None;
        }
        let opts = fuzzy_options(word, Fuzziness::Auto, spec);
        if opts.max_edits == 0 {
            return None;
        }
        // only candidates the statistics round already merged: scanning this shard's whole
        // dictionary for every rare name costs more than the check is worth
        let corpus = self.corpus?;
        let correction = xpaths
            .iter()
            .filter_map(|&xpath| corpus.fuzzy(xpath, &FuzzyKey::new(word, opts)))
            .flatten()
            .filter(|candidate| candidate.edits > 0 && candidate.term != word)
            .map(|candidate| candidate.doc_freq)
            .max()?;
        (correction >= own.saturating_mul(TYPO_RATIO)).then_some(correction)
    }
}

pub(super) fn plan_fuzzy_spec(plan: &RankPlan) -> FuzzySpec {
    plan.tiers
        .iter()
        .find_map(|tier| match tier {
            Tier::Fuzzy(Query::Fuzzy(_, _, spec)) => Some(*spec),
            _ => None,
        })
        .unwrap_or(FuzzySpec {
            prefix_length: DEFAULT_PREFIX_LENGTH,
            max_expansions: DEFAULT_MAX_EXPANSIONS,
        })
}

//derives how much a word can be fuzzed basically
#[must_use]
pub fn fuzzy_options(word: &str, fuzziness: Fuzziness, spec: FuzzySpec) -> FuzzyOptions {
    // a number is never a typo: 2021 must not also match 2020 or 2022
    let max_edits = if !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
        0
    } else {
        fuzziness.resolve(word)
    };
    FuzzyOptions {
        max_edits,
        prefix_length: spec.prefix_length,
        max_expansions: spec.max_expansions,
    }
}

/// The document count every expansion of one typed word is scored with: the highest among
/// them (blended frequencies, as Lucene's fuzzy query does). Scored by its own count, a rare
/// far expansion ("eng" for "englis") outweighs the common close one ("english"); with one
/// shared count, only the match in the document and the edit decay decide.
pub(super) fn blended_doc_freq(expansions: &[FuzzyExpansion]) -> u32 {
    expansions
        .iter()
        .map(|expansion| expansion.doc_freq)
        .max()
        .unwrap_or(0)
}

//fuzzable words for did_you_mean
#[must_use]
pub fn fuzzable_words(analyzer: &Analyzer, raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .filter_map(|w| analyzer.analyze_query(w).into_iter().next().map(|t| t.text))
        .collect()
}
