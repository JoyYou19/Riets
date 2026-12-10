use roaring::RoaringTreemap;

use crate::{
    document::policy::{ExactMode, WeightInterval},
    numeric_values::NumericValue,
    types::{ArrayRowId, DocId, XPathId},
};

// Represents one entry in the database documents
#[derive(Debug, Clone)]
pub struct IndexedDocument {
    pub doc_id: DocId,
    pub parts: Vec<DocumentPart>,
    pub numeric_points: Vec<NumericPoint>,
    pub array_rows: Vec<ArrayRow>,
    pub bool_points: Vec<BoolPoint>,
}

#[derive(Debug, Clone)]
pub struct ArrayRow {
    pub array_row_id: ArrayRowId,
     /// xpath of the array field this row is an element of (`cast`, not `cast/role`)
    pub array_xpath: XPathId,
    pub parent: Option<ArrayRowId>,
    pub parts: Vec<DocumentPart>,
    pub numeric_points: Vec<NumericPoint>,
    pub element_index: u32,
    pub bool_points: Vec<BoolPoint>,
}

impl ArrayRow {
    #[must_use]
    pub const fn new(
        array_row_id: ArrayRowId,
        array_xpath:XPathId,
        parent: Option<ArrayRowId>,
        element_index: u32,
    ) -> Self {
        Self {
            array_row_id,
            array_xpath,
            parent,
            parts: Vec::new(),
            element_index,
            numeric_points: Vec::new(),
            bool_points: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NumericPoint {
    pub xpath: XPathId,
    pub value: NumericValue,
}

#[derive(Debug, Default, Clone)]
pub struct BoolPoint {
    pub xpath: XPathId,
    pub value: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoolField {
    pub true_ids: RoaringTreemap,
    pub false_ids: RoaringTreemap,
}

impl IndexedDocument {
    #[must_use]
    pub const fn new(doc_id: DocId) -> Self {
        Self {
            doc_id,
            parts: Vec::new(),
            numeric_points: Vec::new(),
            array_rows: Vec::new(),
            bool_points: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentPart {
    pub xpath: XPathId,
    pub text: String,
    pub weight: WeightInterval,
    //exact case sesnse or nonsense
    pub exact_mode: Option<ExactMode>,
    /// The values are names (a text field's exact copy): each one is also filed whole, see
    /// `Analyzer::name_terms`.
    pub names: bool,
    pub analyzer: Option<String>,
    pub gap: u32,              // gap of joined arr elements
    pub segments: Vec<String>, // element texts for flattened repeated fields
}

impl DocumentPart {
    #[must_use]
    pub const fn flattened(
        xpath: XPathId,
        segments: Vec<String>,
        weight: WeightInterval,
        exact_mode: Option<ExactMode>,
        gap: u32,
    ) -> Self {
        Self {
            xpath,
            text: String::new(),
            weight,
            analyzer: None,
            exact_mode,
            names: false,
            segments,
            gap,
        }
    }

    #[must_use]
    pub fn with_analyzer(mut self, analyzer: Option<String>) -> Self {
        self.analyzer = analyzer;
        self
    }

    /// Marks the values as names (see `names`).
    #[must_use]
    pub const fn with_names(mut self, names: bool) -> Self {
        self.names = names;
        self
    }
    #[must_use]
    pub const fn is_flattened(&self) -> bool {
        !self.segments.is_empty()
    }
}
