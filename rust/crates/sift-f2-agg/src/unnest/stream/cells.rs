//! The groups of one fact, kept until the fact ends.

use super::slice::InputRow;
use super::{Folding, MAX_AGGS, StreamRow, StreamShape, Sums, Words};
use crate::unnest::parallel_streams::{hash_key, same_key};
use sift_abi::acc::Acc;

/// The groups that a table is searched for one by one; with more it is hashed.
const FEW_CELLS: usize = 8;
/// The groups that a table which grows has room for at first.
pub(crate) const FIRST_CELLS: usize = 64;

/// How the keys of a table are compared and hashed.
pub(crate) trait KeyReader<K> {
    fn same(&self, a: &K, b: &K, compare: u32) -> bool;
    fn hash(&self, key: &K, valid: u32, compare: u32) -> u64;
}

/// Reads keys that hold their own words.
pub(crate) struct ByWords;

impl KeyReader<Words> for ByWords {
    #[inline]
    fn same(&self, a: &Words, b: &Words, compare: u32) -> bool {
        same_key(compare, |key| a[key] == b[key])
    }

    #[inline]
    fn hash(&self, words: &Words, valid: u32, compare: u32) -> u64 {
        hash_key(valid, compare, |key| words[key])
    }
}

/// The memory that tables which grow may take together.
#[derive(Debug)]
pub(crate) struct Budget {
    left: u64,
}

impl Budget {
    pub(crate) const fn take(&mut self, bytes: usize) -> bool {
        let left = self.left.checked_sub(bytes as u64);
        if let Some(left) = left {
            self.left = left;
        }
        left.is_some()
    }
}

/// Why a fact cannot be folded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Stop {
    /// The groups do not fit in the memory of the tables.
    Full,
    /// A sum left the range in which it is exact.
    Inexact,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Cell<K> {
    key: K,
    valid: u32,
    sums: Sums,
}

/// The groups of one arm: searched one by one while they are few, then by hash.
#[derive(Debug)]
struct CellTable<K> {
    cells: Vec<Cell<K>>,
    limit: usize,
    slots: Vec<u32>,
    hashed: bool,
}

impl<K: Copy> CellTable<K> {
    fn growing() -> Self {
        let cells = Vec::with_capacity(FIRST_CELLS);
        Self { cells, limit: FIRST_CELLS, slots: Vec::new(), hashed: false }
    }

    fn fixed(limit: usize) -> Self {
        Self { cells: Vec::with_capacity(limit), limit, slots: vec![0; limit * 2], hashed: false }
    }

    fn reset(&mut self) {
        self.cells.clear();
        if self.hashed {
            self.slots.fill(0);
            self.hashed = false;
        }
    }

    fn free_slot(&self, hash: u64) -> usize {
        let mask = self.slots.len() - 1;
        let mut at = hash as usize & mask;
        while self.slots[at] != 0 {
            at = (at + 1) & mask;
        }
        at
    }

    fn rehash(&mut self, len: usize, keys: &impl KeyReader<K>, varying: u32, budget: Option<&mut Budget>) -> bool {
        if len != self.slots.len() {
            if !budget.is_some_and(|b| b.take((len - self.slots.len()) * size_of::<u32>())) {
                return false;
            }
            self.slots = vec![0; len];
        }
        for (at, cell) in self.cells.iter().enumerate() {
            let slot = self.free_slot(keys.hash(&cell.key, cell.valid, cell.valid & varying));
            self.slots[slot] = at as u32 + 1;
        }
        self.hashed = true;
        true
    }

    fn position(&self, keys: &impl KeyReader<K>, key: &K, valid: u32, compare: u32) -> Option<usize> {
        let same = |cell: &Cell<K>| cell.valid == valid && keys.same(&cell.key, key, compare);
        if !self.hashed {
            return self.cells.iter().position(same);
        }
        let mask = self.slots.len() - 1;
        let mut at = keys.hash(key, valid, compare) as usize & mask;
        loop {
            match self.slots[at] {
                0 => return None,
                entry if same(&self.cells[entry as usize - 1]) => return Some(entry as usize - 1),
                _ => at = (at + 1) & mask,
            }
        }
    }

    /// Finds the group or adds it. Without a budget the table keeps the size it was made with.
    #[inline]
    fn sums_of(
        &mut self,
        keys: &impl KeyReader<K>,
        key: K,
        valid: u32,
        varying: u32,
        mut budget: Option<&mut Budget>,
    ) -> Option<&mut Sums> {
        if !self.hashed && self.cells.len() >= FEW_CELLS {
            let len = if self.slots.is_empty() { (self.limit * 2).max(64) } else { self.slots.len() };
            if !self.rehash(len, keys, varying, budget.as_deref_mut()) {
                return None;
            }
        }
        if let Some(at) = self.position(keys, &key, valid, valid & varying) {
            return Some(&mut self.cells[at].sums);
        }
        if self.cells.len() == self.limit {
            if !budget.as_deref_mut()?.take(self.limit * size_of::<Cell<K>>()) {
                return None;
            }
            self.cells.reserve_exact(self.limit);
            self.limit *= 2;
        }
        if self.hashed {
            if (self.cells.len() + 1) * 2 > self.slots.len() {
                self.slots.fill(0);
                if !self.rehash(self.slots.len() * 2, keys, varying, budget) {
                    return None;
                }
            }
            let slot = self.free_slot(keys.hash(&key, valid, valid & varying));
            self.slots[slot] = self.cells.len() as u32 + 1;
        }
        self.cells.push(Cell { key, valid, sums: [Acc::default(); MAX_AGGS] });
        self.cells.last_mut().map(|cell| &mut cell.sums)
    }
}

/// The groups of one fact in every arm.
#[derive(Debug)]
pub(crate) struct Groups<K>(Vec<CellTable<K>>);

impl<K: Copy> Groups<K> {
    /// Tables that grow within a budget, and that budget.
    pub(crate) fn growing(arms: usize, limit: u64) -> Option<(Self, Budget)> {
        let left = limit.checked_sub((arms * FIRST_CELLS * size_of::<Cell<K>>()) as u64)?;
        Some((Self((0..arms).map(|_| CellTable::growing()).collect()), Budget { left }))
    }

    pub(crate) fn fixed(arms: usize, limit: usize) -> Self {
        Self((0..arms).map(|_| CellTable::fixed(limit)).collect())
    }

    /// Adds a row to each arm that others roll up from, unless a key that the arm needs is null.
    #[inline]
    pub(crate) fn add(
        &mut self,
        shape: &StreamShape,
        keys: &impl KeyReader<K>,
        row: &InputRow<K>,
        mut budget: Option<&mut Budget>,
    ) -> Result<(), Stop> {
        for &arm in &shape.roots {
            let needs = &shape.arms[arm];
            if row.valid & needs.not_null == needs.not_null {
                let sums = self.0[arm]
                    .sums_of(keys, row.key, row.valid & needs.keys, shape.varying(), budget.as_deref_mut())
                    .ok_or(Stop::Full)?;
                shape.folding.add(sums, row.takes, &row.scores)?;
            }
        }
        Ok(())
    }

    /// Fills the arms whose groups follow from those of another arm.
    pub(crate) fn roll_up(
        &mut self,
        shape: &StreamShape,
        keys: &impl KeyReader<K>,
        mut budget: Option<&mut Budget>,
    ) -> Result<(), Stop> {
        for &(child, parent) in &shape.children {
            let needs = &shape.arms[child];
            let [from, to] = self.0.get_disjoint_mut([parent, child]).map_err(|_| Stop::Full)?;
            for cell in from.cells.iter().filter(|cell| cell.valid & needs.not_null == needs.not_null) {
                let sums = to
                    .sums_of(keys, cell.key, cell.valid & needs.keys, shape.varying(), budget.as_deref_mut())
                    .ok_or(Stop::Full)?;
                shape.folding.merge(sums, &cell.sums)?;
            }
        }
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        self.count(u32::MAX)
    }

    /// The groups of the arms in the mask.
    pub(crate) fn count(&self, arms: u32) -> usize {
        self.0.iter().enumerate().filter(|&(arm, _)| arms >> arm & 1 != 0).map(|(_, table)| table.cells.len()).sum()
    }

    /// The finished groups, arm by arm.
    pub(crate) fn finished<'a>(&'a self, folding: &'a Folding) -> impl Iterator<Item = StreamRow<K>> + 'a {
        self.0.iter().enumerate().flat_map(move |(arm, table)| {
            table.cells.iter().map(move |cell| {
                let (values, values_valid) = folding.finish(&cell.sums);
                StreamRow { arm: arm as u8, key: cell.key, key_valid: cell.valid, values, values_valid }
            })
        })
    }

    pub(crate) fn reset(&mut self) {
        self.0.iter_mut().for_each(CellTable::reset);
    }
}
