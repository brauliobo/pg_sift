//! The rows a transaction holds back per partition, found by heap address, until they are written.

mod tid_index;

use core::cell::Cell;
use core::mem;
use std::rc::Rc;

use sift_abi::xid::xid_is_normal;
use sift_alloc::{Budget, BudgetVec, Full};
use sift_f2_manifest::wire::SiftL0Bounds;
use sift_host::SiftError;

use crate::rows::cell::RowSource;
use crate::rows::layout::RowKey;
use crate::rows::table::{RowHead, Rows};
use crate::staged::tid_index::{Place, TidIndex};
use crate::wire::fmix64;

/// So many addresses are looked for one by one; the rows are read for more.
const MAX_LOOKUPS: u64 = 16;

/// The least and the greatest heap address of some rows.
#[derive(Copy, Clone, Debug)]
struct TidRange(u64, u64);

impl TidRange {
    const NONE: Self = Self(u64::MAX, 0);

    fn add(&mut self, tid: u64) {
        *self = Self(self.0.min(tid), self.1.max(tid));
    }

    const fn meets(self, lo: u64, hi: u64) -> bool {
        lo <= hi && hi >= self.0 && lo <= self.1
    }
}

/// The range of keys a partition holds.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PartRange {
    pub part_id: u64,
    pub key_lo: RowKey,
    pub key_hi: RowKey,
}

#[derive(Debug)]
pub struct StagedPart {
    pub range: PartRange,
    pub bounds: SiftL0Bounds,
    pub rows: Rows,
    /// A bit per row that is no longer one of them.
    dropped: BudgetVec<u64>,
    ndropped: usize,
    /// A row follows one of a later subtransaction.
    disordered: bool,
    tids: TidRange,
    counted: (usize, usize),
}

impl StagedPart {
    fn new(range: PartRange, rows: Rows) -> Result<Self, Full> {
        Ok(Self {
            range,
            bounds: SiftL0Bounds::ZERO,
            dropped: BudgetVec::new(rows.budget())?,
            rows,
            ndropped: 0,
            disordered: false,
            tids: TidRange::NONE,
            counted: (0, 0),
        })
    }

    fn is_dropped(&self, row: usize) -> bool {
        is_set(&self.dropped, row)
    }

    fn drop_row(&mut self, row: usize) -> Result<(), Full> {
        let words = self.dropped.len().max(row / 64 + 1);
        self.dropped.resize(words, 0)?;
        self.dropped[row / 64] |= 1 << (row % 64);
        self.ndropped += 1;
        Ok(())
    }

    /// Takes away the dropped rows at the end, and says how many.
    fn trim(&mut self) -> usize {
        let before = self.ndropped;
        while self.ndropped > 0
            && let Some(last) = self.rows.len().checked_sub(1)
            && self.is_dropped(last)
        {
            self.dropped[last / 64] &= !(1 << (last % 64));
            self.ndropped -= 1;
            self.rows.truncate(last);
        }
        before - self.ndropped
    }

    fn holds_in(&self, lo: u64, hi: u64) -> bool {
        let is_in = |(row, tid): (usize, &u64)| (lo..=hi).contains(tid) && !self.is_dropped(row);
        self.tids.meets(lo, hi) && self.rows.tids().iter().enumerate().any(is_in)
    }
}

fn is_set(words: &[u64], at: usize) -> bool {
    words.get(at / 64).is_some_and(|word| word >> (at % 64) & 1 == 1)
}

#[derive(Debug)]
pub struct StagedRows {
    parts: Vec<StagedPart>,
    /// The number of a part plus one, by its id.
    places: Vec<u32>,
    by_tid: TidIndex,
    indexed: bool,
    mem_bytes: usize,
    live: usize,
    ndropped: usize,
    tids: TidRange,
    /// The bytes held back by all transactions stages of this process.
    held: Rc<Cell<u64>>,
    budget: Budget,
}

impl Drop for StagedRows {
    fn drop(&mut self) {
        self.count(self.mem_bytes, 0);
    }
}

impl StagedRows {
    pub fn new(budget: Budget, held: Rc<Cell<u64>>) -> Result<Self, Full> {
        Ok(Self {
            parts: Vec::new(),
            places: Vec::new(),
            by_tid: TidIndex::new(&budget)?,
            indexed: false,
            mem_bytes: 0,
            live: 0,
            ndropped: 0,
            tids: TidRange::NONE,
            held,
            budget,
        })
    }

    #[inline]
    pub const fn budget(&self) -> &Budget {
        &self.budget
    }

    #[inline]
    pub fn parts(&self) -> &[StagedPart] {
        &self.parts
    }

    /// One part. Whoever takes rows away from it does so through [`StagedRows`].
    #[inline]
    pub fn part_mut(&mut self, at: usize) -> &mut StagedPart {
        &mut self.parts[at]
    }

    /// The rows that were not dropped.
    #[inline]
    pub const fn len(&self) -> usize {
        self.live
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Bytes charged for the rows of all parts.
    #[inline]
    pub const fn mem_bytes(&self) -> usize {
        self.mem_bytes
    }

    #[inline]
    pub fn index_bytes(&self) -> usize {
        self.by_tid.bytes()
    }

    fn count(&mut self, before: usize, now: usize) {
        self.mem_bytes = self.mem_bytes - before + now;
        self.held.set(self.held.get() + now as u64 - before as u64);
    }

    fn recount(&mut self, at: usize) {
        let part = &mut self.parts[at];
        let now = (part.rows.mem_bytes(), part.rows.len() - part.ndropped);
        let before = mem::replace(&mut part.counted, now);
        self.live = self.live - before.1 + now.1;
        self.count(before.0, now.0);
    }

    #[inline]
    fn probe(&self, part_id: u64) -> impl Iterator<Item = usize> + use<> {
        let (home, mask) = (fmix64(part_id) as u32 as usize, self.places.len() - 1);
        (home..).map(move |at| at & mask)
    }

    fn find(&self, range: &PartRange) -> Option<usize> {
        if self.places.is_empty() {
            return None;
        }
        let places = self.probe(range.part_id).map(|at| self.places[at]).take_while(|&place| place != 0);
        places.map(|place| place as usize - 1).find(|&at| self.parts[at].range == *range)
    }

    fn place(&mut self, at: usize) {
        if let Some(free) = self.probe(self.parts[at].range.part_id).find(|&place| self.places[place] == 0) {
            self.places[free] = at as u32 + 1;
        }
    }

    /// The part of `range`; `rows` makes its buffer when it has none yet.
    pub fn open(
        &mut self,
        range: PartRange,
        rows: impl FnOnce() -> Result<Rows, SiftError>,
    ) -> Result<usize, SiftError> {
        if let Some(at) = self.find(&range) {
            return Ok(at);
        }
        Ok(self.add(StagedPart::new(range, rows()?)?))
    }

    fn add(&mut self, part: StagedPart) -> usize {
        let at = self.parts.len();
        self.parts.push(part);
        if self.parts.len() * 2 > self.places.len() {
            self.places = vec![0; (self.parts.len() * 4).max(16).next_power_of_two()];
            (0..at).for_each(|before| self.place(before));
        }
        self.place(at);
        self.recount(at);
        at
    }

    /// Gives back a part that [`StagedRows::take`] took and that has no dropped rows. The rows of its range may then lie
    /// in two parts.
    pub fn put_back(&mut self, part: StagedPart) {
        self.tids = TidRange(self.tids.0.min(part.tids.0), self.tids.1.max(part.tids.1));
        self.add(StagedPart { counted: (0, 0), ..part });
        self.indexed = false;
    }

    /// Adds a row to part `at`.
    pub fn push(&mut self, at: usize, head: RowHead, key: RowKey, row: &impl RowSource) -> Result<(), SiftError> {
        let part = &mut self.parts[at];
        let before = part.rows.subxids().last().copied();
        part.rows.push(head, key, row)?;
        part.disordered |= before.is_some_and(|before| head.subxid < before);
        part.tids.add(head.tid);
        self.tids.add(head.tid);
        let place = Place { part: at as u32, row: part.rows.len() as u32 - 1 };
        self.recount(at);
        if self.indexed && self.by_tid.is_full() {
            self.index()?;
        } else if self.indexed {
            self.by_tid.insert(head.tid, place);
        }
        Ok(())
    }

    /// Puts `rows` in place of those of part `at`, and returns how many bytes these took.
    pub fn renew(&mut self, at: usize, rows: Rows) -> Result<usize, Full> {
        let part = &mut self.parts[at];
        let new = StagedPart { counted: part.counted, ..StagedPart::new(part.range, rows)? };
        let old = mem::replace(part, new);
        self.ndropped -= old.ndropped;
        self.recount(at);
        self.indexed = false;
        Ok(old.rows.mem_bytes())
    }

    /// Takes all parts away.
    pub fn take(&mut self) -> Vec<StagedPart> {
        self.count(self.mem_bytes, 0);
        (self.live, self.ndropped, self.tids, self.indexed) = (0, 0, TidRange::NONE, false);
        self.places.fill(0);
        mem::take(&mut self.parts)
    }

    fn drop_if(&mut self, at: usize, drops: impl FnMut(&Rows, usize) -> bool) -> Result<usize, SiftError> {
        let dropped = self.parts[at].rows.drop_if(drops)?;
        self.recount(at);
        self.indexed &= dropped == 0;
        Ok(dropped)
    }

    /// Drops the first `count` rows of part `at`, which has no dropped ones, except those at the addresses `left`.
    pub fn forget(&mut self, at: usize, count: usize, left: &[u64]) -> Result<(), SiftError> {
        if !left.is_empty() {
            return self.drop_if(at, |rows, row| row < count && !left.contains(&rows.tids()[row])).map(drop);
        }
        self.write_part(at, |part| part.rows.drop_first(count));
        Ok(())
    }

    /// Lends part `at` to `write`, which takes the rows away that it writes.
    pub fn write_part<T>(&mut self, at: usize, write: impl FnOnce(&mut StagedPart) -> T) -> T {
        let written = write(&mut self.parts[at]);
        self.recount(at);
        self.indexed = false;
        written
    }

    /// Takes the dropped rows out of the parts.
    pub fn settle(&mut self) -> Result<(), SiftError> {
        for at in 0..if self.ndropped == 0 { 0 } else { self.parts.len() } {
            let part = &mut self.parts[at];
            if part.ndropped == 0 {
                continue;
            }
            part.rows.drop_if(|_, row| is_set(&part.dropped, row))?;
            self.ndropped -= mem::take(&mut part.ndropped);
            part.dropped.release();
            self.indexed = false;
            self.recount(at);
        }
        Ok(())
    }

    /// Drops the rows at the addresses `tids`, which are sorted, and says for each whether there was one; nothing when
    /// there was none at all.
    pub fn cancel(&mut self, tids: &[u64]) -> Result<Option<BudgetVec<bool>>, SiftError> {
        let mut hits = BudgetVec::new(&self.budget)?;
        hits.resize(tids.len(), false)?;
        let mut cancelled = 0;
        for at in 0..self.parts.len() {
            cancelled += self.drop_if(at, |rows, row| {
                let found = tids.binary_search(&rows.tids()[row]);
                found.is_ok_and(|hit| mem::replace(&mut hits[hit], true) || true)
            })?;
        }
        Ok((cancelled > 0).then_some(hits))
    }

    /// Gives the rows of subtransaction `sub` to `to`, or drops them when there is none.
    pub fn end_sub(&mut self, sub: u32, to: Option<u32>) -> Result<(), SiftError> {
        self.settle()?;
        for at in 0..self.parts.len() {
            let part = &mut self.parts[at];
            if part.rows.end_sub(sub, to, !part.disordered)? > 0 {
                self.recount(at);
                self.indexed = false;
            }
        }
        Ok(())
    }

    /// Makes `xid` the inserter of every row a transaction inserted.
    pub fn set_xmin(&mut self, xid: u32) {
        for part in &mut self.parts {
            for row in 0..part.rows.len() {
                if xid_is_normal(part.rows.xmins()[row]) {
                    part.rows.set_version(row, xid, part.rows.cmins()[row]);
                }
            }
        }
    }

    fn index(&mut self) -> Result<(), Full> {
        self.by_tid.reset(self.live)?;
        for (at, part) in self.parts.iter().enumerate() {
            for (row, &tid) in part.rows.tids().iter().enumerate().filter(|&(row, _)| !part.is_dropped(row)) {
                self.by_tid.insert(tid, Place { part: at as u32, row: row as u32 });
            }
        }
        self.indexed = true;
        Ok(())
    }

    fn last_at(&mut self, tid: u64) -> Result<Option<Place>, Full> {
        if self.live == 0 || !self.tids.meets(tid, tid) {
            return Ok(None);
        }
        if !self.indexed {
            self.index()?;
        }
        Ok(self.by_tid.last(tid))
    }

    /// The version of the last row at `tid`.
    pub fn version_at(&mut self, tid: u64) -> Result<Option<(u32, u32)>, Full> {
        Ok(self.last_at(tid)?.map(|place| {
            let rows = &self.parts[place.part as usize].rows;
            (rows.xmins()[place.row as usize], rows.cmins()[place.row as usize])
        }))
    }

    /// Whether a row has an address from `lo` to `hi`.
    pub fn holds_in(&mut self, lo: u64, hi: u64) -> Result<bool, Full> {
        if self.live == 0 || !self.tids.meets(lo, hi) {
            return Ok(false);
        }
        if hi - lo > MAX_LOOKUPS {
            return Ok(self.parts.iter().any(|part| part.holds_in(lo, hi)));
        }
        if !self.indexed {
            self.index()?;
        }
        Ok((lo..=hi).any(|tid| self.by_tid.holds(tid)))
    }

    /// Drops the rows at `tid` of the first part that has some, and says whether there were any.
    pub fn drop_at(&mut self, tid: u64) -> Result<bool, SiftError> {
        let Some(first) = self.last_at(tid)? else {
            return Ok(false);
        };
        let at = first.part as usize;
        let mut next = Some(first);
        while let Some(place) = next.filter(|place| place.part == first.part) {
            self.drop_place(at, place)?;
            self.recount(at);
            next = self.by_tid.last(tid);
        }
        Ok(true)
    }

    fn drop_place(&mut self, at: usize, place: Place) -> Result<(), SiftError> {
        let (part, row) = (&mut self.parts[at], place.row as usize);
        self.by_tid.replace(part.rows.tids()[row], place, None);
        let last = part.rows.len() - 1;
        let (moved, subxids) = (part.rows.tids()[last], part.rows.subxids());
        let has_elems = !part.rows.layout().groups().is_empty();
        if has_elems || (!part.disordered && subxids[row] != subxids[last]) {
            part.drop_row(row)?;
            self.ndropped += 1;
        } else {
            part.rows.swap_remove(row)?;
            self.by_tid.replace(moved, Place { row: last as u32, ..place }, Some(place));
        }
        if !has_elems {
            self.ndropped -= part.trim();
        }
        Ok(())
    }
}
