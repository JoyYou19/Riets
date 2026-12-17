//! A synonym group: the union of its forms, scored by the best form per field.
use core_index::{search::SearchStats, types::DocId};

use crate::{
    bm25::best_per_field,
    scorer::{BoxScorer, Scorer},
};

/// A clause: one or more forms; the best form in each field wins.
pub(crate) struct SynonymScorer<'a> {
    forms: Vec<(usize, BoxScorer<'a>)>,
    /// The first document any form is on. Every move of the forms has to update it.
    current: Option<DocId>,
    upper_bound: u64,
    weight: f32,
}
fn first_document(forms: &[(usize, BoxScorer<'_>)]) -> Option<DocId> {
    forms.iter().filter_map(|(_, form)| form.doc()).min()
}
impl<'a> SynonymScorer<'a> {
    /// `None` when no form can match; otherwise the union of the forms' documents.
    pub(crate) fn new(forms: Vec<(usize, BoxScorer<'a>)>) -> Option<Self> {
        if forms.is_empty() {
            return None;
        }
        let upper_bound = best_per_field(
            forms
                .iter()
                .map(|(field, form)| (*field, form.upper_bound())),
        );
        let largest = forms
            .iter()
            .map(|(_, form)| form.doc_count())
            .max()
            .unwrap_or(0);
        let weight = forms
            .iter()
            .filter(|(_, form)| form.doc_count() == largest)
            .map(|(_, form)| form.weight())
            .reduce(f32::min)
            .unwrap_or(0.0);
        Some(Self {
            current: first_document(&forms),
            forms,
            upper_bound,
            weight,
        })
    }
}

impl Scorer for SynonymScorer<'_> {
    fn doc(&self) -> Option<DocId> {
        self.current
    }

    fn next(&mut self) {
        if let Some(document) = self.current {
            for (_, form) in &mut self.forms {
                if form.doc() == Some(document) {
                    form.next();
                }
            }
            self.current = first_document(&self.forms);
        }
    }

    fn advance_to(&mut self, target: DocId) {
        if self.current.is_some_and(|document| document < target) {
            for (_, form) in &mut self.forms {
                form.advance_to(target);
            }
            self.current = first_document(&self.forms);
        }
    }

    fn score(&mut self, stats: &dyn SearchStats, doc: DocId) -> u64 {
        best_per_field(
            self.forms
                .iter_mut()
                .filter(|(_, form)| form.doc() == Some(doc))
                .map(|(field, form)| (*field, form.score(stats, doc))),
        )
    }

    fn upper_bound(&self) -> u64 {
        self.upper_bound
    }

    fn weight(&self) -> f32 {
        self.weight
    }
    fn block_bound(&self) -> Option<(u64, DocId)> {
        let mut last: Option<DocId> = None;
        // a form without a block bound counts with its whole-list bound, which limits nothing
        let bound = best_per_field(
            self.forms
                .iter()
                .filter(|(_, form)| form.doc().is_some())
                .map(|(field, form)| match form.block_bound() {
                    Some((bound, form_last)) => {
                        last = Some(last.map_or(form_last, |known| known.min(form_last)));
                        (*field, bound)
                    }
                    None => (*field, form.upper_bound()),
                }),
        );
        last.map(|last| (bound, last))
    }
}
