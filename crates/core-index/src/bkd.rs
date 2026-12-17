//! Every (value, slot) point of one numeric field, sorted by value: answers range filters,
//! sorting and top-k.
//K = 1 BKD tree for now, later need something smarter for multi-number values like (lat long)
use std::{cmp::Ordering, ops::Range};

use crate::{
    numeric_column::{Column, SlotMap},
    numeric_values::{NumericBound, NumericKind, NumericValue, pack, unpack},
    types::DocId,
};

/// The slot of each point: u32 when the field's slot map fits, u64 otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slots {
    Narrow(Column<u32>),
    Wide(Column<u64>),
}

impl Default for Slots {
    fn default() -> Self {
        Self::Narrow(Column::default())
    }
}

impl Slots {
    /// Narrow when `narrow` is set; the caller passes `SlotMap::fits_in_u32`.
    #[must_use]
    pub fn from_vec(slots: Vec<u64>, narrow: bool) -> Self {
        if narrow {
            let narrow_slots = slots
                .into_iter()
                .map(|slot| u32::try_from(slot).unwrap_or(u32::MAX))
                .collect();
            Self::Narrow(Column::owned(narrow_slots))
        } else {
            Self::Wide(Column::owned(slots))
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Narrow(column) => column.len(),
            Self::Wide(column) => column.len(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub const fn is_narrow(&self) -> bool {
        matches!(self, Self::Narrow(_))
    }

    #[must_use]
    pub const fn is_mapped(&self) -> bool {
        match self {
            Self::Narrow(column) => column.is_mapped(),
            Self::Wide(column) => column.is_mapped(),
        }
    }

    /// The slot at `position` in value order.
    #[inline]
    #[must_use]
    pub fn slot_at(&self, position: usize) -> Option<u64> {
        match self {
            Self::Narrow(column) => column.as_slice().get(position).map(|&slot| u64::from(slot)),
            Self::Wide(column) => column.as_slice().get(position).copied(),
        }
    }

    /// The ids of the points at `positions`, ascending and deduplicated. Sorts the slots (u32
    /// for nearly every field: half the bytes of sorting ids), then converts each one; `id_of`
    /// is monotonic, so the ids stay sorted.
    #[must_use]
    pub fn sorted_unique_ids(&self, positions: Range<usize>, slot_map: &SlotMap) -> Vec<DocId> {
        match self {
            Self::Narrow(column) => {
                let mut slots = column
                    .as_slice()
                    .get(positions)
                    .unwrap_or_default()
                    .to_vec();
                slots.sort_unstable();
                slots.dedup();
                slots
                    .into_iter()
                    .map(|slot| slot_map.id_of(u64::from(slot)))
                    .collect()
            }
            Self::Wide(column) => {
                let mut slots = column
                    .as_slice()
                    .get(positions)
                    .unwrap_or_default()
                    .to_vec();
                slots.sort_unstable();
                slots.dedup();
                slots.into_iter().map(|slot| slot_map.id_of(slot)).collect()
            }
        }
    }
}

/// Every (value, slot) point of one field, sorted by value then slot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bkd {
    /// packed values, ascending
    values: Column<u64>,
    /// `slots` at position `i` holds `values[i]`
    slots: Slots,
}

impl Bkd {
    /// From (packed value, slot) points in any order.
    #[must_use]
    pub fn build(mut points: Vec<(u64, u64)>, narrow: bool) -> Self {
        points.sort_unstable();
        let (values, slots): (Vec<u64>, Vec<u64>) = points.into_iter().unzip();
        Self {
            values: Column::owned(values),
            slots: Slots::from_vec(slots, narrow),
        }
    }

    /// From columns read from disk. Lengths are checked here; value order only in debug
    /// builds, because checking it at open would read the whole column from disk.
    pub fn from_columns(values: Column<u64>, slots: Slots) -> Result<Self, &'static str> {
        if values.len() != slots.len() {
            return Err("bkd value and slot columns differ in length");
        }
        debug_assert!(
            values.as_slice().is_sorted(),
            "bkd points must be sorted by packed value"
        );
        Ok(Self { values, slots })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Packed values, ascending.
    #[must_use]
    pub fn values(&self) -> &[u64] {
        self.values.as_slice()
    }

    #[must_use]
    pub const fn slots(&self) -> &Slots {
        &self.slots
    }

    #[must_use]
    pub const fn is_mapped(&self) -> bool {
        self.values.is_mapped()
    }

    /// Positions, in value order, of every point inside the bounds.
    #[must_use]
    pub fn value_run(
        &self,
        kind: NumericKind,
        lower_bound: Option<NumericBound>,
        upper_bound: Option<NumericBound>,
    ) -> Range<usize> {
        let values = self.values();
        let start = lower_bound.map_or(0, |bound| {
            count_below(values, kind, bound.value, !bound.inclusive)
        });
        let end = upper_bound.map_or(values.len(), |bound| {
            count_below(values, kind, bound.value, bound.inclusive)
        });
        start..end.max(start)
    }
}

/// How many values sort before `bound` (before-or-equal when `or_equal`). Compares packed u64s
/// when the bound has the field's kind, which is what the query layer produces, and falls back
/// to the exact mixed int/float order otherwise.
fn count_below(values: &[u64], kind: NumericKind, bound: NumericValue, or_equal: bool) -> usize {
    if bound.kind() == kind {
        let packed_bound = pack(bound);
        if or_equal {
            values.partition_point(|&value| value <= packed_bound)
        } else {
            values.partition_point(|&value| value < packed_bound)
        }
    } else {
        values.partition_point(|&value| match unpack(value, kind).cmp(&bound) {
            Ordering::Less => true,
            Ordering::Equal => or_equal,
            Ordering::Greater => false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(value: i64, inclusive: bool) -> Option<NumericBound> {
        Some(NumericBound {
            value: NumericValue::Int(value),
            inclusive,
        })
    }

    /// values 1, 3, 3, 3, 7 on slots 4, 0, 2, 9, 1
    fn sample() -> Bkd {
        let points = [(1, 4), (3, 9), (7, 1), (3, 0), (3, 2)]
            .map(|(value, slot)| (pack(NumericValue::Int(value)), slot))
            .to_vec();
        Bkd::build(points, true)
    }

    #[test]
    fn build_sorts_by_value_then_slot() {
        let bkd = sample();
        let slots: Vec<Option<u64>> = (0..bkd.len()).map(|at| bkd.slots().slot_at(at)).collect();
        assert_eq!(slots, [Some(4), Some(0), Some(2), Some(9), Some(1)]);
    }

    #[test]
    fn value_run_respects_inclusive_and_exclusive_bounds() {
        let bkd = sample();
        let kind = NumericKind::Int;
        assert_eq!(bkd.value_run(kind, bound(3, true), bound(3, true)), 1..4);
        assert_eq!(bkd.value_run(kind, bound(3, false), None), 4..5);
        assert_eq!(bkd.value_run(kind, None, bound(3, false)), 0..1);
        assert_eq!(bkd.value_run(kind, None, None), 0..5);
        assert_eq!(bkd.value_run(kind, bound(8, true), None), 5..5);
        assert!(
            bkd.value_run(kind, bound(5, true), bound(2, true))
                .is_empty()
        );
    }

    #[test]
    fn float_bound_on_an_int_field_uses_exact_order() {
        let bkd = sample();
        let above = Some(NumericBound {
            value: NumericValue::Float(2.5),
            inclusive: true,
        });
        assert_eq!(bkd.value_run(NumericKind::Int, above, None), 1..5);
    }

    #[test]
    fn sorted_unique_ids_are_ascending_for_narrow_and_wide() {
        let slot_map = SlotMap {
            first_doc_id: 100,
            doc_id_span: 10,
            ..SlotMap::default()
        };
        let points = vec![(5, 7), (1, 3), (5, 3), (2, 0)];
        let narrow = Bkd::build(points.clone(), true);
        let wide = Bkd::build(points, false);
        assert!(narrow.slots().is_narrow() && !wide.slots().is_narrow());
        for bkd in [narrow, wide] {
            assert_eq!(
                bkd.slots().sorted_unique_ids(0..4, &slot_map),
                [100, 103, 107]
            );
        }
    }

    #[test]
    fn mismatched_columns_are_rejected() {
        let values = Column::owned(vec![1, 2]);
        let slots = Slots::Narrow(Column::owned(vec![0]));
        assert!(Bkd::from_columns(values, slots).is_err());
    }
}
