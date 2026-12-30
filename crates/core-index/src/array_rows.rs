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
    documents: RowDocs,
    //how many rows back the parent is; 0 = no parent
    parent_back: Column<u32>,
    //in which [i] of the parent was this element in
    element_index: Vec<u32>,
    array_xpath: Column<u8>,
}

impl ArrayRowIndex {
    #[must_use]
    pub const fn new(base: ArrayRowId) -> Self {
        Self {
            base,
            documents: RowDocs {
                first: 0,
                offsets: Column::new(),
                len: 0,
            },
            parent_back: Column::new(),
            element_index: Vec::new(),
            array_xpath: Column::new(),
        }
    }

    /// Room for exactly this many more rows, so no memory is left unused.
    pub fn reserve(&mut self, rows: usize) {
        self.documents.offsets.reserve(rows);
        self.parent_back.reserve(rows);
        self.element_index.reserve_exact(rows);
        self.array_xpath.reserve(rows);
    }

    fn slot(&self, array_row_id: ArrayRowId) -> Option<usize> {
        usize::try_from(array_row_id.raw().checked_sub(self.base.raw())?).ok()
    }

    #[must_use]
    pub fn parent_of(&self, array_row_id: ArrayRowId) -> Option<ArrayRowId> {
        let back = self.parent_back.get(self.slot(array_row_id)?)?;
        (back != 0).then(|| ArrayRowId(array_row_id.raw().wrapping_sub(back)))
    }

    pub fn push_row(
        &mut self,
        array_row_id: ArrayRowId,
        array_xpath: XPathId,
        doc: DocId,
        parent: Option<ArrayRowId>,
        element_index: u32,
    ) {
        if self.is_empty() {
            self.base = array_row_id;
        }
        debug_assert_eq!(
            array_row_id.raw(),
            self.base.raw() + self.len() as u64,
            "array rows must be pushed in allocation order"
        );
        debug_assert!(
            self.documents.last().is_none_or(|last| last <= doc),
            "array rows must be pushed in document order"
        );
        self.documents.push(doc);
        self.parent_back
            .push(parent.map_or(0, |parent| array_row_id.raw().wrapping_sub(parent.raw())));
        self.element_index.push(element_index);
        self.array_xpath.push(u64::from(array_xpath));
    }

    #[must_use]
    pub fn element_index_of(&self, array_row_id: ArrayRowId) -> Option<u32> {
        self.element_index.get(self.slot(array_row_id)?).copied()
    }

    #[must_use]
    pub fn doc_of(&self, array_row_id: ArrayRowId) -> Option<DocId> {
        self.documents.get(self.slot(array_row_id)?)
    }

    /// Every row, in row id order.
    pub fn rows(&self) -> impl Iterator<Item = Row> + '_ {
        (0..self.len()).filter_map(move |at| {
            let id = ArrayRowId(self.base.raw() + at as u64);
            Some(Row {
                doc: self.documents.get(at)?,
                parent: self.parent_of(id),
                element_index: *self.element_index.get(at)?,
                array_xpath: XPathId::try_from(self.array_xpath.get(at)?).ok()?,
            })
        })
    }

    #[must_use]
    pub const fn max_array_row(&self) -> Option<ArrayRowId> {
        if self.is_empty() {
            None
        } else {
            Some(ArrayRowId(self.base.raw() + self.len() as u64 - 1))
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
        for row in other.rows() {
            let id = ArrayRowId(self.base.raw() + self.len() as u64);
            self.push_row(id, row.array_xpath, row.doc, row.parent, row.element_index);
        }
        Ok(())
    }

    #[must_use]
    pub const fn base(&self) -> ArrayRowId {
        self.base
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.documents.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub const fn table(&self) -> RowTable<'_> {
        RowTable {
            base: self.base,
            documents: &self.documents,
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
    documents: &'a RowDocs,
}

/// The rows of every segment, in row order. Both row ids and their documents ascend.
#[derive(Debug)]
pub struct RowMap<'a> {
    tables: Vec<RowTable<'a>>,
}

impl<'a> RowMap<'a> {
    #[must_use]
    pub fn new(mut tables: Vec<RowTable<'a>>) -> Self {
        tables.retain(|table| table.documents.len > 0);
        tables.sort_unstable_by_key(|table| table.base);
        Self { tables }
    }

    /// The document that owns `row`.
    #[must_use]
    pub fn doc_of(&self, row: u64) -> Option<DocId> {
        let after = self.tables.partition_point(|table| table.base.raw() <= row);
        let table = self.tables.get(after.checked_sub(1)?)?;
        let offset = usize::try_from(row - table.base.raw()).ok()?;
        table.documents.get(offset)
    }

    /// The first row of `doc`, or of the next document that has rows.
    #[must_use]
    pub fn first_row_from(&self, doc: DocId) -> Option<u64> {
        let at = self
            .tables
            .partition_point(|table| table.documents.last().is_some_and(|last| last < doc));
        let table = self.tables.get(at)?;
        let offset = table.documents.rows_before(doc);
        Some(table.base.raw() + offset as u64)
    }
}
/// A column of numbers that are nearly always small: stored as `S` until one doesn't fit.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Column<S> {
    Small(Vec<S>),
    Large(Vec<u64>),
}

impl<S: Copy + Into<u64> + TryFrom<u64>> Column<S> {
    const fn new() -> Self {
        Self::Small(Vec::new())
    }

    fn push(&mut self, value: u64) {
        match self {
            Self::Small(values) => {
                if let Ok(small) = S::try_from(value) {
                    values.push(small);
                } else {
                    let mut wide: Vec<u64> = values.iter().map(|&v| v.into()).collect();
                    wide.push(value);
                    *self = Self::Large(wide);
                }
            }
            Self::Large(values) => values.push(value),
        }
    }

    fn get(&self, at: usize) -> Option<u64> {
        match self {
            Self::Small(values) => values.get(at).map(|&v| v.into()),
            Self::Large(values) => values.get(at).copied(),
        }
    }

    fn reserve(&mut self, additional: usize) {
        match self {
            Self::Small(values) => values.reserve_exact(additional),
            Self::Large(values) => values.reserve_exact(additional),
        }
    }
}

/// The document of every row, as its distance from the first one: 4 bytes instead of 8.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowDocs {
    first: DocId,
    offsets: Column<u32>,
    len: usize,
}

impl RowDocs {
    fn push(&mut self, doc: DocId) {
        if self.len == 0 {
            self.first = doc;
        }
        // wrapping: a smaller id becomes a large number, which widens the column, and still adds back
        self.offsets.push(doc.wrapping_sub(self.first));
        self.len += 1;
    }

    fn get(&self, at: usize) -> Option<DocId> {
        self.offsets
            .get(at)
            .map(|offset| self.first.wrapping_add(offset))
    }

    fn last(&self) -> Option<DocId> {
        self.get(self.len.checked_sub(1)?)
    }

    /// How many rows belong to documents before `doc`.
    fn rows_before(&self, doc: DocId) -> usize {
        let (mut low, mut high) = (0, self.len);
        while low < high {
            let middle = low + (high - low) / 2;
            if self.get(middle).is_some_and(|owner| owner < doc) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }
}

/// One row, unpacked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub doc: DocId,
    pub parent: Option<ArrayRowId>,
    pub element_index: u32,
    pub array_xpath: XPathId,
}
