use sift_abi::bytes::{push_u32_le, push_u64_le};
use sift_host::SiftError;
use sift_page::ByteSink;

use super::documents::{Superblock, pad4};
use super::input::Input;
use super::workspace::{Spool, Workspace, read_all};
use crate::SIFT_SB_SHIFT;
use crate::abi_consts::{SIFT_ATTR_MAXCOLS, SIFT_MAX_OFFSET};
use crate::seg_abi_consts::{SIFT_ATTR_MAXWIDTH, SIFT_ATTR_NOROWS, SIFT_ATTR_NOUNK, SIFT_ATTR_RAW, SIFT_ATTR_ZONES};
use crate::segment::attributes::{AttributeLayout, AttributeState};
use crate::segment::batch::DocBatch;
use crate::segment::masks::{OffsetMask, bits_of};

const ENTRY: usize = 40;
const VALUE: usize = 9;
const BUFFER: usize = 8192;

/// The columns beside the documents: a record for each column and superblock, and a directory of them.
#[derive(Debug)]
pub(super) struct Attributes<S> {
    layout: AttributeLayout,
    columns: Vec<Column<S>>,
    directory: S,
    memory: usize,
}

#[derive(Debug)]
struct Column<S> {
    records: S,
    values: Option<Values<S>>,
}

/// The values of the current superblock. Their range is known only at its end.
#[derive(Debug)]
struct Values<S> {
    rows: S,
    buffer: Vec<u8>,
    count: u32,
    low: i64,
    high: i64,
    unknown: bool,
}

impl<S: Spool> Values<S> {
    fn new<W: Workspace<Spool = S>>(memory: usize, work: &W) -> Result<Self, SiftError> {
        let rows = work.spool(memory)?;
        Ok(Self { rows, buffer: Vec::new(), count: 0, low: i64::MAX, high: i64::MIN, unknown: false })
    }

    fn push(&mut self, value: i64, state: AttributeState) -> Result<(), SiftError> {
        match state {
            AttributeState::Value => (self.low, self.high) = (self.low.min(value), self.high.max(value)),
            AttributeState::Null => {}
            AttributeState::Unknown => self.unknown = true,
        }
        self.buffer.extend_from_slice(&value.to_le_bytes());
        self.buffer.push(state as u8);
        self.count += 1;
        if self.buffer.len() >= BUFFER { self.flush() } else { Ok(()) }
    }

    fn write_rows(mut self, records: &mut S, header: &RecordHeader, block: &Superblock) -> Result<(), SiftError> {
        self.flush()?;
        if self.count != block.documents {
            return Err(SiftError::invariant("sift: stored columns that do not have a value for each document"));
        }
        let mut input = Input::new(read_all(&self.rows)?, BUFFER);
        let mut row = Vec::new();
        for ((_, mask), rows) in block.pages().zip(block.row_lengths()) {
            row.clear();
            row.resize(header.row_bytes(rows), 0);
            for at in rows_of(mask) {
                let mut value = [0; VALUE - 1];
                input.exact(&mut value)?;
                header.put(&mut row, rows, at, value, input.byte()?);
            }
            records.write(&row)?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        self.rows.write(&self.buffer)?;
        self.buffer.clear();
        Ok(())
    }
}

/// How the values of a record are stored: as a distance to the lowest, or as they are when the distances are too wide.
#[derive(Copy, Clone, Debug, Default)]
struct RecordHeader {
    base: i64,
    /// The code of an unknown value. For values stored as they are, the highest.
    unknown: u64,
    width: u8,
    flags: u8,
}

impl RecordHeader {
    fn of<S>(values: &Values<S>) -> Self {
        let flags = if values.unknown { 0 } else { SIFT_ATTR_NOUNK };
        if values.low > values.high {
            return Self { base: 0, unknown: 1, width: 1, flags };
        }
        let span = values.high.abs_diff(values.low);
        if span >= (1 << SIFT_ATTR_MAXWIDTH) - 2 {
            return Self { base: values.low, unknown: values.high as u64, width: SIFT_ATTR_RAW, flags };
        }
        let unknown = span + 2;
        Self { base: values.low, unknown, width: (u64::BITS - unknown.leading_zeros()) as u8, flags }
    }

    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(ENTRY);
        push_u64_le(&mut bytes, self.base as u64);
        push_u64_le(&mut bytes, self.unknown);
        push_u32_le(&mut bytes, 0);
        bytes.extend_from_slice(&[self.width, self.flags, 0, 0]);
        bytes
    }

    const fn row_bytes(&self, rows: usize) -> usize {
        (rows * self.width as usize).div_ceil(8) + if self.width == SIFT_ATTR_RAW { rows } else { 0 }
    }

    /// Puts the value of row `at` into its place among `rows`.
    fn put(&self, row: &mut [u8], rows: usize, at: usize, value: [u8; VALUE - 1], state: u8) {
        if self.width == SIFT_ATTR_RAW {
            if state == AttributeState::Value as u8 {
                row[at * 8..][..8].copy_from_slice(&value);
            }
            row[rows * 8 + at] = state;
            return;
        }
        let code = match state {
            0 => i64::from_le_bytes(value).abs_diff(self.base) + 1,
            1 => 0,
            _ => self.unknown,
        };
        let bit = at * usize::from(self.width);
        let bytes = (code << (bit % 8)).to_le_bytes();
        row[bit / 8..].iter_mut().zip(bytes).for_each(|(to, from)| *to |= from);
    }
}

impl<S: Spool> Attributes<S> {
    pub(super) fn new<W: Workspace<Spool = S>>(
        layout: AttributeLayout,
        memory: usize,
        work: &W,
    ) -> Result<Self, SiftError> {
        let memory = memory / (2 * layout.columns() + 1);
        let column = |number| {
            let values = if layout.is_integer(number) { Some(Values::new(memory, work)?) } else { None };
            Ok(Column { records: work.spool(memory)?, values })
        };
        let columns = (0..layout.columns()).map(column).collect::<Result<_, SiftError>>()?;
        Ok(Self { layout, columns, directory: work.spool(memory)?, memory })
    }

    /// Adds the values that came with document `at` of the batch.
    pub(super) fn add(&mut self, docs: &DocBatch<'_>, at: usize) -> Result<(), SiftError> {
        let Some(attributes) = docs.attributes else {
            return Ok(());
        };
        let count = self.columns.len();
        for (number, column) in self.columns.iter_mut().enumerate() {
            if let Some(values) = &mut column.values {
                let null = attributes.nulls[at] >> number & 1 != 0;
                let state = if null { AttributeState::Null } else { AttributeState::Value };
                values.push(attributes.values[at * count + number], state)?;
            }
        }
        Ok(())
    }

    /// Reads the values of the superblock from the table when they did not come with its documents.
    fn read<W: Workspace<Spool = S>>(&mut self, block: &Superblock, work: &W) -> Result<(), SiftError> {
        let count = self.columns.len();
        let mut offsets = Vec::with_capacity(SIFT_MAX_OFFSET);
        let mut found = Vec::with_capacity(count * SIFT_MAX_OFFSET);
        let mut states = Vec::with_capacity(count * SIFT_MAX_OFFSET);
        for (page, rows) in block.pages() {
            offsets.clear();
            offsets.extend(rows_of(rows).map(|row| row as u16 + 1));
            found.clear();
            found.resize(offsets.len() * count, 0);
            states.clear();
            states.resize(offsets.len() * count, AttributeState::Unknown);
            work.read_attributes((block.number << SIFT_SB_SHIFT) + page as u32, &offsets, &mut found, &mut states)?;
            let of_columns = found.chunks_exact(offsets.len()).zip(states.chunks_exact(offsets.len()));
            for (column, (found, states)) in self.columns.iter_mut().zip(of_columns) {
                if let Some(values) = &mut column.values {
                    found.iter().zip(states).try_for_each(|(&value, &state)| values.push(value, state))?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn end_superblock<W: Workspace<Spool = S>>(
        &mut self,
        block: &Superblock,
        work: &W,
    ) -> Result<(), SiftError> {
        if self.columns.iter().filter_map(|column| column.values.as_ref()).any(|values| values.count == 0) {
            self.read(block, work)?;
        }
        for column in &mut self.columns {
            let start = column.records.tell();
            let mut header = RecordHeader { flags: SIFT_ATTR_NOROWS, ..RecordHeader::default() };
            if let Some(values) = column.values.take() {
                header = RecordHeader::of(&values);
                column.records.write(&header.encode())?;
                values.write_rows(&mut column.records, &header, block)?;
                column.values = Some(Values::new(self.memory, work)?);
            } else {
                column.records.write(&header.encode())?;
            }
            let len = (column.records.tell() - start) as u32;
            pad4(&mut column.records)?;
            let mut entry = Vec::with_capacity(ENTRY);
            push_u64_le(&mut entry, start);
            push_u32_le(&mut entry, len);
            push_u32_le(&mut entry, 0);
            entry.extend_from_slice(&header.encode());
            self.directory.write(&entry)?;
        }
        Ok(())
    }

    /// Writes the records. Returns where those of each column start.
    pub(super) fn write_records<B: ByteSink>(&self, sink: &mut B) -> Result<[u64; SIFT_ATTR_MAXCOLS], SiftError> {
        let mut starts = [0; SIFT_ATTR_MAXCOLS];
        for (start, column) in starts.iter_mut().zip(&self.columns) {
            *start = sink.tell();
            sink.append(&mut read_all(&column.records)?)?;
        }
        Ok(starts)
    }

    pub(super) fn write_directory<B: ByteSink>(
        &self,
        starts: &[u64; SIFT_ATTR_MAXCOLS],
        sink: &mut B,
    ) -> Result<(), SiftError> {
        copy_refs::<ENTRY, _, _>(&self.directory, starts[..self.columns.len()].iter().copied().cycle(), sink)
    }

    pub(super) const fn flags(&self) -> u32 {
        self.layout.columns() as u32 | SIFT_ATTR_ZONES
    }
}

fn rows_of(mask: &OffsetMask) -> impl Iterator<Item = usize> {
    mask.iter().enumerate().flat_map(|(at, &word)| bits_of(word).map(move |bit| at * 64 + bit))
}

/// Copies entries that begin with an offset, each moved by the next of `starts`.
pub(super) fn copy_refs<const N: usize, S: Spool, B: ByteSink>(
    entries: &S,
    mut starts: impl Iterator<Item = u64>,
    sink: &mut B,
) -> Result<(), SiftError> {
    let mut entries = Input::new(read_all(entries)?, BUFFER);
    while !entries.is_empty() {
        let mut entry = [0; N];
        entries.exact(&mut entry)?;
        let offset = sift_abi::bytes::u64_at(&entry, 0) + starts.next().unwrap_or(0);
        entry[..8].copy_from_slice(&offset.to_le_bytes());
        sink.write(&entry)?;
    }
    Ok(())
}
