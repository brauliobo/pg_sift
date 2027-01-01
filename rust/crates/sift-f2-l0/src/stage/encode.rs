use core::iter::successors;
use core::ops::Range;

use sift_abi::{SiftStatus, bytes::put_u32_at};
use sift_alloc::{Budget, BudgetVec, Full};
use sift_codec::{CcAlg, colz_bound};
use sift_host::{Host, SiftError};

use super::{
    ALL_FROZEN, ChunkHead, DEL_BYTES, RowDel, SLICE_HEAD, STAGE_CHUNK_BYTES, STAGE_CHUNK_HEAD, STAGE_CHUNK_ROWS,
    SliceHead, WIDE, WIDTHS, col,
};
use crate::rows::{Column, Rows, Values};
use crate::wire::{FROZEN_XID, SIFT_BOUND_BYTES};

/// Shorter chunks are not compressed.
const COMPRESS_MIN: usize = 64;
const ZSTD_LEVEL: i32 = 1;

/// Which rows to write, and in what order.
pub trait Take {
    fn count(&self) -> usize;
    fn rows(&self) -> impl Iterator<Item = usize> + Clone + '_;
    fn part(&self, span: Range<usize>) -> Self;
    /// The elements of these rows in a group whose rows start at `starts`.
    fn elems<'a>(&'a self, starts: &'a [u32]) -> impl Iterator<Item = usize> + Clone + 'a {
        self.rows().flat_map(|row| starts[row] as usize..starts[row + 1] as usize)
    }
}

impl Take for Range<usize> {
    fn count(&self) -> usize {
        self.len()
    }
    fn rows(&self) -> impl Iterator<Item = usize> + Clone + '_ {
        self.clone()
    }
    fn part(&self, span: Range<usize>) -> Self {
        self.start + span.start..self.start + span.end
    }
    fn elems<'a>(&'a self, starts: &'a [u32]) -> impl Iterator<Item = usize> + Clone + 'a {
        starts[self.start] as usize..starts[self.end] as usize
    }
}

impl Take for &[i32] {
    fn count(&self) -> usize {
        self.len()
    }
    fn rows(&self) -> impl Iterator<Item = usize> + Clone + '_ {
        self.iter().map(|&row| row as usize)
    }
    fn part(&self, span: Range<usize>) -> Self {
        &self[span]
    }
}

/// The head of a slice whose chunks follow one by one until an empty one.
pub fn slice_head() -> [u8; SLICE_HEAD] {
    SliceHead::default().bytes()
}

/// Writes slices and chunks of rows.
#[derive(Debug)]
pub struct Encoder {
    raw: BudgetVec<u8>,
    packed: BudgetVec<u8>,
    chunks: usize,
}

impl Encoder {
    pub fn new(budget: &Budget) -> Result<Self, Full> {
        Ok(Self { raw: BudgetVec::new(budget)?, packed: BudgetVec::new(budget)?, chunks: 0 })
    }

    /// How many chunks it has written.
    pub const fn chunks(&self) -> usize {
        self.chunks
    }

    /// Appends the columns `cols` of the rows `take` to `to` as a slice, and returns the bytes they take unpacked.
    /// `dels` names rows by their place in `take`, in order.
    pub fn slice(
        &mut self,
        host: &impl Host,
        (rows, cols): (&Rows, &[usize]),
        take: &impl Take,
        dels: &[RowDel],
        to: &mut BudgetVec<u8>,
    ) -> Result<usize, SiftError> {
        let (head, count) = (to.len(), take.count());
        to.resize(head + SLICE_HEAD, 0)?;
        let (mut start, mut chunks, mut raw, mut rest) = (0, 0, 0, dels);
        let fixed = SIFT_BOUND_BYTES + 16 + cols.len() * 10;
        let top = cols.iter().filter(|&&col| rows.layout().parent(col).is_none()).map(|&col| rows.column(col));
        let variable: Vec<_> =
            top.filter(|col| matches!(col.values(), Values::Text(_)) || !col.payloads().is_empty()).collect();
        let end_of = |start: usize| (start < count).then(|| chunk_end(rows, fixed, &variable, take, start));
        for end in successors(end_of(0), |&end| end_of(end)) {
            let (own, later) = rest.split_at(rest.partition_point(|del| (del.row as usize) < end));
            raw += self.chunk(host, (rows, cols), (&take.part(start..end), start), own, to)?;
            (start, rest, chunks) = (end, later, chunks + 1);
        }
        let bytes = SliceHead { chunks, rows: count as u32, dels: dels.len() as u32 }.bytes();
        to[head..head + SLICE_HEAD].copy_from_slice(&bytes);
        Ok(raw)
    }

    /// Appends the rows `take` as one chunk, which starts at row `first` of those that `dels` counts.
    pub fn chunk(
        &mut self,
        host: &impl Host,
        (rows, cols): (&Rows, &[usize]),
        (take, first): (&impl Take, usize),
        dels: &[RowDel],
        to: &mut BudgetVec<u8>,
    ) -> Result<usize, SiftError> {
        self.raw.clear();
        put_rows(&mut self.raw, rows, cols, take)?;
        put_dels(&mut self.raw, dels, first as u32)?;
        let raw = self.raw.len();
        let size = u32::try_from(raw).map_err(|_| Full { needed: raw, free: u32::MAX as usize })?;
        let mut head =
            ChunkHead { packed: size, raw: size, rows: take.count() as u32, dels: dels.len() as u32, alg: 0 };
        let start = to.len();
        to.resize(start + STAGE_CHUNK_HEAD, 0)?;
        for alg in [CcAlg::Lz4, CcAlg::Zstd] {
            if raw < COMPRESS_MIN || (alg == CcAlg::Zstd && head.packed as usize <= raw / 4) {
                break;
            }
            let packed = self.compress(host, alg)?;
            if packed > 0 && packed * 20 < head.packed as usize * 19 {
                (head.alg, head.packed) = (alg as u8, packed as u32);
                to.truncate(start + STAGE_CHUNK_HEAD);
                to.extend_from_slice(&self.packed[..packed])?;
            }
        }
        if head.alg == 0 {
            to.extend_from_slice(&self.raw)?;
        }
        to[start..start + STAGE_CHUNK_HEAD].copy_from_slice(&head.bytes());
        self.chunks += 1;
        Ok(raw)
    }

    /// Ends a slice whose chunks were appended one by one.
    pub fn end(&self, to: &mut BudgetVec<u8>) -> Result<(), Full> {
        to.extend_from_slice(&ChunkHead::default().bytes())
    }

    /// The bytes that `alg` packs the chunk into, or 0 when this server cannot use it.
    fn compress(&mut self, host: &impl Host, alg: CcAlg) -> Result<usize, SiftError> {
        let bound = colz_bound(alg, self.raw.len());
        if self.packed.len() < bound {
            self.packed.resize(bound, 0)?;
        }
        let packed = match alg {
            CcAlg::Lz4 => host.lz4_compress(&self.raw, &mut self.packed),
            _ => host.zstd_compress(&self.raw, ZSTD_LEVEL, &mut self.packed),
        };
        packed.or_else(|error| if error.status() == SiftStatus::ErrUnsupported { Ok(0) } else { Err(error) })
    }
}

/// The end of the chunk that starts at row `start` of `take`.
fn chunk_end(rows: &Rows, fixed: usize, variable: &[&Column], take: &impl Take, start: usize) -> usize {
    let limit = take.count().min(start + STAGE_CHUNK_ROWS);
    if variable.is_empty() && rows.layout().groups().is_empty() {
        return limit.min(start + (STAGE_CHUNK_BYTES / fixed).max(1));
    }
    let most = take.part(start..limit);
    let mut bytes = 0;
    let fits = |&row: &usize| {
        let before = bytes;
        bytes += fixed + row_extra(rows, variable, row);
        before == 0 || bytes <= STAGE_CHUNK_BYTES
    };
    start + most.rows().take_while(fits).count()
}

fn row_extra(rows: &Rows, variable: &[&Column], row: usize) -> usize {
    let mut bytes = variable.iter().map(|col| beside_slots(col, row..row + 1)).sum::<usize>();
    for (at, group) in rows.layout().groups().iter().enumerate() {
        let elems = rows.starts(at)[row] as usize..rows.starts(at)[row + 1] as usize;
        for &col in &group.members {
            bytes += elems.len() * 10 + beside_slots(rows.column(col), elems.clone());
        }
    }
    bytes
}

/// The bytes of the texts and payloads of these values, each with its length.
fn beside_slots(column: &Column, values: Range<usize>) -> usize {
    let mut bytes = 0;
    if let Values::Text(texts) = column.values() {
        let present = values.clone().filter(|&at| !column.nulls()[at]);
        bytes += present.map(|at| texts[at].len() + 4).sum::<usize>();
    }
    if !column.payloads().is_empty() {
        bytes += column.payloads()[values].iter().map(|payload| payload.len() + 4).sum::<usize>();
    }
    bytes
}

fn put_rows(raw: &mut BudgetVec<u8>, rows: &Rows, cols: &[usize], take: &impl Take) -> Result<(), Full> {
    let count = take.count();
    let is_frozen = take.rows().all(|row| rows.xmins()[row] == FROZEN_XID && rows.cmins()[row] == 0);
    raw.push(if is_frozen { ALL_FROZEN } else { 0 })?;
    let tids = take.rows().map(|row| rows.tids()[row] as i64);
    put_ints(raw, count, tids.clone(), |_| tids)?;
    if !is_frozen {
        put_u32s(raw, count, take.rows().map(|row| rows.xmins()[row]))?;
        put_u32s(raw, count, take.rows().map(|row| rows.cmins()[row]))?;
    }
    let layout = rows.layout();
    let group_at = |col: usize| layout.groups().iter().position(|group| group.col == col);
    for &col in cols {
        if let Some(group) = layout.parent(col).and_then(group_at) {
            let elems = take.elems(rows.starts(group));
            put_column(raw, rows, col, elems.clone().count(), elems, 0)?;
        } else if let Some(group) = group_at(col) {
            let starts = rows.starts(group);
            let counts = take.rows().map(|row| starts[row + 1] - starts[row]);
            let has_elems = counts.clone().any(|count| count > 0);
            put_column(raw, rows, col, count, take.rows(), if has_elems { 0 } else { col::NO_ELEMS })?;
            if has_elems {
                put_counts(raw, count, counts.clone(), counts)?;
            }
        } else {
            put_column(raw, rows, col, count, take.rows(), 0)?;
        }
    }
    Ok(())
}

fn put_column(
    raw: &mut BudgetVec<u8>,
    rows: &Rows,
    col: usize,
    count: usize,
    at: impl Iterator<Item = usize> + Clone,
    mut flags: u8,
) -> Result<(), Full> {
    if count == 0 {
        return raw.push(flags | col::NO_VALUES);
    }
    let column = rows.column(col);
    let (nulls, tags, payloads) = (column.nulls(), column.tags(), column.payloads());
    let (absent, tag) = at.clone().fold((0, 0), |(absent, tag), at| (absent + usize::from(nulls[at]), tag | tags[at]));
    flags |= if absent == count {
        col::ALL_NULL
    } else if absent == 0 {
        col::NO_NULL
    } else {
        0
    };
    flags |= if tag != 0 { col::TAGS } else { 0 };
    let has_payload = !payloads.is_empty() && at.clone().any(|at| !payloads[at].is_empty());
    flags |= if has_payload { col::PAYLOADS } else { 0 };
    raw.push(flags)?;
    if absent != 0 && absent != count {
        put_bytes(raw, count, at.clone().map(|at| u8::from(nulls[at])))?;
    }
    if tag != 0 {
        put_bytes(raw, count, at.clone().map(|at| tags[at]))?;
    }
    if absent != count {
        put_values(raw, rows, column, count, at.clone(), absent == 0)?;
    }
    if has_payload {
        put_u32s(raw, count, at.clone().map(|at| payloads[at].len() as u32))?;
        at.map(|at| rows.bytes(payloads[at])).try_for_each(|payload| raw.extend_from_slice(payload))?;
    }
    Ok(())
}

fn put_values(
    raw: &mut BudgetVec<u8>,
    rows: &Rows,
    column: &Column,
    count: usize,
    at: impl Iterator<Item = usize> + Clone,
    dense: bool,
) -> Result<(), Full> {
    let nulls = column.nulls();
    let present = at.clone().filter(|&at| !nulls[at]);
    match column.values() {
        Values::Int(values) if dense => {
            let ints = at.map(|at| values[at]);
            put_ints(raw, count, ints.clone(), |_| ints)
        }
        Values::Int(values) => put_ints(raw, count, present.map(|at| values[at]), |least| {
            at.map(move |at| if nulls[at] { least } else { values[at] })
        }),
        Values::Float(values) => {
            let bytes = room(raw, count * 8)?.as_chunks_mut().0;
            bytes.iter_mut().zip(at).for_each(|(to, at)| *to = values[at].to_le_bytes());
            Ok(())
        }
        Values::Text(texts) => {
            put_counts(
                raw,
                count,
                present.map(|at| texts[at].len() as u32),
                at.clone().map(|at| texts[at].len() as u32),
            )?;
            at.map(|at| rows.bytes(texts[at])).try_for_each(|text| raw.extend_from_slice(text))
        }
    }
}

/// Makes room for `bytes` more bytes at the end.
fn room(raw: &mut BudgetVec<u8>, bytes: usize) -> Result<&mut [u8], Full> {
    let start = raw.len();
    raw.resize(start + bytes, 0)?;
    Ok(&mut raw[start..])
}

fn put_bytes(raw: &mut BudgetVec<u8>, count: usize, values: impl Iterator<Item = u8>) -> Result<(), Full> {
    room(raw, count)?.iter_mut().zip(values).for_each(|(to, value)| *to = value);
    Ok(())
}

fn put_u32s(raw: &mut BudgetVec<u8>, count: usize, values: impl Iterator<Item = u32>) -> Result<(), Full> {
    put_packed(raw, count, 3, values.map(u64::from))
}

fn put_packed(
    raw: &mut BudgetVec<u8>,
    count: usize,
    code: usize,
    values: impl Iterator<Item = u64>,
) -> Result<(), Full> {
    let to = room(raw, count * WIDTHS[code])?;
    match code {
        0 => {}
        1 => to.iter_mut().zip(values).for_each(|(to, value)| *to = value as u8),
        2 => to.as_chunks_mut().0.iter_mut().zip(values).for_each(|(to, value)| *to = (value as u16).to_le_bytes()),
        3 => to.as_chunks_mut().0.iter_mut().zip(values).for_each(|(to, value)| *to = (value as u32).to_le_bytes()),
        _ => to.as_chunks_mut().0.iter_mut().zip(values).for_each(|(to, value)| *to = value.to_le_bytes()),
    }
    Ok(())
}

/// Numbers from `least` on, in the narrowest width that holds `most - least`.
const fn code_of(span: u64) -> usize {
    match span {
        0 => 0,
        1..=0xff => 1,
        0x100..=0xffff => 2,
        0x1_0000..=0xffff_ffff => 3,
        _ => WIDE,
    }
}

/// Writes `all(least)` as distances from the least number `present`, or from zero when those take the full width.
fn put_ints<I: Iterator<Item = i64>>(
    raw: &mut BudgetVec<u8>,
    count: usize,
    present: impl Iterator<Item = i64>,
    all: impl FnOnce(i64) -> I,
) -> Result<(), Full> {
    let (least, most) = present.fold((i64::MAX, i64::MIN), |(least, most), value| (least.min(value), most.max(value)));
    let code = code_of((most as u64).wrapping_sub(least as u64));
    raw.push(code as u8)?;
    let least = if code == WIDE { 0 } else { least };
    if code != WIDE {
        raw.extend_from_slice(&least.to_le_bytes())?;
    }
    put_packed(raw, count, code, all(least).map(|value| (value as u64).wrapping_sub(least as u64)))
}

/// Writes lengths and counts. Only the `present` ones say how wide they are.
fn put_counts(
    raw: &mut BudgetVec<u8>,
    count: usize,
    present: impl Iterator<Item = u32> + Clone,
    all: impl Iterator<Item = u32>,
) -> Result<(), Full> {
    let first = present.clone().next().unwrap_or(0);
    let (most, is_same) = present.fold((0, true), |(most, same), value| (value.max(most), same & (value == first)));
    let code = if is_same { 0 } else { code_of(most.into()) };
    raw.push(code as u8)?;
    if is_same {
        return raw.extend_from_slice(&first.to_le_bytes());
    }
    put_packed(raw, count, code, all.map(u64::from))
}

fn put_dels(raw: &mut BudgetVec<u8>, dels: &[RowDel], first: u32) -> Result<(), Full> {
    let to = room(raw, 4 + dels.len() * DEL_BYTES)?;
    put_u32_at(to, 0, dels.len() as u32);
    for (to, del) in to[4..].chunks_exact_mut(DEL_BYTES).zip(dels) {
        put_u32_at(to, 0, del.row - first);
        put_u32_at(to, 4, del.xmax);
        put_u32_at(to, 8, del.cmax);
    }
    Ok(())
}
