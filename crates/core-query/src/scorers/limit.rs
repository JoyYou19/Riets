//! One query word as a scorer: its share of the field limits, over every field it is in.

use core_index::{array_rows::RowMap, search::SearchStats, types::DocId};

use crate::{
    score_limits::{NAME_WORD_PART, ScoreBand, TEXT_WORD_PART},
    scorer::Scorer,
    scorers::TermScorer,
};
/// One form of the word, read by document. An array field's lists hold rows.
pub(crate) struct Form<'a> {
    term: TermScorer<'a>,
    array: Option<ArrayForm<'a>>,
}

struct ArrayForm<'a> {
    rows: &'a RowMap<'a>,
    deleted: &'a dyn Fn(DocId) -> bool,
    doc: Option<DocId>,
    /// The best row of `doc`. Working it out moves past the document's rows.
    best: Option<(f32, f32)>,
}

impl<'a> Form<'a> {
    pub(crate) const fn plain(term: TermScorer<'a>) -> Self {
        Self { term, array: None }
    }

    pub(crate) fn array(
        term: TermScorer<'a>,
        rows: &'a RowMap<'a>,
        deleted: &'a dyn Fn(DocId) -> bool,
    ) -> Self {
        let array = ArrayForm { rows, deleted, doc: None, best: None };
        let mut form = Self { term, array: Some(array) };
        form.settle();
        form
    }

    fn doc(&self) -> Option<DocId> {
        match &self.array {
            Some(array) => array.doc,
            None => self.term.doc(),
        }
    }

    /// Moves to the first row of `doc` or of a later document.
    fn move_rows_to(&mut self, doc: DocId) {
        if let Some(array) = &self.array {
            self.term
                .advance_to(array.rows.first_row_from(doc).unwrap_or(u64::MAX));
        }
    }

    /// Sets the document to the live one that owns the current row.
    fn settle(&mut self) {
        let Some(array) = &mut self.array else {
            return;
        };
        array.doc = None;
        array.best = None;
        while let Some(row) = self.term.doc() {
            match array.rows.doc_of(row) {
                // a delete records the document, not its rows
                Some(doc) if (array.deleted)(doc) => self.term.advance_to(
                    array.rows.first_row_from(doc.saturating_add(1)).unwrap_or(u64::MAX),
                ),
                Some(doc) => {
                    array.doc = Some(doc);
                    return;
                }
                None => self.term.next(),
            }
        }
    }

    fn next(&mut self) {
        match self.doc() {
            Some(doc) if self.array.is_some() => {
                self.move_rows_to(doc.saturating_add(1));
                self.settle();
            }
            _ => self.term.next(),
        }
    }

    fn advance_to(&mut self, target: DocId) {
        if self.array.is_none() {
            self.term.advance_to(target);
        } else if self.doc().is_some_and(|doc| doc < target) {
            self.move_rows_to(target);
            self.settle();
        }
    }

    /// `(found, quality)` of the current document: in an array, of its best row.
    fn evidence(&mut self, stats: &dyn SearchStats, name_field: bool) -> (f32, f32) {
        let Some(array) = &mut self.array else {
            return self.term.evidence(stats, name_field);
        };
        if let Some(best) = array.best {
            return best;
        }
        let Some(doc) = array.doc else {
            return (0.0, 0.0);
        };
        let end = array.rows.first_row_from(doc.saturating_add(1)).unwrap_or(u64::MAX);
        let mut best = (0.0f32, 0.0f32);
        while self.term.doc().is_some_and(|row| row < end) {
            let (found, quality) = self.term.evidence(stats, false);
            if (quality, found) > (best.1, best.0) {
                best = (found, quality);
            }
            self.term.next();
        }
        array.best = Some(best);
        best
    }
}
/// The forms of the word in one field: the typed word, synonyms, corrections.
pub(crate) struct WordField<'a> {
    pub forms: Vec<Form<'a>>,
    pub band: ScoreBand,
    pub name_field: bool,
}

impl WordField<'_> {
    /// What the field gives for a form that is `found` there with `quality`.
    fn points(&self, found: f32, quality: f32) -> f32 {
        let part = if self.name_field {
            NAME_WORD_PART
        } else {
            TEXT_WORD_PART
        };
        self.band
            .min
            .mul_add(found, (self.band.max - self.band.min) * part * quality)
    }
}

pub(crate) struct WordScorer<'a> {
    /// The word's idf / the query's idf.
    share: f32,
    fields: Vec<WordField<'a>>,
    doc: Option<DocId>,
    upper_bound: u64,
}

/// Scores are thousandths of a point. Rounded down.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "scores are small and not negative"
)]
fn units(points: f32) -> u64 {
    (points * 1000.0) as u64
}

impl<'a> WordScorer<'a> {
    pub(crate) fn new(share: f32, fields: Vec<WordField<'a>>) -> Self {
        // every field at its best form, each form at full quality; +1 covers rounding
        let best: f32 = fields
            .iter()
            .map(|field| {
                field
                    .forms
                    .iter()
                    .map(|form| field.points(form.term.worth(), form.term.worth()))
                    .fold(0.0, f32::max)
            })
            .sum();
        let mut scorer = Self {
            share,
            fields,
            doc: None,
            upper_bound: units(share * best) + 1,
        };
        scorer.align();
        scorer
    }

    fn forms(&self) -> impl Iterator<Item = &Form<'a>> {
        self.fields.iter().flat_map(|field| &field.forms)
    }

    fn forms_mut(&mut self) -> impl Iterator<Item = &mut Form<'a>> {
        self.fields.iter_mut().flat_map(|field| &mut field.forms)
    }

    /// The next document is the smallest one any form is on.
    fn align(&mut self) {
        self.doc = self.forms().filter_map(Form::doc).min();
    }
}

impl Scorer for WordScorer<'_> {
    fn doc(&self) -> Option<DocId> {
        self.doc
    }
      fn weight(&self) -> f32 {
        1.0
    }
    fn next(&mut self) {
        let Some(doc) = self.doc else {
            return;
        };
        for form in self.forms_mut() {
            if form.doc() == Some(doc) {
                form.next();
            }
        }
        self.align();
    }

    fn advance_to(&mut self, target: DocId) {
        if self.doc.is_some_and(|doc| doc < target) {
            for form in self.forms_mut() {
                form.advance_to(target);
            }
            self.align();
        }
    }

    fn score(&mut self, stats: &dyn SearchStats, doc: DocId) -> u64 {
        let mut total = 0.0f32;
        for field in &mut self.fields {
            let mut best = 0.0f32;
            for at in 0..field.forms.len() {
                let Some(form) = field.forms.get_mut(at) else {
                    continue;
                };
                if form.doc() != Some(doc) {
                    continue;
                }
                let (found, quality) = form.evidence(stats, field.name_field);
                best = best.max(field.points(found, quality));
            }
            total += best;
        }
        units(self.share * total)
    }

    fn upper_bound(&self) -> u64 {
        self.upper_bound
    }

    fn block_bound(&self) -> Option<(u64, DocId)> {
        let mut total = 0.0f32;
        let mut last: Option<DocId> = None;
        for field in &self.fields {
            let mut best = 0.0f32;
            for form in field.forms.iter().filter(|form| form.doc().is_some()) {
                let quality = if form.array.is_some() {
                    form.term.worth()
                } else {
                    let (quality, until) = form.term.block_quality(field.name_field)?;
                    last = Some(last.map_or(until, |known| known.min(until)));
                    quality
                };
                best = best.max(field.points(form.term.worth(), quality));
    
            }
            total += best;
        }
        Some((units(self.share * total) + 1, last?))
    }
}