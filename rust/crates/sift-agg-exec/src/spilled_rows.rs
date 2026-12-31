//! Rows that wait in temporary files until their groups have room, and the batches they come back in.

use sift_abi::agg::{
    SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64,
    SVEC_NUM256, SVEC_STRVIEW,
};
use sift_abi::bytes::{ByteReader, LeScalar};
use sift_abi::hash::{SIFT_FIB64, fmix64};
use sift_host::SiftError;

const VALID: u8 = 1;
const NAN: u8 = 2;
const TAG_SHIFT: u8 = 2;
const WORD: usize = 8;
const INLINE_TEXT: usize = 12;
/// Readers of a vector may load this many bytes after its last value.
const PADDING: usize = 64;
const MAX_FILES: u64 = 32;
const BLOCK: u64 = 8192;
const MAX_LEVEL: u32 = 6;

/// What the values of a column are. A row that has another kind than the row before starts a new batch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColumnKind {
    pub vtype: u32,
    pub scale: i16,
    pub typid: u32,
    pub typlen: i16,
    pub typbyval: bool,
}

impl ColumnKind {
    /// Bytes of one value in a vector.
    pub const fn width(self) -> usize {
        match self.vtype {
            SVEC_BOOL => 1,
            SVEC_I32 | SVEC_DICT32 => 4,
            SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM => 8,
            SVEC_NUM256 => 32,
            _ => 16,
        }
    }

    const fn has_length(self) -> bool {
        matches!(self.vtype, SVEC_STRVIEW | SVEC_DATUM)
    }
}

/// A value of a spilled row. A `numeric` that is NaN may have no value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cell<'a> {
    pub kind: ColumnKind,
    pub value: Option<&'a [u8]>,
    pub nan: bool,
}

/// Writes one row: the grouping set and a cell for each column.
#[derive(Debug, Default)]
pub struct RowWriter(Vec<u8>);

impl RowWriter {
    pub fn start(&mut self, set: u16) {
        self.0.clear();
        self.0.extend_from_slice(&set.to_le_bytes());
    }

    /// Adds the next column. `None` is a column that the batch does not have.
    pub fn put(&mut self, cell: Option<Cell<'_>>) -> Result<(), SiftError> {
        let Some(Cell { kind, value, nan }) = cell else {
            self.0.push(0);
            return Ok(());
        };
        let room = value.map_or(0, <[u8]>::len) + 2 * size_of::<ColumnKind>();
        self.0.try_reserve(room).map_err(|_| no_memory())?;
        let flags = u8::from(value.is_some()) * VALID | u8::from(nan) * NAN;
        self.0.push((kind.vtype as u8 + 1) << TAG_SHIFT | flags);
        self.0.extend_from_slice(&kind.scale.to_le_bytes());
        if kind.vtype == SVEC_DATUM {
            self.0.extend_from_slice(&kind.typid.to_le_bytes());
            self.0.extend_from_slice(&kind.typlen.to_le_bytes());
            self.0.push(u8::from(kind.typbyval));
        }
        if let Some(value) = value {
            if kind.has_length() {
                self.0.extend_from_slice(&length(value.len())?);
            }
            self.0.extend_from_slice(value);
        }
        Ok(())
    }

    pub fn finish(&self) -> Result<&[u8], SiftError> {
        length(self.0.len()).map(|_| self.0.as_slice())
    }
}

fn length(len: usize) -> Result<[u8; 4], SiftError> {
    u32::try_from(len).map(u32::to_le_bytes).map_err(|_| too_large(len))
}

fn too_large(len: usize) -> SiftError {
    SiftError::limit(
        format!("a spilled row of {len} bytes is over 4 GB"),
        "Use shorter or fewer key and value columns.",
    )
}

fn no_memory() -> SiftError {
    SiftError::oom("a spilled row does not fit the memory", "Free memory on the server.")
}

fn damaged() -> SiftError {
    SiftError::invariant("a spilled row ends too early")
}

/// Reads a row that [`RowWriter`] wrote.
#[derive(Clone, Copy, Debug)]
pub struct RowReader<'a> {
    pub set: u16,
    cells: ByteReader<'a>,
}

impl<'a> RowReader<'a> {
    pub fn new(row: &'a [u8]) -> Result<Self, SiftError> {
        let mut cells = ByteReader::new(row);
        Ok(Self { set: next(&mut cells)?, cells })
    }

    /// The next column, in the order in which they were written.
    pub fn cell(&mut self) -> Result<Option<Cell<'a>>, SiftError> {
        let from = &mut self.cells;
        let head: u8 = next(from)?;
        let Some(vtype) = (head >> TAG_SHIFT).checked_sub(1) else { return Ok(None) };
        let mut kind = ColumnKind { vtype: u32::from(vtype), scale: next(from)?, ..ColumnKind::default() };
        if kind.vtype == SVEC_DATUM {
            (kind.typid, kind.typlen) = (next(from)?, next(from)?);
            kind.typbyval = next::<u8>(from)? != 0;
        }
        let value = if head & VALID != 0 {
            let len = if kind.has_length() { next::<u32>(from)? as usize } else { kind.width() };
            Some(from.take(len).ok_or_else(damaged)?)
        } else {
            None
        };
        Ok(Some(Cell { kind, value, nan: head & NAN != 0 }))
    }
}

fn next<T: LeScalar>(from: &mut ByteReader<'_>) -> Result<T, SiftError> {
    T::read_from(from).ok_or_else(damaged)
}

/// The values of one column of a [`RowBatch`], in the layout of a vector.
#[derive(Debug, Default)]
pub struct BatchColumn {
    kind: Option<ColumnKind>,
    words: Vec<u64>,
    long: Vec<u64>,
    valid: [u64; SIFT_VEC_WORDS],
    nan: [u64; SIFT_VEC_WORDS],
    has_nulls: bool,
    has_nans: bool,
    /// Where the long part of the last value starts.
    last_long: usize,
}

/// A finished column. Values that do not fit in the vector lie in `long`.
#[derive(Debug)]
pub struct ColumnValues<'a> {
    pub kind: ColumnKind,
    pub words: &'a mut [u64],
    pub valid: Option<&'a mut [u64; SIFT_VEC_WORDS]>,
    pub nan: Option<&'a [u64; SIFT_VEC_WORDS]>,
}

impl BatchColumn {
    fn start(&mut self, kind: Option<ColumnKind>) {
        self.words.clear();
        self.words.reserve(kind.map_or(0, vector_words));
        self.long.clear();
        (self.valid, self.nan) = ([0; SIFT_VEC_WORDS], [0; SIFT_VEC_WORDS]);
        (self.kind, self.has_nulls, self.has_nans) = (kind, false, false);
    }

    fn push(&mut self, row: usize, cell: &Cell<'_>) -> Result<(), SiftError> {
        let (word, bit) = (row / 64, 1 << (row % 64));
        self.last_long = self.long.len();
        if cell.nan {
            self.nan[word] |= bit;
            self.has_nans = true;
        }
        let Some(value) = cell.value else {
            self.has_nulls = true;
            self.push_value(row, cell.kind.width(), &[]);
            return Ok(());
        };
        self.valid[word] |= bit;
        match cell.kind.vtype {
            SVEC_STRVIEW => {
                let start = u64::from(value.len() as u32) | word_of(&value[..value.len().min(4)]) << 32;
                let rest = if value.len() <= INLINE_TEXT {
                    word_of(value.get(4..).unwrap_or_default())
                } else {
                    self.push_long(value)?
                };
                self.words.extend_from_slice(&[start, rest]);
            }
            SVEC_DATUM if !cell.kind.typbyval => {
                let at = self.push_long(value)?;
                self.words.push(at);
            }
            _ => self.push_value(row, cell.kind.width(), value),
        }
        Ok(())
    }

    /// Takes back what `push` added for `row`.
    fn pop(&mut self, row: usize) {
        let Some(kind) = self.kind else { return };
        let (word, bit, end) = (row / 64, 1 << (row % 64), row * kind.width());
        self.valid[word] &= !bit;
        self.nan[word] &= !bit;
        self.long.truncate(self.last_long);
        self.words.truncate(end.div_ceil(WORD));
        if end % WORD != 0 {
            self.words[end / WORD] &= (1 << (end % WORD * 8)) - 1;
        }
    }

    /// Adds a value of `width` bytes. The bytes that `value` lacks are zero.
    fn push_value(&mut self, row: usize, width: usize, value: &[u8]) {
        if width < WORD {
            let at = row % (WORD / width);
            if at == 0 {
                self.words.push(0);
            }
            if let Some(word) = self.words.last_mut() {
                *word |= word_of(value) << (at * width * 8);
            }
        } else {
            let mut parts = value.chunks(WORD);
            self.words.extend((0..width / WORD).map(|_| parts.next().map_or(0, word_of)));
        }
    }

    /// Keeps a value outside of the vector, aligned to a word. Returns where it starts.
    fn push_long(&mut self, value: &[u8]) -> Result<u64, SiftError> {
        let at = self.long.len() * WORD;
        self.long.try_reserve(value.len().div_ceil(WORD)).map_err(|_| no_memory())?;
        self.long.extend(value.chunks(WORD).map(word_of));
        Ok(at as u64)
    }

    /// Ends the column of `rows` rows and turns the places of long values into addresses. `None` is a column that
    /// the rows do not have.
    pub fn finish(&mut self, rows: usize, address: impl FnOnce(&[u64]) -> u64) -> Option<ColumnValues<'_>> {
        let kind = self.kind?;
        self.words.resize(vector_words(kind), 0);
        let base = address(&self.long);
        let valid = &self.valid;
        let is_valid = |row: usize| valid[row / 64] >> (row % 64) & 1 != 0;
        if kind.vtype == SVEC_STRVIEW {
            let views = self.words.chunks_exact_mut(2).take(rows);
            views.filter(|view| view[0] as u32 as usize > INLINE_TEXT).for_each(|view| view[1] += base);
        } else if kind.vtype == SVEC_DATUM && !kind.typbyval {
            let values = self.words.iter_mut().take(rows).enumerate();
            values.filter(|(row, _)| is_valid(*row)).for_each(|(_, value)| *value += base);
        }
        Some(ColumnValues {
            kind,
            words: &mut self.words,
            valid: self.has_nulls.then_some(&mut self.valid),
            nan: self.has_nans.then_some(&self.nan),
        })
    }
}

/// The words of a full vector, with what readers may load after it.
const fn vector_words(kind: ColumnKind) -> usize {
    (SIFT_VEC_LEN * kind.width() + PADDING) / WORD
}

fn word_of(bytes: &[u8]) -> u64 {
    sift_abi::bytes::word_at_le(bytes)
}

/// Rows of one grouping set whose columns have the same kinds.
#[derive(Debug, Default)]
pub struct RowBatch {
    set: u16,
    rows: usize,
    bytes: usize,
    max_bytes: usize,
    columns: Vec<BatchColumn>,
}

impl RowBatch {
    pub fn new(columns: usize, budget: Option<u64>) -> Self {
        let max_bytes = budget.map_or(u64::MAX, |budget| budget / 4).clamp(16 * 1024, 256 * 1024) as usize;
        let columns = core::iter::repeat_with(BatchColumn::default).take(columns).collect();
        Self { set: 0, rows: 0, bytes: 0, max_bytes, columns }
    }

    pub const fn set(&self) -> u16 {
        self.set
    }

    pub const fn rows(&self) -> usize {
        self.rows
    }

    pub fn columns(&mut self) -> &mut [BatchColumn] {
        &mut self.columns
    }

    /// Adds a row. False when the rows so far have to be used first.
    pub fn push(&mut self, row: &[u8]) -> Result<bool, SiftError> {
        let mut cells = RowReader::new(row)?;
        let full = self.rows == SIFT_VEC_LEN || self.bytes + row.len() > self.max_bytes;
        if self.rows > 0 && (full || self.set != cells.set) {
            return Ok(false);
        }
        for at in 0..self.columns.len() {
            let (cell, column) = (cells.cell()?, &mut self.columns[at]);
            let kind = cell.map(|cell| cell.kind);
            if self.rows == 0 {
                column.start(kind);
            } else if column.kind != kind {
                self.columns[..at].iter_mut().for_each(|column| column.pop(self.rows));
                return Ok(false);
            }
            if let Some(cell) = cell {
                column.push(self.rows, &cell)?;
            }
        }
        (self.set, self.rows, self.bytes) = (cells.set, self.rows + 1, self.bytes + row.len());
        Ok(true)
    }

    pub const fn clear(&mut self) {
        (self.rows, self.bytes) = (0, 0);
    }
}

/// How rows are spread over files. The rows of a group always go to the same file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Spread {
    pub files: u32,
    /// Bytes that are collected for a file before they are written.
    pub buffer: usize,
}

impl Default for Spread {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Spread {
    pub fn new(budget: Option<u64>) -> Self {
        let buffer = |budget: u64| (budget / (4 * MAX_FILES)).clamp(1024, 32 * 1024);
        let files = budget.map_or(MAX_FILES, |budget| (budget / 2 / (buffer(budget) + BLOCK)).clamp(2, MAX_FILES));
        Self { files: 1 << files.ilog2(), buffer: buffer(budget.unwrap_or(u64::MAX)) as usize }
    }

    /// The file for a key. Rows that are spread again at the next level come apart.
    pub const fn file(self, hash: u64, level: u32) -> u32 {
        let mixed = fmix64(hash.wrapping_add((level as u64).wrapping_mul(SIFT_FIB64)));
        (mixed >> 32) as u32 & (self.files - 1)
    }
}

/// True for a file whose rows have to be sorted by key, because spreading them again would not split them.
pub const fn must_sort(level: u32, rows: u64, rows_before: u64) -> bool {
    level >= MAX_LEVEL || rows >= rows_before - rows_before / 4
}
