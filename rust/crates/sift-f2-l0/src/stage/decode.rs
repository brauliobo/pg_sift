use core::ops::Range;
use std::rc::Rc;

use sift_abi::bytes::{u16_at, u32_at, u64_at};
use sift_alloc::{Budget, BudgetVec};
use sift_codec::CcAlg;
use sift_host::{Host, SiftError};

use super::merge::Order;
use super::{ALL_FROZEN, ChunkHead, DEL_BYTES, SLICE_HEAD, STAGE_CHUNK_HEAD, SliceHead, WIDE, WIDTHS, col};
use crate::rows::{Cell, Kind, Layout, RowHead, RowKey, RowSource, Value};
use crate::wire::{FROZEN_XID, SIFT_BOUND_BYTES};

/// The memory and the files that hold slices.
pub trait SliceStore {
    /// A place in the store, which reads move on.
    type At: Copy;
    /// Reads bytes at `at` into the start of `to` and returns how many; none are left when that is 0.
    fn read(&mut self, at: &mut Self::At, to: &mut [u8]) -> Result<usize, SiftError>;
    /// Hears of each chunk that was unpacked.
    fn unpacked(&mut self) {}
}

fn truncated() -> SiftError {
    SiftError::corrupt_index("sift: staged build chunk truncated")
}

/// Reads a slice from its place on, `ahead` bytes at a time or, when that is 0, only what is asked for.
#[derive(Debug)]
struct Bytes<A> {
    at: A,
    ahead: usize,
    buffer: BudgetVec<u8>,
    pos: usize,
}

impl<A: Copy> Bytes<A> {
    fn read<S: SliceStore<At = A>>(&mut self, store: &mut S, mut rest: &mut [u8]) -> Result<(), SiftError> {
        while !rest.is_empty() {
            let held = &self.buffer[self.pos..];
            let read = if !held.is_empty() {
                let some = held.len().min(rest.len());
                rest[..some].copy_from_slice(&held[..some]);
                self.pos += some;
                some
            } else if rest.len() >= self.ahead {
                store.read(&mut self.at, rest)?
            } else {
                self.buffer.resize(self.ahead, 0)?;
                let held = store.read(&mut self.at, &mut self.buffer)?;
                self.buffer.truncate(held);
                self.pos = 0;
                if held > 0 {
                    continue;
                }
                0
            };
            if read == 0 {
                return Err(SiftError::corrupt_index("sift: staged build spill truncated"));
            }
            rest = &mut rest[read..];
        }
        Ok(())
    }
}

/// The part of a chunk not read yet.
struct Rest<'a> {
    raw: &'a [u8],
    pos: usize,
}

impl Rest<'_> {
    /// Passes over `bytes` bytes and returns where they start.
    fn skip(&mut self, bytes: usize) -> Result<usize, SiftError> {
        let start = self.pos;
        self.pos = start.checked_add(bytes).filter(|&end| end <= self.raw.len()).ok_or_else(truncated)?;
        Ok(start)
    }
    fn byte(&mut self) -> Result<u8, SiftError> {
        self.skip(1).map(|at| self.raw[at])
    }

    /// Numbers of a width code and the least of them or, for lengths, none.
    fn numbers(&mut self, count: usize, has_least: bool) -> Result<impl Iterator<Item = u64> + '_, SiftError> {
        let code = usize::from(self.byte()?);
        let width = *WIDTHS.get(code).ok_or_else(truncated)?;
        let least = match (has_least, code) {
            (true, WIDE) => 0,
            (true, _) => u64_at(self.raw, self.skip(8)?),
            (false, 0) => u32_at(self.raw, self.skip(4)?).into(),
            (false, _) => 0,
        };
        let from = &self.raw[self.skip(count * width)?..self.pos];
        let distance = move |at: usize| match width {
            0 => 0,
            1 => u64::from(from[at]),
            2 => u16_at(from, at * 2).into(),
            4 => u32_at(from, at * 4).into(),
            _ => u64_at(from, at * 8),
        };
        Ok((0..count).map(move |at| least.wrapping_add(distance(at))))
    }

    fn lengths(&mut self, count: usize, to: &mut BudgetVec<Piece>) -> Result<(), SiftError> {
        to.clear();
        to.reserve(count)?;
        self.numbers(count, false)?.try_for_each(|len| to.push(Piece { at: 0, len: len as u32 }))?;
        Ok(())
    }

    /// Gives each piece its place: they lie here one after the other.
    fn place(&mut self, pieces: &mut [Piece]) -> Result<(), SiftError> {
        for piece in pieces {
            piece.at = self.skip(piece.len as usize)? as u32;
        }
        Ok(())
    }
}

/// Where a text or a payload lies in its chunk.
#[derive(Copy, Clone, Debug, Default)]
struct Piece {
    at: u32,
    len: u32,
}

impl Piece {
    fn of(self, raw: &[u8]) -> &[u8] {
        &raw[self.at as usize..][..self.len as usize]
    }
}

#[derive(Debug)]
enum Stored {
    Int(BudgetVec<i64>),
    Float(usize),
    Text(BudgetVec<Piece>),
}

/// A column of the current chunk. Arrays that need no unpacking are read where they lie in it.
#[derive(Debug)]
struct Column {
    is_null: bool,
    nulls: Option<usize>,
    tags: Option<usize>,
    has_payloads: bool,
    values: Stored,
    payloads: BudgetVec<Piece>,
    /// The first element of each row and the end of the last one, for the column of a group.
    starts: BudgetVec<u32>,
}

impl Column {
    fn new(kind: Kind, budget: &Budget) -> Result<Self, SiftError> {
        Ok(Self {
            is_null: true,
            nulls: None,
            tags: None,
            has_payloads: false,
            values: match kind {
                Kind::Int => Stored::Int(BudgetVec::new(budget)?),
                Kind::Float => Stored::Float(0),
                Kind::Text => Stored::Text(BudgetVec::new(budget)?),
            },
            payloads: BudgetVec::new(budget)?,
            starts: BudgetVec::new(budget)?,
        })
    }

    /// Reads the column and returns its flags.
    fn read(&mut self, count: usize, from: &mut Rest<'_>) -> Result<u8, SiftError> {
        let flags = from.byte()?;
        let has = |flag: u8| flags & flag != 0;
        self.is_null = has(col::ALL_NULL | col::NO_VALUES);
        self.has_payloads = has(col::PAYLOADS);
        (self.nulls, self.tags) = (None, None);
        if has(col::NO_VALUES) {
            return Ok(flags);
        }
        if !has(col::ALL_NULL | col::NO_NULL) {
            self.nulls = Some(from.skip(count)?);
        }
        if has(col::TAGS) {
            self.tags = Some(from.skip(count)?);
        }
        if !self.is_null {
            self.read_values(count, from)?;
        }
        if self.has_payloads {
            let lengths = from.skip(count * 4)?;
            self.payloads.clear();
            self.payloads.reserve(count)?;
            for at in 0..count {
                self.payloads.push(Piece { at: 0, len: u32_at(from.raw, lengths + at * 4) })?;
            }
            from.place(&mut self.payloads)?;
        }
        Ok(flags)
    }

    fn read_values(&mut self, count: usize, from: &mut Rest<'_>) -> Result<(), SiftError> {
        match &mut self.values {
            Stored::Int(values) => read_ints(count, from, values),
            Stored::Float(at) => {
                *at = from.skip(count * 8)?;
                Ok(())
            }
            Stored::Text(texts) => {
                from.lengths(count, texts)?;
                if let Some(nulls) = self.nulls {
                    let nulls = &from.raw[nulls..nulls + count];
                    texts.iter_mut().zip(nulls).filter(|(_, null)| **null != 0).for_each(|(text, _)| text.len = 0);
                }
                from.place(texts)
            }
        }
    }

    fn read_starts(&mut self, count: usize, has_elems: bool, from: &mut Rest<'_>) -> Result<(), SiftError> {
        self.starts.clear();
        self.starts.reserve(count + 1)?;
        self.starts.push(0)?;
        if !has_elems {
            return Ok(self.starts.resize(count + 1, 0)?);
        }
        let mut end = 0u32;
        for elems in from.numbers(count, false)? {
            end = end.checked_add(elems as u32).ok_or_else(truncated)?;
            self.starts.push(end)?;
        }
        Ok(())
    }

    #[inline]
    fn cell<'a>(&'a self, raw: &'a [u8], at: usize) -> Cell<'a> {
        let is_null = self.is_null || self.nulls.is_some_and(|nulls| raw[nulls + at] != 0);
        let value = |at: usize| match &self.values {
            Stored::Int(values) => Value::Int(values[at]),
            Stored::Float(values) => Value::Float(f64::from_bits(u64_at(raw, values + at * 8))),
            Stored::Text(texts) => Value::Text(texts[at].of(raw)),
        };
        Cell {
            value: (!is_null).then(|| value(at)),
            tag: self.tags.map_or(0, |tags| raw[tags + at]),
            payload: if self.has_payloads { self.payloads[at].of(raw) } else { &[] },
        }
    }

    /// The bytes of the texts and payloads of these values.
    fn beside_slots(&self, values: Range<usize>) -> usize {
        let len = |pieces: &[Piece]| pieces[values.clone()].iter().map(|piece| piece.len as usize).sum::<usize>();
        let texts = if let (Stored::Text(texts), false) = (&self.values, self.is_null) { len(texts) } else { 0 };
        texts + if self.has_payloads { len(&self.payloads) } else { 0 }
    }
}

fn read_ints(count: usize, from: &mut Rest<'_>, to: &mut BudgetVec<i64>) -> Result<(), SiftError> {
    to.clear();
    to.resize(count, 0)?;
    to.iter_mut().zip(from.numbers(count, true)?).for_each(|(to, value)| *to = value as i64);
    Ok(())
}

/// The rows of one chunk.
#[derive(Debug)]
struct Chunk {
    raw: BudgetVec<u8>,
    count: usize,
    tids: BudgetVec<i64>,
    /// Where the inserters lie, and the commands behind them; `None` when every row is frozen.
    versions: Option<usize>,
    columns: Vec<Column>,
    variable: Vec<usize>,
    dels: Range<usize>,
}

impl Chunk {
    fn new(layout: &Layout, budget: &Budget) -> Result<Self, SiftError> {
        Ok(Self {
            raw: BudgetVec::new(budget)?,
            count: 0,
            tids: BudgetVec::new(budget)?,
            versions: None,
            columns: layout.kinds().iter().map(|&kind| Column::new(kind, budget)).collect::<Result<_, _>>()?,
            variable: Vec::new(),
            dels: 0..0,
        })
    }

    fn unpack(&mut self, layout: &Layout, count: usize) -> Result<(), SiftError> {
        self.count = count;
        let from = &mut Rest { raw: &self.raw, pos: 0 };
        let is_frozen = from.byte()? & ALL_FROZEN != 0;
        read_ints(count, from, &mut self.tids)?;
        self.versions = if is_frozen { None } else { Some(from.skip(count * 8)?) };
        self.variable.clear();
        for col in 0..self.columns.len() {
            let elems =
                layout.parent(col).map(|group| self.columns[group].starts.last().map_or(0, |&end| end as usize));
            let column = &mut self.columns[col];
            let flags = column.read(elems.unwrap_or(count), from)?;
            if elems.is_none() && (column.has_payloads || (!column.is_null && matches!(column.values, Stored::Text(_))))
            {
                self.variable.push(col);
            }
            if layout.groups().iter().any(|group| group.col == col) {
                column.read_starts(count, flags & col::NO_ELEMS == 0, from)?;
            }
        }
        let dels = u32_at(from.raw, from.skip(4)?) as usize;
        self.dels = from.skip(dels * DEL_BYTES)?..from.pos;
        Ok(())
    }
}

/// Reads the rows of a slice one after the other.
#[derive(Debug)]
pub struct Cursor<A> {
    layout: Rc<Layout>,
    order: Order,
    from: Bytes<A>,
    /// The chunks not read yet, or `None` when an empty one ends them.
    chunks: Option<u32>,
    chunk: Chunk,
    row: usize,
    key: RowKey,
}

impl<A: Copy> Cursor<A> {
    /// Reads the slice at `at`, whose rows have `layout`; it stands at the first row after [`Self::advance`].
    pub(super) fn open<S: SliceStore<At = A>>(
        store: &mut S,
        (layout, order): (&Rc<Layout>, Order),
        (at, ahead): (A, usize),
        budget: &Budget,
    ) -> Result<Self, SiftError> {
        let mut from = Bytes { at, ahead: 0, buffer: BudgetVec::new(budget)?, pos: 0 };
        let mut head = [0; SLICE_HEAD];
        from.read(store, &mut head)?;
        let head = SliceHead::read(&head)?;
        from.ahead = if head.chunks == 1 { 0 } else { ahead };
        Ok(Self {
            order,
            from,
            chunks: (head.chunks > 0).then_some(head.chunks),
            chunk: Chunk::new(layout, budget)?,
            row: 0,
            key: [0; SIFT_BOUND_BYTES],
            layout: Rc::clone(layout),
        })
    }

    /// Goes to the next row, and returns whether there is one. `packed` is room for a chunk as it is stored.
    pub(super) fn advance<S: SliceStore<At = A>>(
        &mut self,
        store: &mut S,
        host: &impl Host,
        packed: &mut BudgetVec<u8>,
    ) -> Result<bool, SiftError> {
        self.row += 1;
        if self.row >= self.chunk.count {
            self.row = 0;
            if !self.read_chunk(store, host, packed)? {
                self.chunk.count = 0;
                return Ok(false);
            }
        }
        let tid = self.order.has_tid.then(|| self.tid());
        self.key = self.layout.key_of(|col| self.cell(col).int(), tid)?;
        Ok(true)
    }

    fn read_chunk<S: SliceStore<At = A>>(
        &mut self,
        store: &mut S,
        host: &impl Host,
        packed: &mut BudgetVec<u8>,
    ) -> Result<bool, SiftError> {
        if self.chunks == Some(0) {
            return Ok(false);
        }
        let mut head = [0; STAGE_CHUNK_HEAD];
        self.from.read(store, &mut head)?;
        let head = ChunkHead::read(&head);
        if head.rows == 0 {
            return Ok(false);
        }
        self.chunks = self.chunks.map(|left| left - 1);
        let raw = &mut self.chunk.raw;
        raw.resize(head.raw as usize, 0)?;
        if head.alg == CcAlg::None as u8 {
            self.from.read(store, raw)?;
        } else {
            packed.resize(head.packed as usize, 0)?;
            self.from.read(store, packed)?;
            match CcAlg::from_u8(head.alg) {
                Some(CcAlg::Lz4) => host.lz4_decompress(packed, raw)?,
                Some(CcAlg::Zstd) => host.zstd_decompress(packed, raw)?,
                _ => return Err(SiftError::corrupt_index("sift: staged build chunk decompression failed")),
            }
        }
        self.chunk.unpack(&self.layout, head.rows as usize)?;
        store.unpacked();
        Ok(true)
    }

    #[inline]
    pub const fn key(&self) -> &RowKey {
        &self.key
    }
    #[inline]
    pub fn layout(&self) -> &Layout {
        &self.layout
    }
    #[inline]
    pub fn tid(&self) -> u64 {
        self.chunk.tids[self.row] as u64
    }

    pub fn head(&self) -> RowHead {
        let version = |at: usize| u32_at(&self.chunk.raw, at + self.row * 4);
        let (xmin, cmin) = match self.chunk.versions {
            None => (FROZEN_XID, 0),
            Some(at) => (version(at), version(at + self.chunk.count * 4)),
        };
        RowHead { tid: self.tid(), xmin, cmin, subxid: 0 }
    }

    /// The transaction and the command that deleted this row.
    pub fn deleted(&self) -> Option<(u32, u32)> {
        let dels = &self.chunk.raw[self.chunk.dels.clone()];
        let (dels, _) = dels.as_chunks::<DEL_BYTES>();
        let row_of = |del: &[u8; DEL_BYTES]| u32_at(del, 0) as usize;
        let del = dels.get(dels.partition_point(|del| row_of(del) < self.row))?;
        (row_of(del) == self.row).then(|| (u32_at(del, 4), u32_at(del, 8)))
    }

    fn elems(&self, group: usize) -> Range<usize> {
        let starts = &self.chunk.columns[self.layout.groups()[group].col].starts;
        starts[self.row] as usize..starts[self.row + 1] as usize
    }
    pub fn elem_count(&self, group: usize) -> usize {
        self.elems(group).len()
    }

    /// The bytes of the texts and payloads of this row.
    pub fn text_bytes(&self) -> usize {
        let columns = &self.chunk.columns;
        let of_row = self.chunk.variable.iter().map(|&col| columns[col].beside_slots(self.row..self.row + 1));
        let of_group = |(at, group): (usize, &crate::rows::Group)| {
            group.members.iter().map(|&col| columns[col].beside_slots(self.elems(at))).sum::<usize>()
        };
        of_row.sum::<usize>() + self.layout.groups().iter().enumerate().map(of_group).sum::<usize>()
    }
}

impl<A: Copy> RowSource for Cursor<A> {
    #[inline]
    fn cell(&self, col: usize) -> Cell<'_> {
        self.chunk.columns[col].cell(&self.chunk.raw, self.row)
    }
    #[inline]
    fn elem(&self, group: usize, col: usize, at: usize) -> Cell<'_> {
        self.chunk.columns[col].cell(&self.chunk.raw, self.elems(group).start + at)
    }
}
