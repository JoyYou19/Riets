//! Runs queries on one index: turns the AST into posting lists and ranked hits. One file
//! per part of the work; `QueryExecutor` and its public types live here.

mod evaluate;
mod exact;
mod fuzzy;
mod matched;
mod phrase;
mod prepare;
mod rank;
mod retrieval;
mod term_lists;
mod limits;
use core_index::analyzer::text_analyzer::Analyzer;
use core_index::search::{SearchIndex, SearchNumeric, SearchStats};
use roaring::RoaringTreemap;

use crate::ScoredPosting;
use crate::corpus_stats::{CorpusStats, ScoringStats};
use crate::prepared::PreparedQuery;

pub use fuzzy::{fuzzable_words, fuzzy_options};
pub(crate) use phrase::phrase_matches;

#[derive(Debug, Clone)]
pub struct WordSuggestions {
    pub word: String,
    pub suggestions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DidYouMeanReport {
    pub original: String,
    //best possible correction
    pub corrected: String,
    pub words: Vec<WordSuggestions>,
    /// True when every corrected word is clearly the best spelling: no closer or equally close
    /// word is anywhere near as common. Search replaces the query only then; otherwise the
    /// correction is offered as a suggestion.
    pub confident: bool,
}

impl DidYouMeanReport {
    #[must_use]
    pub fn empty(original: &str) -> Self {
        Self {
            original: original.to_owned(),
            corrected: String::new(),
            words: Vec::new(),
            confident: false,
        }
    }
}

//determining whether to filter or rank
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvalMode {
    //for pure filtering — return doc ids
    Filter,
    //for filtering+ranking — return scored postings
    Rank,
}

#[derive(Debug, Clone)]
pub enum EvalOutcome {
    Docs(RoaringTreemap),
    Scored(Vec<ScoredPosting>),
}

// Turns the AST into a PostingList or SearchHit
pub struct QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats,
{
    // Which index are we searching?
    index: &'a I,

    // A query is analyzed also the same way as the index, so we could filter out words, stemming,
    // whaatever
    analyzer: &'a Analyzer,

    // Statistics of the whole search. Without them every score uses this index's own, which is
    // right when it holds all the documents.
    corpus: Option<&'a CorpusStats>,

    // Posting lists this search has already read, so they are not read again.
    prepared: Option<&'a PreparedQuery>,
}

impl<'a, I> QueryExecutor<'a, I>
where
    I: SearchIndex + SearchStats + SearchNumeric,
{
    pub const fn new(index: &'a I, analyzer: &'a Analyzer) -> Self {
        Self {
            index,
            analyzer,
            corpus: None,
            prepared: None,
        }
    }

    /// Scores with the statistics of the whole search instead of this index's own.
    #[must_use]
    pub const fn with_corpus(mut self, corpus: &'a CorpusStats) -> Self {
        self.corpus = Some(corpus);
        self
    }

    /// Reads the posting lists `prepared` already holds from it instead of from the index.
    #[must_use]
    pub const fn with_prepared(mut self, prepared: &'a PreparedQuery) -> Self {
        self.prepared = Some(prepared);
        self
    }

    const fn stats(&self) -> ScoringStats<'_, I> {
        ScoringStats {
            index: self.index,
            corpus: self.corpus,
        }
    }
}
