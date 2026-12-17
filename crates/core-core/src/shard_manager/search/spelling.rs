//! Spelling: `did_you_mean`, and the typo checks the search pipeline uses.

use std::collections::BTreeMap;
use std::sync::Arc;

use ahash::{HashMap, HashMapExt};
use core_index::fuzzy::{
    FuzzyExpansion, FuzzySpec, TYPO_MAX_DOC_FREQ, TYPO_RATIO, select_expansions,
};
use core_index::types::XPathId;
use core_protocol::command_response_definitions::{DidYouMeanRequest, Fuzziness};
use core_protocol::errors::CorelamoError;
use core_query::CorpusStats;
use core_query::executor::{DidYouMeanReport, WordSuggestions};
use core_query::resolver::{QueryGroup, parse_fuzziness, resolve_suggest_xpaths};
use core_timing::timed;
use simd_json::OwnedValue;
use tokio::task::JoinSet;

use crate::shard_manager::ShardManager;

/// Spelling correction ("holand" -> "holland"). Off for now: it cost ~22 ms per query on FEVER
/// (CHA-468 follow-up). Unknown words still get the Fuzzy tier.
/// NEEDS TO BE FIXED
pub(super) const SPELLING_CORRECTION: bool = false;

/// How many times as common a correction must be than every equally close or closer word to
/// replace the query on its own ("batmna" -> "batman"); below that it is only suggested.
const CORRECTION_DOMINANCE: u32 = 20;

/// Candidates of a misspelled word that are checked against the rest of the query.
const CONTEXT_CANDIDATES: usize = 8;

/// A correction chosen by context is trusted when its documents with the other words
/// outnumber the next candidate's this many times.
const CONTEXT_DOMINANCE: u64 = 3;

struct WordCorrection {
    suggestions: Vec<String>,
    confident: bool,
}

/// What the merged counts say about the typed words: `unknown` when one is in no document of
/// its group's fields, `rare` when one is in at most `TYPO_MAX_DOC_FREQ` and so may be a typo.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct TypedWords {
    pub(super) unknown: bool,
    pub(super) rare: bool,
}

impl ShardManager {
    pub async fn did_you_mean(
        &self,
        command: &DidYouMeanRequest,
    ) -> Result<DidYouMeanReport, CorelamoError> {
        let fuzziness = parse_fuzziness(command.fuzziness.as_deref())?;
        let size = command.did_you_mean_count.unwrap_or(3);
        self.suggest_corrections(
            &command.value,
            command.search_fields.as_deref(),
            fuzziness,
            size,
        )
        .await
    }

    #[timed(search)]
    async fn suggest_corrections(
        &self,
        value: &str,
        search_fields: Option<&[String]>,
        fuzziness: Fuzziness,
        size: usize,
    ) -> Result<DidYouMeanReport, CorelamoError> {
        if value.trim().is_empty() || size == 0 {
            return Ok(DidYouMeanReport::empty(value));
        }

        let policy = self.policy.read().clone();

        let xpaths: Arc<Vec<XPathId>> = match search_fields {
            Some(names) => Arc::new(resolve_suggest_xpaths(names, &policy)?),
            None => Arc::new(policy.searchable_xpaths()),
        };

        let spec = FuzzySpec {
            prefix_length: 0,
            max_expansions: 0,
        };

        // one entry per typed piece, as `suggest_direct` returns them; a piece the analyzer
        // drops (a stopword) keeps its slot with no word, so the lists stay aligned
        let analyzer = self.analyzer_set.read().default_analyzer().clone();
        let words: Vec<Option<String>> = value
            .split_whitespace()
            .map(|piece| {
                analyzer
                    .analyze_query(piece)
                    .into_iter()
                    .next()
                    .map(|t| t.text)
            })
            .collect();

        let analyzers_map = self
            .policy
            .read()
            .field_analyzers(&self.analyzer_set.read());

        let mut set = JoinSet::new();
        for handle in &self.shards {
            let handle = handle.clone();
            let value = value.to_owned();
            let xpaths = Arc::clone(&xpaths);
            let analyzers_map = analyzers_map.clone();

            set.spawn_blocking(move || {
                handle.suggest_direct(&value, &xpaths, fuzziness, spec, &analyzers_map)
            });
        }

        // One merged map per typed piece, so a term's document frequency is the sum
        // over shards before anything gets ranked.
        let mut merged: Vec<BTreeMap<String, FuzzyExpansion>> =
            (0..words.len()).map(|_| BTreeMap::new()).collect();

        let mut first_err = None;

        while let Some(res) = set.join_next().await {
            match res {
                Ok(Ok(per_word)) => {
                    for (i, expansions) in per_word.into_iter().enumerate() {
                        let Some(acc) = merged.get_mut(i) else {
                            continue;
                        };

                        for expansion in expansions {
                            match acc.get_mut(&expansion.term) {
                                Some(existing) => {
                                    existing.edits = existing.edits.min(expansion.edits);
                                    existing.doc_freq =
                                        existing.doc_freq.saturating_add(expansion.doc_freq);
                                }
                                None => {
                                    acc.insert(expansion.term.clone(), expansion);
                                }
                            }
                        }
                    }
                }
                Ok(Err(e)) if first_err.is_none() => {
                    first_err = Some(e);
                }
                Err(je) if first_err.is_none() => {
                    first_err = Some(CorelamoError::Internal(format!(
                        "did-you-mean shard task panicked: {je}"
                    )));
                }
                _ => {}
            }
        }

        if let Some(e) = first_err {
            return Err(e);
        }

        // the words some document has as typed: the context a misspelled word is checked against
        let known: Vec<String> = words
            .iter()
            .zip(&merged)
            .filter_map(|(word, by_term)| {
                let word = word.as_ref()?;
                by_term
                    .get(word)
                    .is_some_and(|e| e.doc_freq > 0)
                    .then(|| word.clone())
            })
            .collect();
        let context = Arc::new(known);

        //suggestions per analysed word, before we decide which ones to trust.
        let mut by_word: HashMap<String, WordCorrection> = HashMap::new();
        for (word, by_term) in words.into_iter().zip(merged) {
            let Some(word) = word else {
                continue;
            };
            let candidates: Vec<FuzzyExpansion> = by_term.into_values().collect();

            let typed_freq = candidates
                .iter()
                .find(|e| e.term == word)
                .map_or(0, |e| e.doc_freq);
            // a word is spelled right unless it is rare and a close word is far more common
            // ("holand" 33 next to "holland" 7,922); the same rule as the executor's `likely_typo`
            let common_neighbour = candidates
                .iter()
                .filter(|e| e.term != word && e.edits > 0)
                .map(|e| e.doc_freq)
                .max()
                .unwrap_or(0);
            let suspect = typed_freq > 0
                && typed_freq <= TYPO_MAX_DOC_FREQ
                && common_neighbour >= typed_freq.saturating_mul(TYPO_RATIO);
            if typed_freq > 0 && !suspect {
                by_word.insert(
                    word.clone(),
                    WordCorrection {
                        suggestions: vec![word],
                        confident: true,
                    },
                );
                continue;
            }

            let unknown = typed_freq == 0;
            let mut expansions = select_expansions(
                &word,
                candidates
                    .iter()
                    .map(|e| (e.term.clone(), e.edits, e.doc_freq)),
                size.max(CONTEXT_CANDIDATES),
            );
            let mut confident = unknown
                && expansions.first().is_some_and(|best| {
                    best.term != word && is_confident_correction(best, &candidates)
                });

            let own_context: Vec<String> = context
                .iter()
                .filter(|known| **known != word)
                .cloned()
                .collect();
            if (unknown || suspect) && !own_context.is_empty() && !expansions.is_empty() {
                let _own_context = Arc::new(own_context);
                let terms = Arc::new(
                    expansions
                        .iter()
                        .map(|e| e.term.clone())
                        .collect::<Vec<_>>(),
                );
                let together = self
                    .co_occurrence_fuzzy(
                        Arc::clone(&terms),
                        Arc::clone(&context),
                        Arc::clone(&xpaths),
                    )
                    .await?;
                let mut ranked: Vec<(u64, FuzzyExpansion)> =
                    together.into_iter().zip(expansions).collect();
                ranked.sort_by(|(a_count, a), (b_count, b)| {
                    b_count
                        .cmp(a_count)
                        .then(a.edits.cmp(&b.edits))
                        .then(b.doc_freq.cmp(&a.doc_freq))
                });
                let best = ranked.first().map_or(0, |(count, _)| *count);
                let second = ranked.get(1).map_or(0, |(count, _)| *count);
                if best > 0 {
                    confident = best >= second.saturating_mul(CONTEXT_DOMINANCE);
                }
                expansions = ranked.into_iter().map(|(_, e)| e).collect();
            }
            expansions.truncate(size);
            let suggestions = expansions.into_iter().map(|e| e.term).collect();
            by_word.insert(
                word,
                WordCorrection {
                    suggestions,
                    confident,
                },
            );
        }

        //we need to construct the original sentence (keeping stopwords/no running -> run)
        let mut pieces: Vec<String> = Vec::new();
        let mut reported: Vec<WordSuggestions> = Vec::new();
        let mut changed = false;
        let mut all_confident = true;

        for piece in value.split_whitespace() {
            let Some(token) = analyzer.analyze_query(piece).into_iter().next() else {
                //stopword: not searchable, keep it as typed.
                pieces.push(piece.to_owned());
                continue;
            };

            // `get`, not `remove`: a typo typed twice is corrected both times
            let Some(found) = by_word.get(&token.text) else {
                pieces.push(piece.to_owned());
                continue;
            };

            match found.suggestions.first() {
                Some(top) if *top != token.text => {
                    changed = true;
                    all_confident &= found.confident;
                    pieces.push(top.clone());
                }
                _ => {
                    pieces.push(piece.to_owned());
                    continue;
                }
            }

            reported.push(WordSuggestions {
                word: token.text,
                suggestions: found.suggestions.clone(),
            });
        }

        let corrected = if changed {
            pieces.join(" ")
        } else {
            value.to_owned()
        };

        Ok(DidYouMeanReport {
            original: value.to_owned(),
            corrected,
            words: reported,
            confident: changed && all_confident,
        })
    }

    /// For each candidate, the documents holding it together with every context word, over
    /// all shards.
    async fn co_occurrence_fuzzy(
        &self,
        candidates: Arc<Vec<String>>,
        context: Arc<Vec<String>>,
        xpaths: Arc<Vec<XPathId>>,
    ) -> Result<Vec<u64>, CorelamoError> {
        let mut set = JoinSet::new();
        for handle in &self.shards {
            let handle = handle.clone();
            let (candidates, context, xpaths) = (
                Arc::clone(&candidates),
                Arc::clone(&context),
                Arc::clone(&xpaths),
            );
            set.spawn_blocking(move || handle.co_occurrence_fuzzy(&candidates, &context, &xpaths));
        }
        let mut totals = vec![0u64; candidates.len()];
        while let Some(res) = set.join_next().await {
            let counts = res.map_err(|je| {
                CorelamoError::Internal(format!("co-occurrence shard task panicked: {je}"))
            })?;
            for (total, count) in totals.iter_mut().zip(counts) {
                *total = total.saturating_add(count);
            }
        }
        Ok(totals)
    }
}

/// True when `best` is clearly what was meant: every other candidate at the same or a smaller
/// edit distance is in at most `1/CORRECTION_DOMINANCE` as many documents.
fn is_confident_correction(best: &FuzzyExpansion, candidates: &[FuzzyExpansion]) -> bool {
    candidates
        .iter()
        .filter(|other| other.term != best.term && other.edits <= best.edits)
        .all(|other| best.doc_freq >= other.doc_freq.saturating_mul(CORRECTION_DOMINANCE))
}

pub(super) fn typed_words(
    typed: &OwnedValue,
    groups: &[QueryGroup],
    corpus: &CorpusStats,
) -> TypedWords {
    let OwnedValue::String(text) = typed else {
        return TypedWords::default();
    };
    let fields: Vec<(&QueryGroup, Vec<XPathId>)> = groups
        .iter()
        .map(|group| {
            let xpaths = group
                .ctxs
                .iter()
                .filter(|ctx| !ctx.row_keyed)
                .map(|ctx| ctx.xpath)
                .collect();
            (group, xpaths)
        })
        .collect();
    let mut out = TypedWords::default();
    for word in text.split_whitespace() {
        let mut analyzed_somewhere = false;
        let mut doc_freq = 0u32;
        for (group, xpaths) in &fields {
            // a stopword or too short for this analyzer: says nothing about the word
            let Some(token) = group.analyzer.analyze_query(word).into_iter().next() else {
                continue;
            };
            analyzed_somewhere = true;
            for &xpath in xpaths {
                doc_freq = doc_freq.max(corpus.term_doc_freq(xpath, &token.text));
            }
        }
        if !analyzed_somewhere {
            continue;
        }
        out.unknown |= doc_freq == 0;
        out.rare |= doc_freq > 0 && doc_freq <= TYPO_MAX_DOC_FREQ;
    }
    out
}
