pub mod handle;
mod immutable;

pub use handle::SegmentHandle;
pub use immutable::ImmutableSegment;

use std::collections::BTreeMap;

use crate::{
    numeric_values::NumericFields,
    text_values::TextFields,
    types::{ARRAY_ROW_FLAG, DocId, FieldStats, XPathId},
};

/// Compute the min/max `DocId` present in a segment from both text
/// (`doc_lengths`) and numeric-only (BKD points) sources.
#[must_use]
pub fn compute_doc_id_range(
    doc_lengths: &BTreeMap<(DocId, XPathId), u32>,
    numeric_fields: &NumericFields,
    text_fields: &TextFields,
) -> Option<(DocId, DocId)> {
    let mut range: Option<(DocId, DocId)> = None;

    for &(doc_id, _) in doc_lengths.keys() {
        if doc_id & ARRAY_ROW_FLAG != 0 {
            continue; // array row id, not a document id
        }
        range = Some(match range {
            None => (doc_id, doc_id),
            Some((min, max)) => (min.min(doc_id), max.max(doc_id)),
        });
    }

    let field_bounds = numeric_fields
        .iter()
        .filter_map(|(_, field)| field.doc_id_bounds())
        .chain(
            text_fields
                .iter()
                .filter_map(|(_, field)| field.doc_id_bounds()),
        );
    for (lowest_doc_id, highest_doc_id) in field_bounds {
        range = Some(match range {
            None => (lowest_doc_id, highest_doc_id),
            Some((min, max)) => (min.min(lowest_doc_id), max.max(highest_doc_id)),
        });
    }

    range
}

/// Derive per-field stats from `doc_lengths`. This is the single source of
/// truth so that in-memory segments and reopened disk segments agree.
pub fn build_field_stats(
    doc_lengths: impl IntoIterator<Item = ((DocId, XPathId), u32)>,
) -> BTreeMap<XPathId, FieldStats> {
    let mut stats: BTreeMap<XPathId, FieldStats> = BTreeMap::new();

    for ((_, xpath), len) in doc_lengths {
        let entry = stats.entry(xpath).or_default();
        entry.doc_count += 1;
        entry.total_doc_len += u64::from(len);
    }

    stats
}
