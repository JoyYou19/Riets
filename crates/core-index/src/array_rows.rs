use std::io;

use crate::types::{ARRAY_ROW_FLAG, ArrayRowId, DocId, XPathId};
pub const NO_PARENT_ROW: ArrayRowId = ArrayRowId(u64::MAX);

#[derive(Debug, Clone, Default)]
pub struct ArrayRowAllocator {
    next: ArrayRowId,
}

impl ArrayRowAllocator {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next: ArrayRowId(ARRAY_ROW_FLAG),
        }
    }

    #[must_use]
    pub const fn starting_at(next: ArrayRowId) -> Self {
        Self { next }
    }

    #[allow(
        clippy::expect_used,
        reason = "2^63 array row ids cannot be exhausted in practice"
    )]
    pub const fn alloc(&mut self) -> ArrayRowId {
        let id = self.next;
        self.next = ArrayRowId(
            id.raw()
                .checked_add(1)
                .expect("array row id space exhausted"),
        );
        id
    }

    #[must_use]
    pub const fn next(&self) -> ArrayRowId {
        self.next
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrayRowIndex {
    base: ArrayRowId,
    //array row -> its root document's packed DocId.
    row_to_doc: Vec<DocId>,
    //rowid -> parent id
    parent_row: Vec<ArrayRowId>,
    //in which [i] of the parent was this element in
    element_index: Vec<u32>,
    array_xpath: Vec<XPathId>,
}

impl ArrayRowIndex {
    #[must_use]
    pub const fn new(base: ArrayRowId) -> Self {
        Self {
            base,
            row_to_doc: Vec::new(),
            element_index: Vec::new(),
            parent_row: Vec::new(),
            array_xpath: Vec::new(),
        }
    }

    fn slot(&self, array_row_id: ArrayRowId) -> Option<usize> {
        usize::try_from(array_row_id.raw().checked_sub(self.base.raw())?).ok()
    }

    #[must_use]
    pub fn parent_of(&self, array_row_id: ArrayRowId) -> Option<ArrayRowId> {
        let parent = *self.parent_row.get(self.slot(array_row_id)?)?;
        (parent != NO_PARENT_ROW).then_some(parent)
    }

    pub fn push_row(
        &mut self,
        array_row_id: ArrayRowId,
        array_xpath: XPathId,
        doc: DocId,
        parent: Option<ArrayRowId>,
        element_index: u32,
    ) {
        if self.row_to_doc.is_empty() {
            self.base = array_row_id;
        }
        debug_assert_eq!(
            array_row_id.raw(),
            self.base.raw() + self.row_to_doc.len() as u64,
            "array rows must be pushed in allocation order"
        );
        debug_assert!(
            self.row_to_doc.last().is_none_or(|&last| last <= doc),
            "array rows must be pushed in document order"
        );
        self.row_to_doc.push(doc);
        self.parent_row.push(parent.unwrap_or(NO_PARENT_ROW));
        self.element_index.push(element_index);
        self.array_xpath.push(array_xpath);
    }

    #[must_use]
    pub fn element_index_of(&self, array_row_id: ArrayRowId) -> Option<u32> {
        self.element_index.get(self.slot(array_row_id)?).copied()
    }

    #[must_use]
    pub fn doc_of(&self, array_row_id: ArrayRowId) -> Option<DocId> {
        self.row_to_doc.get(self.slot(array_row_id)?).copied()
    }

    #[must_use]
    pub const fn max_array_row(&self) -> Option<ArrayRowId> {
        if self.is_empty() {
            None
        } else {
            Some(ArrayRowId(
                self.base.raw() + self.row_to_doc.len() as u64 - 1,
            ))
        }
    }

    pub fn merge_from(&mut self, other: &Self) -> io::Result<()> {
        if other.is_empty() {
            return Ok(());
        }
        if self.is_empty() {
            self.base = other.base;
        } else if other.base.raw() != self.base.raw() + self.len() as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "array row index gap: cannot merge base {} (len {}) with base {} — reindex required",
                    self.base.raw(),
                    self.len(),
                    other.base.raw()
                ),
            ));
        }
        self.row_to_doc.extend_from_slice(&other.row_to_doc);
        self.element_index.extend_from_slice(&other.element_index);
        self.parent_row.extend_from_slice(&other.parent_row);
        self.array_xpath.extend_from_slice(&other.array_xpath);
        Ok(())
    }

    #[must_use]
    pub fn element_indices(&self) -> &[u32] {
        &self.element_index
    }

    #[must_use]
    pub fn row_to_doc(&self) -> &[DocId] {
        &self.row_to_doc
    }
    #[must_use]
    pub fn parent_rows(&self) -> &[ArrayRowId] {
        &self.parent_row
    }

    #[must_use]
    pub const fn base(&self) -> ArrayRowId {
        self.base
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.row_to_doc.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.row_to_doc.is_empty()
    }
    pub fn array_xpath(&self) -> &[XPathId] {
        &self.array_xpath
    }
    #[must_use]
    pub fn table(&self) -> RowTable<'_> {
        RowTable {
            base: self.base,
            documents: &self.row_to_doc,
        }
    }
}

impl Default for ArrayRowIndex {
    fn default() -> Self {
        Self::new(ArrayRowId(0))
    }
}
/// The rows of one segment: row `base + i` belongs to `documents[i]`.
#[derive(Debug, Clone, Copy)]
pub struct RowTable<'a> {
    base: ArrayRowId,
    documents: &'a [DocId],
}

/// The rows of every segment, in row order. Both row ids and their documents ascend.
#[derive(Debug)]
pub struct RowMap<'a> {
    tables: Vec<RowTable<'a>>,
}

impl<'a> RowMap<'a> {
    #[must_use]
    pub fn new(mut tables: Vec<RowTable<'a>>) -> Self {
        tables.retain(|table| !table.documents.is_empty());
        tables.sort_unstable_by_key(|table| table.base);
        Self { tables }
    }

    /// The document that owns `row`.
    #[must_use]
    pub fn doc_of(&self, row: u64) -> Option<DocId> {
        let after = self.tables.partition_point(|table| table.base.raw() <= row);
        let table = self.tables.get(after.checked_sub(1)?)?;
        let offset = usize::try_from(row - table.base.raw()).ok()?;
        table.documents.get(offset).copied()
    }

    /// The first row of `doc`, or of the next document that has rows.
    #[must_use]
    pub fn first_row_from(&self, doc: DocId) -> Option<u64> {
        let at = self
            .tables
            .partition_point(|table| table.documents.last().is_some_and(|&last| last < doc));
        let table = self.tables.get(at)?;
        let offset = table.documents.partition_point(|&owner| owner < doc);
        Some(table.base.raw() + offset as u64)
    }
}
