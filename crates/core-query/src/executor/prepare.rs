//! Preparing a query's posting lists once, and the document filters.

use std::collections::HashMap;

use core_index::document::policy::ExactMode;
use core_index::fuzzy::TYPO_MAX_DOC_FREQ;
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use core_timing::timed;
use roaring::RoaringTreemap;

use crate::ast::Query;
use crate::corpus_stats::{FuzzyKey, LeafKey};
use crate::prepared::PreparedQuery;
use crate::resolver::{FieldCtx, FieldQuery};

use super::fuzzy::fuzzy_options;
use super::retrieval::grouped_parts;
use super::{EvalMode, EvalOutcome, QueryExecutor};

impl<I> QueryExecutor<'_, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    /// Reads what every given query needs from this index, once per field, into one
    /// `PreparedQuery`: posting lists, field totals and this index's share of the statistics.
    pub fn prepare<'q>(
        &self,
        queries: impl IntoIterator<Item = &'q Query>,
        ctxs: &[FieldCtx],
        mut prepared: PreparedQuery,
    ) -> PreparedQuery {
        for query in queries {
            // the grouped (WAND) path reads synonym phrase forms through cursors itself
            let lazy_phrases =
                ctxs.iter().all(|ctx| !ctx.row_keyed) && grouped_parts(query, false).is_some();
            for &ctx in ctxs {
                self.prepare_leaves(query, ctx, &mut prepared, lazy_phrases);
            }
        }
        prepared
    }

    fn prepare_leaves(
        &self,
        query: &Query,
        ctx: FieldCtx,
        out: &mut PreparedQuery,
        lazy_phrases: bool,
    ) {
        match query {
            Query::Wand(parts) | Query::Or(parts) | Query::And(parts) => {
                for part in parts {
                    self.prepare_leaves(part, ctx, out, lazy_phrases);
                }
            }
            Query::Synonym(forms) => {
                for form in forms {
                    match &form.query {
                        // WAND reads exact forms through cursors itself: nothing to prepare
                        Query::Exact(_) if lazy_phrases => {}
                        // WAND checks this phrase on positions itself: only its words' statistics
                        Query::Phrase(terms) if lazy_phrases => {
                            for term in terms {
                                self.prepare_leaves(
                                    &Query::Term(term.text.clone()),
                                    ctx,
                                    out,
                                    lazy_phrases,
                                );
                            }
                        }
                        other => self.prepare_leaves(other, ctx, out, lazy_phrases),
                    }
                }
            }

            Query::Phrase(terms) => {
                // phrase forms are also scored by their words (score_phrase_as_words)
                for term in terms {
                    self.prepare_leaves(&Query::Term(term.text.clone()), ctx, out, lazy_phrases);
                }
                let Some((key, xpath)) = Self::leaf_key(query, ctx) else {
                    return;
                };
                if out.has_leaf(xpath, &key) {
                    return;
                }
                out.insert_field(xpath, || self.field_totals(xpath));
                let postings = self.fetch_leaf(query, xpath);
                out.insert_leaf(xpath, key, postings);
            }
            Query::Fuzzy(raw, fuzziness, spec) => {
                let xpath = ctx.xpath;
                out.insert_field(xpath, || self.field_totals(xpath));
                for word in self.fuzzy_words(raw) {
                    if self.index.doc_freq(&word, xpath) > TYPO_MAX_DOC_FREQ {
                        continue;
                    }
                    let opts = fuzzy_options(&word, *fuzziness, *spec);
                    let key = FuzzyKey::new(&word, opts);
                    // the tiers of a plan share their words: collect each word's candidates once
                    if out.has_fuzzy(xpath, &key) {
                        continue;
                    }
                    // every candidate with this shard's document count; selection happens after the
                    // manager has summed the counts of all shards
                    let candidates = self.index.fuzzy_expansions(&word, xpath, opts);
                    out.insert_fuzzy(xpath, key, candidates);
                }
            }
            Query::Term(term) => {
                let xpath = ctx.xpath;
                let key = LeafKey::Term(term.clone());
                if out.has_leaf(xpath, &key) {
                    return;
                }
                out.insert_field(xpath, || self.field_totals(xpath));
                // metadata only: WAND opens its own cursor, so the list is not decoded here
                let doc_freq: u32 = if term.is_empty() {
                    0
                } else {
                    self.index.doc_freq(term, xpath)
                };
                out.insert_doc_freq(xpath, key, u64::from(doc_freq));
            }
            Query::Exact(raw) => {
                let Some(xpath) = ctx.exact_xpath else {
                    return;
                };
                let mode = ctx.exact.unwrap_or(ExactMode::CaseInsensitive);
                let raw = Self::exact_text(raw);
                for token in raw.split_whitespace() {
                    let term = Self::exact_token(token, mode);
                    let key = LeafKey::Term(term.clone());
                    if out.has_leaf(xpath, &key) {
                        continue;
                    }
                    out.insert_field(xpath, || self.field_totals(xpath));
                    out.insert_doc_freq(xpath, key, u64::from(self.local_doc_freq(&term, xpath)));
                }
            }
            _ => {
                let Some((key, xpath)) = Self::leaf_key(query, ctx) else {
                    return;
                };
                // the tiers of a plan share their words: read each list once
                if out.has_leaf(xpath, &key) {
                    return;
                }
                out.insert_field(xpath, || self.field_totals(xpath));
                let postings = self.fetch_leaf(query, xpath);
                out.insert_leaf(xpath, key, postings);
            }
        }
    }

    pub(super) fn live_docs(&self) -> RoaringTreemap {
        self.index.live_doc_ids().unwrap_or_else(|| {
            self.index
                .doc_range()
                .map_or_else(RoaringTreemap::new, |(min, max)| {
                    (min..=max)
                        .filter(|id| !self.index.is_deleted(*id))
                        .collect()
                })
        })
    }

    #[timed(search)]
    #[allow(
        clippy::expect_used,
        reason = "the resolver always binds a SameElement filter; a missing binding is a bug"
    )]
    pub fn filter_doc_ids(&self, filters: &HashMap<String, FieldQuery>) -> Option<RoaringTreemap> {
        if filters.is_empty() {
            return None;
        }

        let mut restrict: Option<RoaringTreemap> = None;
        for fq in filters.values() {
            // a SameElement, or a NOT around one (live documents minus the matches)
            let same_element = match &fq.query {
                Query::SameElement(children) => Some((children, false)),
                Query::Not(inner) => match inner.as_ref() {
                    Query::SameElement(children) => Some((children, true)),
                    _ => None,
                },
                _ => None,
            };
            let matched: RoaringTreemap = if let Some((children, negated)) = same_element {
                let binding = fq
                    .same_element
                    .as_ref()
                    .expect("same_element binding missing");
                let rows = self.same_element_rows(children, binding);
                let found = self.index.resolve_array_rows(&rows);
                if negated {
                    self.live_docs() - found
                } else {
                    found
                }
            } else {
                let EvalOutcome::Docs(raw) = self.evaluate(&fq.query, &[fq.ctx], EvalMode::Filter)
                else {
                    continue;
                };
                if fq.row_keyed {
                    self.index.resolve_array_rows(&raw)
                } else {
                    raw
                }
            };

            restrict = Some(match restrict {
                Some(cur) => cur & matched,
                None => matched,
            });
            if restrict.as_ref().is_some_and(RoaringTreemap::is_empty) {
                return restrict;
            }
        }
        restrict
    }
}
