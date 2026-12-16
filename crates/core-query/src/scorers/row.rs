//! A form read in an array field: its rows, folded onto the documents that own them.

use core_index::{
    array_rows::RowMap,
    search::{SearchIndex, SearchStats},
    types::DocId,
};

use super::TermScorer;
use crate::scorer::Scorer;

/// A document can match in any number of rows, so its score has no real bound yet. Large
/// enough that nothing is skipped, small enough that adding many of these cannot overflow.
const NO_BOUND: u64 = 1 << 48;

/// Turns a scorer over rows into one over documents: a document scores the sum of its rows.
pub(crate) struct RowScorer<'a, I> {
    inner: TermScorer<'a>,
    index: &'a I,
    rows: &'a RowMap<'a>,
    current: Option<DocId>,
    /// The score of `current`. Working it out moves `inner` past the document's rows.
    score: Option<u64>,
}

impl<'a, I: SearchIndex> RowScorer<'a, I> {
    pub(crate) fn new(inner: TermScorer<'a>, index: &'a I, rows: &'a RowMap<'a>) -> Self {
        let mut scorer = Self {
            inner,
            index,
            rows,
            current: None,
            score: None,
        };
        scorer.settle();
        scorer
    }

    /// Moves `inner` to the first matching row of `doc` or of a later document.
    fn move_rows_to(&mut self, doc: DocId) {
        let row = self.rows.first_row_from(doc).unwrap_or(u64::MAX);
        self.inner.advance_to(row);
    }

    /// Sets `current` to the live document that owns the row `inner` is on.
    fn settle(&mut self) {
        self.score = None;
        self.current = None;
        while let Some(row) = self.inner.doc() {
            match self.rows.doc_of(row) {
                // a delete records the document, not its rows
                Some(doc) if self.index.is_deleted(doc) => {
                    self.move_rows_to(doc.saturating_add(1));
                }
                Some(doc) => {
                    self.current = Some(doc);
                    return;
                }
                None => self.inner.next(),
            }
        }
    }
}

impl<I: SearchIndex> Scorer for RowScorer<'_, I> {
    fn doc(&self) -> Option<DocId> {
        self.current
    }

    fn next(&mut self) {
        if let Some(doc) = self.current {
            self.move_rows_to(doc.saturating_add(1));
            self.settle();
        }
    }

    fn advance_to(&mut self, target: DocId) {
        if self.current.is_some_and(|doc| doc < target) {
            self.move_rows_to(target);
            self.settle();
        }
    }

    fn score(&mut self, stats: &dyn SearchStats, doc: DocId) -> u64 {
        if let Some(score) = self.score {
            return score;
        }
        let end = self
            .rows
            .first_row_from(doc.saturating_add(1))
            .unwrap_or(u64::MAX);
        let mut total = 0u64;
        while let Some(row) = self.inner.doc().filter(|&row| row < end) {
            total = total.saturating_add(self.inner.score(stats, row));
            self.inner.next();
        }
        self.score = Some(total);
        total
    }

    fn upper_bound(&self) -> u64 {
        NO_BOUND
    }

    fn weight(&self) -> f32 {
        self.inner.weight()
    }

    fn doc_count(&self) -> u64 {
        self.inner.doc_count()
    }
}
