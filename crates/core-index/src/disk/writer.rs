use bitpacking::{BitPacker, BitPacker4x};
use core_timing::timed;
use std::collections::BTreeMap;
use std::fs;
use std::io::SeekFrom;
use std::{
    fs::File,
    io::{self, BufWriter, Seek, Write},
    path::Path,
};

use crate::bkd::Slots;
use crate::disk::format::{NUMERIC_DENSE, NUMERIC_NARROW_SLOTS, TEXT_DENSE};
use crate::document::indexed::BoolField;
use crate::document_values::DocValues;
use crate::numeric_column::Word;
use crate::text_values::TextFields;
use crate::tmp_path_for;
use crate::{
    array_rows::ArrayRowIndex,
    disk::{
        block_cursor::{BlockCursor, TermRegion},
        format::{BLOCK_LEN, SkipEntry},
    },
    posting::{DeleteSet, PostingCursor, cursor::TermCursor},
};
use crate::{
    disk::{
        codec::{encode_block, push_var_u32},
        format::{SegmentFooter, SegmentHeader},
    },
    numeric_values::NumericFields,
    posting::PostingList,
    segment::ImmutableSegment,
    segment::compute_doc_id_range,
    term_dict::{TermDict, TermMeta},
    types::{DocId, XPathId},
};

/// One input's postings for one term: a disk region (copied undecoded when possible) or a
/// list in memory.
pub(crate) enum MergeSource<'a> {
    Disk { bytes: &'a [u8], meta: TermMeta },
    Memory(&'a PostingList),
}
struct BlockWriter {
    packer: BitPacker4x,
    // the block being built
    docs: [u64; 128],
    doc_count: u32,
    term_frequency: [u32; 128],
    weights: [u16; 128],
    max_weight: u16,
    slots: usize,

    // per-block stats, reset in flush()
    block_max_tf: u32,
    block_max_weight: u16,

    block_min_doc_len: u32, // for the block-max WAND bound
    block_positions_start: u32,
    block_offsets_start: u32,

    // output
    skip_table: Vec<u8>,
    blocks_packed: Vec<u8>,
    positions: Vec<u8>,
    offsets: Vec<u8>,
    block_count: u32,
    last_doc_id: u64,
}
impl BlockWriter {
    fn new() -> Self {
        Self {
            packer: BitPacker4x::new(),
            docs: [0; BLOCK_LEN],
            doc_count: 0,
            term_frequency: [0; BLOCK_LEN],
            weights: [0; BLOCK_LEN],
            max_weight: 0,
            slots: 0,
            block_max_tf: 0,
            block_max_weight: 0,
            block_min_doc_len: u32::MAX,
            block_positions_start: 0,
            block_offsets_start: 0,
            skip_table: Vec::new(),
            blocks_packed: Vec::with_capacity(64 * 1024),
            positions: Vec::with_capacity(64 * 1024),
            offsets: Vec::new(),
            block_count: 0,
            last_doc_id: 0,
        }
    }

    /// Encodes one term from its sources into this writer's buffers, replacing the previous
    /// term. A disk source is copied as raw bytes when nothing is deleted and the sources follow
    /// each other; otherwise the sources are merged through cursors, dropping deleted docs.
    fn write_term(
        &mut self,
        sources: &[MergeSource<'_>],
        deleted: &DeleteSet,
        doc_len: impl Fn(DocId) -> Option<u32>,
    ) -> io::Result<()> {
        self.skip_table.clear();
        self.blocks_packed.clear();
        self.positions.clear();
        self.offsets.clear();
        self.block_count = 0;
        self.slots = 0;
        self.last_doc_id = 0;
        self.doc_count = 0;
        self.max_weight = 0;
        self.reset_block_stats();
        if memory_lists_in_order(sources) {
            for source in sources {
                let MergeSource::Memory(list) = source else {
                    continue;
                };
                for posting in list.items() {
                    if posting.positions.is_empty() || deleted.contains(posting.doc_id) {
                        continue;
                    }
                    self.push(
                        posting.doc_id,
                        &posting.positions,
                        &posting.offsets,
                        posting.weight,
                        doc_len(posting.doc_id),
                    )?;
                }
            }
            return self.flush_block();
        }
        // each source's first and last doc, to see whether they follow each other
        let mut ranges = Vec::with_capacity(sources.len());
        for source in sources {
            ranges.push(match source {
                MergeSource::Disk { bytes, meta } => {
                    let region = TermRegion::split(bytes, *meta)?;
                    if region.block_count == 0 {
                        None
                    } else {
                        let first = SkipEntry::read_at(region.skip_table, 0)?.first_doc_id;
                        let last = SkipEntry::read_at(region.skip_table, region.block_count - 1)?
                            .last_doc_id;
                        Some((first, last))
                    }
                }
                MergeSource::Memory(list) => list
                    .items()
                    .first()
                    .zip(list.items().last())
                    .map(|(first, last)| (first.doc_id, last.doc_id)),
            });
        }
        let ordered = ranges
            .iter()
            .flatten()
            .zip(ranges.iter().flatten().skip(1))
            .all(|(before, after)| before.1 < after.0);

        // ordered: each source on its own; overlapping: all of them merged together
        let groups: Vec<Vec<&MergeSource<'_>>> = if ordered {
            sources.iter().map(|source| vec![source]).collect()
        } else {
            vec![sources.iter().collect()]
        };

        let mut positions: Vec<u32> = Vec::new();
        let mut offsets: Vec<(u32, u32)> = Vec::new();
        let mut more_positions: Vec<u32> = Vec::new();
        let mut more_offsets: Vec<(u32, u32)> = Vec::new();

        for group in groups {
            // raw copy: blocks and streams as they are, skip entries shifted
            if let [MergeSource::Disk { bytes, meta }] = group.as_slice()
                && deleted.is_empty()
            {
                let region = TermRegion::split(bytes, *meta)?;
                if region.block_count == 0 {
                    continue;
                }
                self.flush_block()?;
                let blocks_base = stream_offset(&self.blocks_packed)?;
                let positions_base = stream_offset(&self.positions)?;
                let offsets_base = stream_offset(&self.offsets)?;
                let shift = |value: u32, by: u32| {
                    value.checked_add(by).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "term postings exceed 4 GiB")
                    })
                };
                for index in 0..region.block_count {
                    let mut entry = SkipEntry::read_at(region.skip_table, index)?;
                    entry.block_start_offset = shift(entry.block_start_offset, blocks_base)?;
                    entry.positions_start_offset =
                        shift(entry.positions_start_offset, positions_base)?;
                    entry.offsets_start_offset = shift(entry.offsets_start_offset, offsets_base)?;
                    self.last_doc_id = entry.last_doc_id;
                    entry.write_to(&mut self.skip_table);
                }
                self.blocks_packed.extend_from_slice(region.blocks);
                self.positions.extend_from_slice(region.positions);
                self.offsets.extend_from_slice(region.offsets);
                self.block_count += u32::try_from(region.block_count).unwrap_or(u32::MAX);
                self.doc_count += meta.doc_freq;
                self.max_weight = self.max_weight.max(meta.max_weight);
                continue;
            }

            // decoded merge by doc id
            let mut cursors: Vec<TermCursor<'_>> = Vec::with_capacity(group.len());
            for source in &group {
                cursors.push(match source {
                    MergeSource::Disk { bytes, meta } => {
                        TermCursor::Block(Box::new(BlockCursor::new(bytes, *meta)?))
                    }
                    MergeSource::Memory(list) => TermCursor::Slice(PostingCursor::new(list)),
                });
            }

            while let Some(doc) = cursors.iter().filter_map(TermCursor::doc_id).min() {
                if !deleted.contains(doc) {
                    let mut weight = 0u16;

                    for (found, cursor) in cursors
                        .iter_mut()
                        .filter(|cursor| cursor.doc_id() == Some(doc))
                        .enumerate()
                    {
                        weight = weight.max(cursor.weight());
                        if found == 0 {
                            cursor.positions_into(&mut positions)?;
                            cursor.offsets_into(&mut offsets)?;
                        } else {
                            // the same doc in several sources: merge, as `from_sorted` did
                            cursor.positions_into(&mut more_positions)?;
                            cursor.offsets_into(&mut more_offsets)?;
                            let with_offsets = offsets.len() == positions.len()
                                && more_offsets.len() == more_positions.len();
                            let pad = std::iter::repeat((0, 0));
                            let mut both: Vec<(u32, (u32, u32))> = positions
                                .iter()
                                .copied()
                                .zip(offsets.iter().copied().chain(pad.clone()))
                                .chain(
                                    more_positions
                                        .iter()
                                        .copied()
                                        .zip(more_offsets.iter().copied().chain(pad)),
                                )
                                .collect();
                            both.sort_unstable_by_key(|(position, _)| *position);
                            both.dedup_by_key(|(position, _)| *position);
                            positions = both.iter().map(|(position, _)| *position).collect();
                            offsets = if with_offsets {
                                both.iter().map(|(_, offset)| *offset).collect()
                            } else {
                                Vec::new()
                            };
                        }
                    }
                    if !positions.is_empty() {
                        self.push(doc, &positions, &offsets, weight, doc_len(doc))?;
                    }
                }
                for cursor in &mut cursors {
                    if cursor.doc_id() == Some(doc) {
                        cursor.next();
                    }
                }
            }
            // a damaged block looks like the end of the list: writing on would lose the rest of it
            for cursor in &mut cursors {
                if let TermCursor::Block(block_cursor) = cursor
                    && let Some(error) = block_cursor.take_damage()
                {
                    return Err(error);
                }
            }
        }

        self.flush_block()?;
        Ok(())
    }

    fn push(
        &mut self,
        doc_id: DocId,
        positions: &[u32],
        offsets: &[(u32, u32)],
        weight: u16,
        doc_len: Option<u32>,
    ) -> io::Result<()> {
        self.doc_count += 1;
        self.max_weight = self.max_weight.max(weight);

        // a gap that does not fit u32 (the jump to array-row ids) starts a new block, whose
        // first doc is stored absolutely in its skip entry
        if self.slots > 0 && doc_id - self.last_doc_id > u64::from(u32::MAX) {
            self.flush_block()?;
        }

        if self.slots == 0 {
            self.block_positions_start = stream_offset(&self.positions)?;
            self.block_offsets_start = stream_offset(&self.offsets)?;
        }

        let tf = to_u32(positions.len(), "term frequency exceeds u32")?;
        let slot = self.slots;
        let (Some(doc_slot), Some(freq_slot), Some(weight_slot)) = (
            self.docs.get_mut(slot),
            self.term_frequency.get_mut(slot),
            self.weights.get_mut(slot),
        ) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "block slot out of range",
            ));
        };
        *doc_slot = doc_id;
        *freq_slot = tf;
        *weight_slot = weight;

        self.block_max_tf = self.block_max_tf.max(tf);
        self.block_max_weight = self.block_max_weight.max(weight);
        // 0 = unknown length: the block bound then falls back to the term bound
        self.block_min_doc_len = self.block_min_doc_len.min(doc_len.unwrap_or(0));

        let mut last_position = 0u32;
        for &position in positions {
            push_var_u32(&mut self.positions, position - last_position);
            last_position = position;
        }

        let has_offsets = !offsets.is_empty();
        debug_assert!(!has_offsets || offsets.len() == positions.len());
        self.offsets.push(u8::from(has_offsets));
        if has_offsets {
            for &(start, end) in offsets {
                push_var_u32(&mut self.offsets, start);
                push_var_u32(&mut self.offsets, end - start);
            }
        }

        self.slots += 1;
        self.last_doc_id = doc_id;

        if self.slots == BLOCK_LEN {
            self.flush_block()?;
        }
        Ok(())
    }

    fn flush_block(&mut self) -> io::Result<()> {
        if self.slots == 0 {
            return Ok(());
        }
        let len = self.slots;
        let block_start = stream_offset(&self.blocks_packed)?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "block slots out of range");
        let (Some(docs), Some(freqs), Some(weights)) = (
            self.docs.get(..len),
            self.term_frequency.get(..len),
            self.weights.get(..len),
        ) else {
            return Err(bad());
        };
        let (Some(&first_doc_id), Some(&last_doc_id)) = (docs.first(), docs.last()) else {
            return Err(bad());
        };

        encode_block(self.packer, docs, freqs, weights, &mut self.blocks_packed)?;

        (SkipEntry {
            first_doc_id,
            last_doc_id,
            block_start_offset: block_start,
            positions_start_offset: self.block_positions_start,
            offsets_start_offset: self.block_offsets_start,
            max_tf: self.block_max_tf,
            min_doc_len: self.block_min_doc_len,
            max_weight: self.block_max_weight,
            len: u8::try_from(len).map_err(|_overflow| bad())?,
        })
        .write_to(&mut self.skip_table);

        self.block_count += 1;
        self.slots = 0;
        self.reset_block_stats();
        Ok(())
    }

    const fn reset_block_stats(&mut self) {
        self.block_max_tf = 0;
        self.block_max_weight = 0;
        self.block_min_doc_len = u32::MAX;
    }

    const fn total_len(&self) -> usize {
        self.skip_table.len() + self.blocks_packed.len() + self.positions.len() + self.offsets.len()
    }
}

fn to_u32(len: usize, what: &'static str) -> io::Result<u32> {
    u32::try_from(len).map_err(|_overflow| io::Error::new(io::ErrorKind::InvalidData, what))
}

fn stream_offset(buffer: &[u8]) -> io::Result<u32> {
    to_u32(buffer.len(), "one term's postings stream exceeds 4 GiB")
}
struct PositionWriter<W> {
    inner: W,
    pos: u64,
}
impl<W: Write> PositionWriter<W> {
    const fn new(inner: W) -> Self {
        Self { inner, pos: 0 }
    }

    fn into_inner(self) -> W {
        self.inner
    }
}
impl<W: Write> Write for PositionWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl<W: Write> Seek for PositionWriter<W> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match pos {
            SeekFrom::Current(0) => Ok(self.pos),
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PositionWriter only reports its position",
            )),
        }
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.pos)
    }
}
// Streams postings out while grouping terms into one FST per field.
// Terms MUST arrive in ascending (xpath, term)
struct FieldWriter<K> {
    fields: Vec<(XPathId, TermDict)>,
    current: Option<XPathId>,
    entries: Vec<(K, TermMeta)>,
    blocks: BlockWriter,
    term_count: u32,
}

impl<K: AsRef<[u8]>> FieldWriter<K> {
    fn new() -> Self {
        Self {
            fields: Vec::new(),
            current: None,
            entries: Vec::new(),
            blocks: BlockWriter::new(),
            term_count: 0,
        }
    }

    // Encodes one term's postings at the current position and records where they
    // landed, closing the previous field's FST when the xpath changes.
    fn push<W: Write + Seek>(
        &mut self,
        out: &mut W,
        xpath: XPathId,
        term: K,
        sources: &[MergeSource<'_>],
        deleted: &DeleteSet,
        doc_len: impl Fn(DocId) -> Option<u32>,
    ) -> io::Result<()> {
        self.blocks.write_term(sources, deleted, doc_len)?;
        // every doc deleted: the term is not written at all
        if self.blocks.doc_count == 0 {
            return Ok(());
        }

        if self.current != Some(xpath) {
            self.close_field()?;
            self.current = Some(xpath);
        }
        let postings_offset = out.stream_position()?;

        let blocks = &self.blocks;
        out.write_all(&blocks.skip_table)?;
        out.write_all(&blocks.blocks_packed)?;
        out.write_all(&blocks.positions)?;
        out.write_all(&blocks.offsets)?;

        self.entries.push((
            term,
            TermMeta {
                postings_offset,
                postings_len: to_u32(blocks.total_len(), "term postings exceed 4 GiB")?,
                doc_freq: blocks.doc_count,
                max_weight: blocks.max_weight,
                block_count: blocks.block_count,
                block_len: to_u32(blocks.blocks_packed.len(), "term postings exceed 4 GiB")?,
                positions_len: to_u32(blocks.positions.len(), "term postings exceed 4 GiB")?,
            },
        ));

        self.term_count += 1;
        Ok(())
    }

    // Builds the FST for the field we were accumulating, if any.
    fn close_field(&mut self) -> io::Result<()> {
        if let Some(xpath) = self.current.take() {
            self.fields
                .push((xpath, TermDict::build(self.entries.drain(..))?));
        }

        Ok(())
    }

    fn finish(mut self) -> io::Result<(Vec<(XPathId, TermDict)>, u32)> {
        self.close_field()?;
        Ok((self.fields, self.term_count))
    }
}

fn write_u8(out: &mut impl Write, value: u8) -> io::Result<()> {
    out.write_all(&[value])
}

// fn write_u16(out: &mut impl Write, value: u16) -> io::Result<()> {
//     out.write_all(&value.to_le_bytes())
// }

fn write_u32(out: &mut impl Write, value: u32) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn write_u64(out: &mut impl Write, value: u64) -> io::Result<()> {
    out.write_all(&value.to_le_bytes())
}

fn write_header(out: &mut impl Write) -> io::Result<()> {
    let header = SegmentHeader::current();
    out.write_all(&header.magic)?;
    write_u32(out, header.version)
}

fn write_footer(out: &mut impl Write, footer: &SegmentFooter) -> io::Result<()> {
    write_u64(out, footer.doc_lengths_offset)?;
    write_u64(out, footer.doc_lengths_len)?;
    write_u64(out, footer.dictionary_offset)?;
    write_u64(out, footer.dictionary_len)?;
    write_u64(out, footer.numeric_fields_offset)?;
    write_u64(out, footer.numeric_fields_len)?;
    write_u64(out, footer.text_fields_offset)?;
    write_u64(out, footer.text_fields_len)?;
    write_u32(out, footer.term_count)?;
    write_u64(out, footer.min_doc_id)?;
    write_u64(out, footer.max_doc_id)?;
    write_u64(out, footer.array_row_index_offset)?;
    write_u64(out, footer.array_row_index_len)?;
    write_u64(out, footer.bool_fields_offset)?;
    write_u64(out, footer.bool_fields_len)
}

fn write_dictionary(out: &mut impl Write, fields: &[(XPathId, TermDict)]) -> io::Result<()> {
    write_u32(out, to_u32(fields.len(), "field count exceeds u32")?)?;

    for (xpath, dict) in fields {
        write_u32(out, *xpath)?;
        write_u32(out, to_u32(dict.len(), "term count exeeds u32")?)?;

        let fst = dict.fst_bytes();
        write_u64(out, fst.len() as u64)?;
        out.write_all(fst)?;

        out.write_all(dict.metas())?;
    }

    Ok(())
}

/// Writes the numeric section and returns its file offset. The section starts on an 8-byte
/// boundary and every column in it stays on one, so the reader uses the columns in place.
fn write_numeric_fields(out: &mut (impl Write + Seek), fields: &NumericFields) -> io::Result<u64> {
    pad_to_eight_bytes(out)?;
    let section_offset = out.stream_position()?;

    write_u32(
        out,
        to_u32(fields.iter().count(), "numeric fields exceed u32")?,
    )?;
    write_u32(out, 0)?; // reserved: keeps the first header 8-byte aligned

    let mut buffer = Vec::with_capacity(COLUMN_CHUNK_WORDS * 8);
    for (xpath, field) in fields.iter() {
        let bkd = field.bkd();
        let slot_map = field.slot_map();

        let mut flags = 0u8;
        if bkd.slots().is_narrow() {
            flags |= NUMERIC_NARROW_SLOTS;
        }
        if field.doc_values().is_dense() {
            flags |= NUMERIC_DENSE;
        }

        // 48-byte header
        write_u32(out, xpath)?;
        write_u8(out, field.kind().to_byte())?;
        write_u8(out, flags)?;
        out.write_all(&[0; 2])?; // reserved
        write_u64(out, field.len() as u64)?;
        write_u64(out, slot_map.first_doc_id)?;
        write_u64(out, slot_map.doc_id_span)?;
        write_u64(out, slot_map.first_row_id)?;
        write_u64(out, slot_map.row_id_span)?;

        // value order
        write_column(out, bkd.values(), &mut buffer)?;
        match bkd.slots() {
            Slots::Narrow(slots) => write_column(out, slots.as_slice(), &mut buffer)?,
            Slots::Wide(slots) => write_column(out, slots.as_slice(), &mut buffer)?,
        }
        pad_to_eight_bytes(out)?; // after an odd number of u32 slots

        // slot order
        match field.doc_values() {
            DocValues::Dense {
                presence_bits,
                values_by_slot,
                ..
            } => {
                write_column(out, presence_bits.as_slice(), &mut buffer)?;
                write_column(out, values_by_slot.as_slice(), &mut buffer)?;
            }
            DocValues::Sparse {
                records,
                block_first_slots,
            } => {
                write_column(out, records.as_slice(), &mut buffer)?;
                write_column(out, block_first_slots.as_slice(), &mut buffer)?;
            }
        }
    }

    Ok(section_offset)
}
fn write_text_fields(out: &mut (impl Write + Seek), fields: &TextFields) -> io::Result<u64> {
    pad_to_eight_bytes(out)?;
    let section_offset = out.stream_position()?;
    write_u32(
        out,
        to_u32(fields.iter().count(), "text fields exceed u32")?,
    )?;
    write_u32(out, 0)?; // reserved

    let mut buffer = Vec::with_capacity(COLUMN_CHUNK_WORDS * 8);
    for (xpath, field) in fields.iter() {
        let slot_map = field.slot_map();
        let flags = if field.doc_values().is_dense() {
            TEXT_DENSE
        } else {
            0
        };

        write_u32(out, xpath)?;
        write_u8(out, flags)?;
        out.write_all(&[0; 3])?;
        write_u64(out, field.doc_values().len() as u64)?;
        write_u64(out, field.dictionary().len() as u64)?;
        write_u64(out, slot_map.first_doc_id)?;
        write_u64(out, slot_map.doc_id_span)?;
        write_u64(out, slot_map.first_row_id)?;
        write_u64(out, slot_map.row_id_span)?;

        let mut value_end = 0u64;
        let value_ends: Vec<u64> = field
            .dictionary()
            .iter()
            .map(|value| {
                value_end += value.len() as u64;
                value_end
            })
            .collect();
        write_column(out, &value_ends, &mut buffer)?;
        for value in field.dictionary() {
            out.write_all(value.as_bytes())?;
        }
        pad_to_eight_bytes(out)?;

        match field.doc_values() {
            DocValues::Dense {
                presence_bits,
                values_by_slot,
                ..
            } => {
                write_column(out, presence_bits.as_slice(), &mut buffer)?;
                write_column(out, values_by_slot.as_slice(), &mut buffer)?;
            }
            DocValues::Sparse {
                records,
                block_first_slots,
            } => {
                write_column(out, records.as_slice(), &mut buffer)?;
                write_column(out, block_first_slots.as_slice(), &mut buffer)?;
            }
        }
    }
    Ok(section_offset)
}
/// Words per `write_all` when writing a column: 64 KiB of u64s at a time.
const COLUMN_CHUNK_WORDS: usize = 8192;

fn write_column<T: Word>(
    out: &mut impl Write,
    column: &[T],
    buffer: &mut Vec<u8>,
) -> io::Result<()> {
    for chunk in column.chunks(COLUMN_CHUNK_WORDS) {
        buffer.clear();
        for &word in chunk {
            word.append_le_bytes(buffer);
        }
        out.write_all(buffer)?;
    }
    Ok(())
}

/// Zero bytes up to the next multiple of 8.
fn pad_to_eight_bytes(out: &mut (impl Write + Seek)) -> io::Result<()> {
    let position = out.stream_position()?;
    let padding = usize::try_from((8 - position % 8) % 8).unwrap_or_default();
    out.write_all([0; 8].get(..padding).unwrap_or_default())
}

fn write_bool_fields(
    out: &mut impl Write,
    fields: &BTreeMap<XPathId, BoolField>,
) -> io::Result<()> {
    write_u32(
        out,
        to_u32(fields.len(), "boolean fields count exceeds u32")?,
    )?;
    for (xpath, field) in fields {
        write_u32(out, *xpath)?;
        let mut buf = Vec::new();
        field.true_ids.serialize_into(&mut buf)?;
        write_u64(out, buf.len() as u64)?;
        out.write_all(&buf)?;
        buf.clear();
        field.false_ids.serialize_into(&mut buf)?;
        write_u64(out, buf.len() as u64)?;
        out.write_all(&buf)?;
    }
    Ok(())
}

#[timed(writing_files)]
pub fn write_segment(path: impl AsRef<Path>, segment: &ImmutableSegment) -> io::Result<()> {
    let path = path.as_ref();
    let tmp = tmp_path_for(path);
    let written = File::create(&tmp).and_then(|file| {
        let mut out = PositionWriter::new(BufWriter::with_capacity(1 << 20, file));
        write_segment_to(&mut out, segment)?;
        finish_file(out, &tmp, path)
    });
    if written.is_err() {
        drop(fs::remove_file(&tmp));
    }
    written
}

#[timed(writing_files)]
pub fn write_segment_to<W: Write + Seek>(
    out: &mut W,
    segment: &ImmutableSegment,
) -> io::Result<()> {
    write_header(out)?;

    let mut writer: FieldWriter<&str> = FieldWriter::new();

    let no_deletes = DeleteSet::default();
    let doc_lengths = segment.doc_lengths();
    for (key, postings) in segment.terms() {
        let xpath = key.xpath;
        writer.push(
            out,
            xpath,
            key.term.as_str(),
            &[MergeSource::Memory(postings)],
            &no_deletes,
            |doc| doc_lengths.get(&(doc, xpath)).copied(),
        )?;
    }

    let (fields, term_count) = writer.finish()?;

    let doc_lengths_offset = out.stream_position()?;
    write_doc_lengths(out, segment.doc_lengths())?;
    let doc_lengths_end = out.stream_position()?;

    let dictionary_offset = out.stream_position()?;
    write_dictionary(out, &fields)?;
    let dictionary_end = out.stream_position()?;

    let numeric_fields_offset = write_numeric_fields(out, segment.numeric_fields())?;
    let numeric_fields_end = out.stream_position()?;
    let doc_id_range = segment.doc_range().unwrap_or((0, 0));

    let text_fields_offset = write_text_fields(out, segment.text_fields())?;
    let text_fields_end = out.stream_position()?;

    let array_row_index_offset = out.stream_position()?;
    write_array_row_index(out, segment.array_row_index())?;
    let array_row_index_end = out.stream_position()?;

    let bool_fields_offset = out.stream_position()?;
    write_bool_fields(out, segment.bool_fields())?;
    let bool_fields_end = out.stream_position()?;

    let footer = SegmentFooter {
        doc_lengths_offset,
        doc_lengths_len: doc_lengths_end - doc_lengths_offset,
        dictionary_offset,
        dictionary_len: dictionary_end - dictionary_offset,
        numeric_fields_offset,
        numeric_fields_len: numeric_fields_end - numeric_fields_offset,
        text_fields_offset,
        text_fields_len: text_fields_end - text_fields_offset,
        array_row_index_offset,
        array_row_index_len: array_row_index_end - array_row_index_offset,
        bool_fields_offset,
        bool_fields_len: bool_fields_end - bool_fields_offset,
        term_count,
        min_doc_id: doc_id_range.0,
        max_doc_id: doc_id_range.1,
    };

    write_footer(out, &footer)?;
    let total_bytes = out.stream_position()?;
    core_timing::add_bytes("writing_files", "write_segment_to", file!(), total_bytes);

    Ok(())
}

#[timed(writing_files)]
fn write_doc_lengths(
    out: &mut impl Write,
    doc_lengths: &BTreeMap<(DocId, XPathId), u32>,
) -> io::Result<()> {
    write_u32(out, to_u32(doc_lengths.len(), "doc length exceeds u32")?)?;

    for (&(doc_id, xpath), &len) in doc_lengths {
        //maybe change to DocId
        write_u64(out, doc_id)?;
        write_u32(out, xpath)?;
        write_u32(out, len)?;
    }

    Ok(())
}

fn write_array_row_index(out: &mut impl Write, idx: &ArrayRowIndex) -> io::Result<()> {
    write_u64(out, idx.base().raw())?;
    write_u32(out, to_u32(idx.len(), "array row count exceeds u32")?)?;
    for (((&doc, &parent), &element), &array_xpath) in idx
        .row_to_doc()
        .iter()
        .zip(idx.parent_rows())
        .zip(idx.element_indices())
        .zip(idx.array_xpath())
    {
        write_u64(out, doc)?;
        write_u64(out, parent.raw())?;
        write_u32(out, element)?;
        write_u32(out, array_xpath)?;
    }
    Ok(())
}

#[timed(writing_files)]
pub(crate) fn write_merged_segment<'s, Term: AsRef<[u8]>>(
    path: impl AsRef<Path>,
    terms: impl Iterator<Item = (XPathId, Term, Vec<MergeSource<'s>>)>,
    deleted: &DeleteSet,
    doc_lengths: &BTreeMap<(DocId, XPathId), u32>,
    numeric_fields: &NumericFields,
    text_fields: &TextFields,
    array_row_index: &ArrayRowIndex,
    bool_fields: &BTreeMap<XPathId, BoolField>,
) -> io::Result<()> {
    let path = path.as_ref();
    let tmp = tmp_path_for(path);
    let written = File::create(&tmp).and_then(|file| {
        let mut out = PositionWriter::new(BufWriter::with_capacity(1 << 20, file));
        write_merged_segment_to(
            &mut out,
            terms,
            deleted,
            doc_lengths,
            numeric_fields,
            text_fields,
            array_row_index,
            bool_fields,
        )?;
        finish_file(out, &tmp, path)
    });
    if written.is_err() {
        drop(fs::remove_file(&tmp));
    }
    written
}
#[timed(writing_files)]
pub(crate) fn write_merged_segment_to<'s, Term: AsRef<[u8]>, W: Write + Seek>(
    out: &mut W,
    terms: impl Iterator<Item = (XPathId, Term, Vec<MergeSource<'s>>)>,
    deleted: &DeleteSet,
    doc_lengths: &BTreeMap<(DocId, XPathId), u32>,
    numeric_fields: &NumericFields,
    text_fields: &TextFields,
    array_row_index: &ArrayRowIndex,
    bool_fields: &BTreeMap<XPathId, BoolField>,
) -> io::Result<()> {
    write_header(out)?;

    let mut writer: FieldWriter<Term> = FieldWriter::new();
    let field_lengths = lengths_by_field(doc_lengths);
    for (xpath, term, sources) in terms {
        let lengths = field_lengths.get(&xpath);
        writer.push(out, xpath, term, &sources, deleted, |document| {
            lengths.and_then(|lengths| lengths.get(document))
        })?;
    }

    let (fields, term_count) = writer.finish()?;

    let doc_lengths_offset = out.stream_position()?;
    write_doc_lengths(out, doc_lengths)?;
    let doc_lengths_end = out.stream_position()?;

    let dictionary_offset = out.stream_position()?;
    write_dictionary(out, &fields)?;
    let dictionary_end = out.stream_position()?;

    let numeric_fields_offset = write_numeric_fields(out, numeric_fields)?;
    let numeric_fields_end = out.stream_position()?;

    let text_fields_offset = write_text_fields(out, text_fields)?;
    let text_fields_end = out.stream_position()?;

    let doc_id_range =
        compute_doc_id_range(doc_lengths, numeric_fields, text_fields).unwrap_or((0, 0));
    let array_row_index_offset = out.stream_position()?;
    write_array_row_index(out, array_row_index)?;
    let array_row_index_end = out.stream_position()?;

    let bool_fields_offset = out.stream_position()?;
    write_bool_fields(out, bool_fields)?;
    let bool_fields_end = out.stream_position()?;

    let footer = SegmentFooter {
        doc_lengths_offset,
        doc_lengths_len: doc_lengths_end - doc_lengths_offset,
        dictionary_offset,
        dictionary_len: dictionary_end - dictionary_offset,
        numeric_fields_offset,
        numeric_fields_len: numeric_fields_end - numeric_fields_offset,
        text_fields_offset,
        text_fields_len: text_fields_end - text_fields_offset,
        array_row_index_offset,
        array_row_index_len: array_row_index_end - array_row_index_offset,
        bool_fields_offset,
        bool_fields_len: bool_fields_end - bool_fields_offset,
        term_count,
        min_doc_id: doc_id_range.0,
        max_doc_id: doc_id_range.1,
    };

    write_footer(out, &footer)
}

fn finish_file(out: PositionWriter<BufWriter<File>>, tmp: &Path, path: &Path) -> io::Result<()> {
    let file = out
        .into_inner()
        .into_inner()
        .map_err(io::IntoInnerError::into_error)?;
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, path)?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    File::open(dir)?.sync_all()
}

/// True when every source is a list in memory and each one starts after the previous one ends.
fn memory_lists_in_order(sources: &[MergeSource<'_>]) -> bool {
    let mut previous_last: Option<DocId> = None;
    for source in sources {
        let MergeSource::Memory(list) = source else {
            return false;
        };
        let (Some(first), Some(last)) = (list.items().first(), list.items().last()) else {
            continue;
        };
        if previous_last.is_some_and(|previous| previous >= first.doc_id) {
            return false;
        }
        previous_last = Some(last.doc_id);
    }
    true
}
/// Document lengths of one field, found by position instead of a tree search.
enum FieldLengths {
    /// One slot per id from `first_id`; 0 where the document does not have the field.
    Dense { first_id: DocId, lengths: Vec<u32> },
    /// Ids with large gaps between them, ascending.
    Sparse(Vec<(DocId, u32)>),
}

/// Up to this many slots per stored length, the array is used even though some stay empty.
const MAX_SLOTS_PER_LENGTH: u64 = 8;

impl FieldLengths {
    /// `entries` ascend by id.
    fn build(entries: Vec<(DocId, u32)>) -> Self {
        let (Some(&(first_id, _)), Some(&(last_id, _))) = (entries.first(), entries.last()) else {
            return Self::Sparse(entries);
        };
        let last_slot = last_id - first_id;
        if last_slot >= (entries.len() as u64).saturating_mul(MAX_SLOTS_PER_LENGTH) {
            return Self::Sparse(entries);
        }
        let Ok(last_slot) = usize::try_from(last_slot) else {
            return Self::Sparse(entries);
        };
        let mut lengths = vec![0; last_slot + 1];
        for (id, length) in entries {
            if let Ok(slot) = usize::try_from(id - first_id)
                && let Some(stored) = lengths.get_mut(slot)
            {
                *stored = length;
            }
        }
        Self::Dense { first_id, lengths }
    }

    fn get(&self, id: DocId) -> Option<u32> {
        match self {
            Self::Dense { first_id, lengths } => {
                let slot = usize::try_from(id.checked_sub(*first_id)?).ok()?;
                lengths.get(slot).copied()
            }
            Self::Sparse(entries) => {
                let position = entries
                    .binary_search_by_key(&id, |&(entry_id, _)| entry_id)
                    .ok()?;
                entries.get(position).map(|&(_, length)| length)
            }
        }
    }
}

fn lengths_by_field(
    doc_lengths: &BTreeMap<(DocId, XPathId), u32>,
) -> BTreeMap<XPathId, FieldLengths> {
    let mut entries_by_field: BTreeMap<XPathId, Vec<(DocId, u32)>> = BTreeMap::new();
    for (&(id, xpath), &length) in doc_lengths {
        entries_by_field
            .entry(xpath)
            .or_default()
            .push((id, length));
    }
    entries_by_field
        .into_iter()
        .map(|(xpath, entries)| (xpath, FieldLengths::build(entries)))
        .collect()
}
