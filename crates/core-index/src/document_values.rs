//doc-id > numeric_value FAST
use crate::numeric_column::Column;
/// A field is dense when values × this ≥ slots, i.e. at least half its slots hold a value.
pub const DENSE_MINIMUM_DENOMINATOR: u64 = 2;
//recors per sparce block.
pub const SPARSE_BLOCK_LENGTH: usize = 256;
const BLOCK_SIZE: usize = 256;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocValues {
    Dense {
        /// bit `slot % 64` of word `slot / 64` is set when the slot holds a value
        presence_bits: Column<u64>,
        /// packed value per slot, 0 where absent
        values_by_slot: Column<u64>,
        /// number of slots holding a value
        value_count: usize,
    },
    Sparse {
        /// slot, value, slot, value, … sorted by slot; a slot's values in insertion order
        records: Column<u64>,
        /// first slot of every `SPARSE_BLOCK_LENGTH` records
        block_first_slots: Column<u64>,
    },
}
impl Default for DocValues {
    fn default() -> Self {
        Self::Sparse {
            records: Column::default(),
            block_first_slots: Column::default(),
        }
    }
}
/// Words in the presence bitmap of a dense field with `slot_count` slots.
#[must_use]
pub const fn presence_word_count(slot_count: u64) -> u64 {
    slot_count.div_ceil(64)
}

/// Entries in the block index of a sparse field with `record_count` records.
#[must_use]
pub const fn sparse_block_count(record_count: usize) -> usize {
    record_count.div_ceil(SPARSE_BLOCK_LENGTH)
}
// fn first_doc_of_each_block(entries: &[(DocId, u64)]) -> Vec<DocId> {
//     entries
//         .chunks(BLOCK_SIZE)
//         .filter_map(|chunk| chunk.first().map(|entry| entry.0))
//         .collect()
// }
impl DocValues {
    #[must_use]
    pub fn build(points_by_slot: &[(u64, u64)], slot_count: u64) -> Self {
        let single_valued = points_by_slot
            .windows(2)
            .all(|pair| matches!(pair, [first, second] if first.0 < second.0));
        let dense = single_valued
            && !points_by_slot.is_empty()
            && (points_by_slot.len() as u64).saturating_mul(DENSE_MINIMUM_DENOMINATOR)
                >= slot_count;

        if dense {
            let mut presence_bits =
                vec![0u64; usize::try_from(presence_word_count(slot_count)).unwrap_or(0)];
            let mut values_by_slot = vec![0u64; usize::try_from(slot_count).unwrap_or(0)];
            for &(slot, packed_value) in points_by_slot {
                let Ok(slot_index) = usize::try_from(slot) else {
                    continue;
                };
                if let Some(word) = presence_bits.get_mut(slot_index / 64) {
                    *word |= 1 << (slot_index % 64);
                }
                if let Some(value) = values_by_slot.get_mut(slot_index) {
                    *value = packed_value;
                }
            }
            return Self::Dense {
                presence_bits: Column::owned(presence_bits),
                values_by_slot: Column::owned(values_by_slot),
                value_count: points_by_slot.len(),
            };
        }

        let mut records = Vec::with_capacity(points_by_slot.len() * 2);
        for &(slot, packed_value) in points_by_slot {
            records.push(slot);
            records.push(packed_value);
        }
        let block_first_slots = points_by_slot
            .chunks(SPARSE_BLOCK_LENGTH)
            .filter_map(|block| block.first().map(|point| point.0))
            .collect();
        Self::Sparse {
            records: Column::owned(records),
            block_first_slots: Column::owned(block_first_slots),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Dense { value_count, .. } => *value_count,
            Self::Sparse { records, .. } => records.len() / 2,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[must_use]
    pub const fn is_dense(&self) -> bool {
        matches!(self, Self::Dense { .. })
    }

    #[must_use]
    pub const fn is_mapped(&self) -> bool {
        match self {
            Self::Dense { values_by_slot, .. } => values_by_slot.is_mapped(),
            Self::Sparse { records, .. } => records.is_mapped(),
        }
    }

    /// Entries `slots_with_values_between` walks: every slot (holes included) when dense, every
    /// record when sparse. Step 5 compares it with the match count to choose scan or sort.
    #[must_use]
    pub fn scan_length(&self) -> usize {
        match self {
            Self::Dense { values_by_slot, .. } => values_by_slot.len(),
            Self::Sparse { records, .. } => records.len() / 2,
        }
    }

    /// The packed value of `slot`; its first one when the slot holds several.
    #[inline]
    #[must_use]
    pub fn get(&self, slot: u64) -> Option<u64> {
        let slot_index = usize::try_from(slot).ok()?;
        match self {
            Self::Dense {
                presence_bits,
                values_by_slot,
                ..
            } => {
                let word = presence_bits.as_slice().get(slot_index / 64)?;
                if word & (1 << (slot_index % 64)) == 0 {
                    return None;
                }
                values_by_slot.as_slice().get(slot_index).copied()
            }
            Self::Sparse {
                records,
                block_first_slots,
            } => {
                let records = records.as_slice();
                let record_count = records.len() / 2;
                // blocks starting below `slot`: its first record is in the last of them, or is
                // the very first record of the block after it
                let blocks_before = block_first_slots
                    .as_slice()
                    .partition_point(|&first_slot| first_slot < slot);
                let search_start = blocks_before.saturating_sub(1) * SPARSE_BLOCK_LENGTH;
                let search_end = (blocks_before * SPARSE_BLOCK_LENGTH + 1)
                    .min(record_count)
                    .max(search_start);
                // lower bound: the first record whose slot is not below `slot`
                let (mut low, mut high) = (search_start, search_end);
                while low < high {
                    let middle = low + (high - low) / 2;
                    if records
                        .get(middle * 2)
                        .is_some_and(|&record_slot| record_slot < slot)
                    {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                if records.get(low * 2) == Some(&slot) {
                    records.get(low * 2 + 1).copied()
                } else {
                    None
                }
            }
        }
    }

    /// (slot, packed value) pairs in slot order.
    pub fn iter_entries(&self) -> Box<dyn Iterator<Item = (u64, u64)> + '_> {
        match self {
            Self::Dense {
                presence_bits,
                values_by_slot,
                ..
            } => Box::new(
                presence_bits
                    .as_slice()
                    .iter()
                    .enumerate()
                    .flat_map(|(word_index, &word)| SetBits {
                        remaining_bits: word,
                        first_position: word_index * 64,
                    })
                    .filter_map(|slot_index| {
                        values_by_slot
                            .as_slice()
                            .get(slot_index)
                            .map(|&packed_value| (slot_index as u64, packed_value))
                    }),
            ),
            Self::Sparse { records, .. } => {
                Box::new(
                    records.as_slice().as_chunks::<2>().0.iter().filter_map(
                        |record| match *record {
                            [slot, packed_value] => Some((slot, packed_value)),
                            _ => None,
                        },
                    ),
                )
            }
        }
    }

    /// Slots whose packed value lies in `lowest_value..=highest_value`, ascending and
    /// deduplicated. One pass in slot order: cheaper than sorting the BKD run for wide ranges.
    #[must_use]
    pub fn slots_with_values_between(
        &self,
        lowest_value: u64,
        highest_value: u64,
        expected_matches: usize,
    ) -> Vec<u64> {
        let mut matching_slots: Vec<u64> = Vec::with_capacity(expected_matches);
        match self {
            Self::Dense {
                presence_bits,
                values_by_slot,
                ..
            } => {
                // `value - lowest <= highest - lowest` (wrapping) is one compare per value, so
                // the compiler can vectorize each 64-value chunk; presence bits then drop holes
                let value_width = highest_value.wrapping_sub(lowest_value);
                let chunks = presence_bits
                    .as_slice()
                    .iter()
                    .zip(values_by_slot.as_slice().chunks(64));
                for (word_index, (&present_word, values_chunk)) in chunks.enumerate() {
                    if present_word == 0 {
                        continue;
                    }
                    let mut in_range_bits = 0u64;
                    for (bit, &packed_value) in values_chunk.iter().enumerate() {
                        in_range_bits |=
                            u64::from(packed_value.wrapping_sub(lowest_value) <= value_width)
                                << bit;
                    }
                    let matches = SetBits {
                        remaining_bits: present_word & in_range_bits,
                        first_position: word_index * 64,
                    };
                    matching_slots.extend(matches.map(|slot_index| slot_index as u64));
                }
            }
            Self::Sparse { records, .. } => {
                for record in records.as_slice().as_chunks::<2>().0 {
                    if let [slot, packed_value] = *record
                        && (lowest_value..=highest_value).contains(&packed_value)
                        && matching_slots.last() != Some(&slot)
                    {
                        matching_slots.push(slot);
                    }
                }
            }
        }
        matching_slots
    }
}

/// Positions of the set bits of a word, offset by `first_position`, ascending.
struct SetBits {
    remaining_bits: u64,
    first_position: usize,
}

impl Iterator for SetBits {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.remaining_bits == 0 {
            return None;
        }
        let bit = self.remaining_bits.trailing_zeros() as usize;
        self.remaining_bits &= self.remaining_bits - 1; // clear the lowest set bit
        Some(self.first_position + bit)
    }
}
