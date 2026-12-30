//busu godigs sito izpipet palidzeja daudz AI viss diezgan saprotami bet basically samazina ram daudzumu
use crate::types::{ARRAY_ROW_FLAG, DocId};
use memmap2::Mmap;
use std::{fmt, sync::Arc};
mod sealed {
    pub(crate) trait Sealed {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
    impl Sealed for u8 {}
}

/// A little-endian integer a column can hold in place. Only `u32` and `u64`: every bit
/// pattern is a valid value, which is what makes reading them straight from mapped bytes sound.
pub(crate) trait Word:
    sealed::Sealed + Copy + Ord + Default + fmt::Debug + Send + Sync + 'static
{
    const BYTES: usize;
    fn append_le_bytes(self, buffer: &mut Vec<u8>);
}
impl Word for u8 {
    const BYTES: usize = 1;
    fn append_le_bytes(self, buffer: &mut Vec<u8>) {
        buffer.push(self);
    }
}
impl Word for u32 {
    const BYTES: usize = 4;
    fn append_le_bytes(self, buffer: &mut Vec<u8>) {
        buffer.extend_from_slice(&self.to_le_bytes());
    }
}

impl Word for u64 {
    const BYTES: usize = 8;
    fn append_le_bytes(self, buffer: &mut Vec<u8>) {
        buffer.extend_from_slice(&self.to_le_bytes());
    }
}

// Columns are read in place, so the file's little-endian bytes must be the machine's own.
#[cfg(target_endian = "big")]
compile_error!("numeric columns are read in place from little-endian files");

/// no heap: the OS pages it in on first use and can drop those pages under memory pressure.
pub(crate) enum Column<T: Word> {
    /// in-memory segments
    Owned(Arc<[T]>),

    Mapped {
        map: Arc<Mmap>,
        offset: usize,
        length: usize,
    },
}

impl<T: Word> Column<T> {
    #[must_use]
    pub(crate) fn owned(values: Vec<T>) -> Self {
        Self::Owned(values.into())
    }

    /// A view of `length` words at byte `offset` of `map`, or `None` when that range does not
    /// fit inside the map or is not aligned.
    #[must_use]
    pub(crate) fn mapped(map: &Arc<Mmap>, offset: usize, length: usize) -> Option<Self> {
        let byte_length = length.checked_mul(T::BYTES)?;
        let end = offset.checked_add(byte_length)?;
        let bytes = map.get(offset..end)?;

        // the writer keeps every column aligned: a misaligned one means a corrupt file
        if bytes.as_ptr().align_offset(align_of::<T>()) != 0 {
            return None;
        }
        Some(Self::Mapped {
            map: Arc::clone(map),
            offset,
            length,
        })
    }

    #[inline]
    #[must_use]
    pub(crate) fn as_slice(&self) -> &[T] {
        match self {
            Self::Owned(values) => values,
            Self::Mapped {
                map,
                offset,
                length,
            } => {
                let Some(bytes) = map.get(*offset..*offset + *length * T::BYTES) else {
                    return &[];
                };
                #[allow(
                    clippy::cast_ptr_alignment,
                    reason = "alignment was checked in `mapped`"
                )]
                let first_word = bytes.as_ptr().cast::<T>();
                // SAFETY: `mapped` checked that this range lies inside the map and starts on a
                // boundary of T's alignment (the machine is little-endian: see the
                // `compile_error!` above). T is u32 or u64 (sealed), valid for every bit pattern,
                // and the Arc keeps the map alive for as long as the returned borrow of `self`.
                unsafe { std::slice::from_raw_parts(first_word, *length) }
            }
        }
    }

    #[inline]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Owned(values) => values.len(),
            Self::Mapped { length, .. } => *length,
        }
    }

    #[inline]
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// True when the column reads from a mapped file rather than the heap.
    #[must_use]
    pub(crate) const fn is_mapped(&self) -> bool {
        matches!(self, Self::Mapped { .. })
    }
}

impl<T: Word> Clone for Column<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Owned(values) => Self::Owned(Arc::clone(values)),
            Self::Mapped {
                map,
                offset,
                length,
            } => Self::Mapped {
                map: Arc::clone(map),
                offset: *offset,
                length: *length,
            },
        }
    }
}

impl<T: Word> Default for Column<T> {
    fn default() -> Self {
        Self::Owned(Arc::from(Vec::new()))
    }
}

impl<T: Word> PartialEq for Column<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Word> Eq for Column<T> {}

impl<T: Word> fmt::Debug for Column<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Column")
            .field("length", &self.len())
            .field("mapped", &self.is_mapped())
            .finish()
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SlotMap {
    pub first_doc_id: DocId,
    pub doc_id_span: u64,
    pub first_row_id: DocId,
    pub row_id_span: u64,
}
impl SlotMap {
    pub fn covering_every_id(ids: impl IntoIterator<Item = DocId>) -> Self {
        let mut doc_id_range: Option<(DocId, DocId)> = None;
        let mut row_id_range: Option<(DocId, DocId)> = None;
        for id in ids {
            let range = if id & ARRAY_ROW_FLAG == 0 {
                &mut doc_id_range
            } else {
                &mut row_id_range
            };
            *range = Some(range.map_or((id, id), |(lowest, highest)| {
                (lowest.min(id), highest.max(id))
            }));
        }
        let (first_doc_id, doc_id_span) =
            doc_id_range.map_or((0, 0), |(lowest, highest)| (lowest, highest - lowest + 1));
        let (first_row_id, row_id_span) =
            row_id_range.map_or((0, 0), |(lowest, highest)| (lowest, highest - lowest + 1));
        Self {
            first_doc_id,
            doc_id_span,
            first_row_id,
            row_id_span,
        }
    }
    /// Number of slots: plain docs, then array rows.
    pub const fn slot_count(&self) -> u64 {
        self.doc_id_span + self.row_id_span
    }
    /// Whether every slot fits a u32 column.
    pub const fn fits_in_u32(&self) -> bool {
        self.slot_count() <= 1 << 32
    }
    /// The slot of `id`, or `None` when `id` is outside the field's ranges.
    pub const fn slot_of(&self, id: DocId) -> Option<u64> {
        if id & ARRAY_ROW_FLAG == 0 {
            match id.checked_sub(self.first_doc_id) {
                Some(offset) if offset < self.doc_id_span => Some(offset),
                _ => None,
            }
        } else {
            match id.checked_sub(self.first_row_id) {
                Some(offset) if offset < self.row_id_span => Some(self.doc_id_span + offset),
                _ => None,
            }
        }
    }
    /// The id of `slot`. Monotonic: a larger slot always gives a larger id.
    #[inline]
    #[must_use]
    pub const fn id_of(&self, slot: u64) -> DocId {
        if slot < self.doc_id_span {
            self.first_doc_id + slot
        } else {
            self.first_row_id + (slot - self.doc_id_span)
        }
    }

    /// Lowest and highest plain doc id of the field (array rows excluded).
    #[must_use]
    pub const fn doc_id_bounds(&self) -> Option<(DocId, DocId)> {
        if self.doc_id_span == 0 {
            None
        } else {
            Some((self.first_doc_id, self.first_doc_id + self.doc_id_span - 1))
        }
    }

    /// Checks a map read from disk: doc ids without the row flag, row ids with it, and no
    /// arithmetic in `slot_of` / `id_of` can overflow.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        let docs_valid = self.doc_id_span == 0
            || (self.first_doc_id & ARRAY_ROW_FLAG == 0
                && match self.first_doc_id.checked_add(self.doc_id_span - 1) {
                    Some(last_doc_id) => last_doc_id & ARRAY_ROW_FLAG == 0,
                    None => false,
                });
        let rows_valid = self.row_id_span == 0
            || (self.first_row_id & ARRAY_ROW_FLAG != 0
                && self
                    .first_row_id
                    .checked_add(self.row_id_span - 1)
                    .is_some());
        docs_valid && rows_valid && self.doc_id_span.checked_add(self.row_id_span).is_some()
    }
}
