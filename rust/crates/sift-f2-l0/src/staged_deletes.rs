//! The deletes a transaction holds back, found by heap address, until they are written.

use core::ops::{Deref, Range};

use sift_alloc::{Budget, BudgetVec, Full};

use crate::l0_stage_algo::{del_htab_cap, del_htab_find, del_htab_insert, del_htab_rebuild, del_htab_remove};
use crate::rows::layout::RowKey;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct StagedDelete {
    pub key: RowKey,
    pub tid: u64,
    /// The address of the new version, when the row was updated.
    pub succ_tid: u64,
    pub xmax: u32,
    pub cmax: u32,
    pub subxid: u32,
    pub is_update: bool,
    written: bool,
}

impl StagedDelete {
    /// A delete of the row at `tid` by (transaction, command, subtransaction).
    pub const fn new(key: RowKey, tid: u64, (xmax, cmax, subxid): (u32, u32, u32)) -> Self {
        Self { key, tid, succ_tid: 0, xmax, cmax, subxid, is_update: false, written: false }
    }

    /// The same with the address of the new version of the row.
    pub const fn replaced_by(self, succ_tid: u64) -> Self {
        Self { succ_tid, is_update: true, ..self }
    }
}

#[derive(Debug)]
pub struct StagedDeletes {
    dels: BudgetVec<StagedDelete>,
    /// The place of a delete plus one, by its address. Empty after the order of the deletes has changed.
    places: BudgetVec<u32>,
    /// A delete may follow one of a later subtransaction.
    disordered: bool,
}

impl Deref for StagedDeletes {
    type Target = [StagedDelete];

    #[inline]
    fn deref(&self) -> &[StagedDelete] {
        &self.dels
    }
}

impl StagedDeletes {
    pub fn new(budget: &Budget) -> Result<Self, Full> {
        Ok(Self { dels: BudgetVec::new(budget)?, places: BudgetVec::new(budget)?, disordered: false })
    }

    /// Bytes of the deletes and of what finds them.
    pub fn mem_bytes(&self) -> usize {
        self.dels.capacity() * size_of::<StagedDelete>() + self.places.capacity() * size_of::<u32>()
    }

    /// Whether the next delete has every other one placed again.
    pub fn is_index_full(&self) -> bool {
        (self.dels.len() + 1) * 4 > self.places.len() * 3
    }

    #[inline]
    pub fn push(&mut self, del: StagedDelete) -> Result<(), Full> {
        let rebuild = self.is_index_full();
        self.disordered |= self.dels.last().is_some_and(|before| del.subxid < before.subxid);
        self.dels.push(del)?;
        if rebuild {
            return self.reindex().inspect_err(|_| self.dels.truncate(self.dels.len() - 1));
        }
        del_htab_insert(&mut self.places, self.dels.len() - 1, del.tid);
        Ok(())
    }

    pub fn find(&self, tid: u64) -> Option<&StagedDelete> {
        if self.places.is_empty() {
            return self.dels.iter().find(|del| del.tid == tid);
        }
        let at = del_htab_find(&self.places, tid, |at| self.dels[at].tid);
        usize::try_from(at).ok().map(|at| &self.dels[at])
    }

    /// Places every delete again.
    pub fn reindex(&mut self) -> Result<(), Full> {
        let cap = del_htab_cap(self.dels.len() as u32) as usize;
        if self.places.capacity() > 2 * cap {
            self.places.release();
        }
        self.places.clear();
        self.places.resize(cap, 0)?;
        del_htab_rebuild(&mut self.places, self.dels.len(), |at| self.dels[at].tid);
        Ok(())
    }

    /// Gives the deletes of a subtransaction to its parent, or drops them when it has none left.
    pub fn end_sub(&mut self, sub: u32, parent: Option<u32>) -> Result<(), Full> {
        let first = if self.disordered {
            0
        } else {
            self.dels.iter().rposition(|del| del.subxid != sub).map_or(0, |before| before + 1)
        };
        if let Some(parent) = parent {
            self.dels[first..].iter_mut().filter(|del| del.subxid == sub).for_each(|del| del.subxid = parent);
            return Ok(());
        }
        if self.disordered {
            return self.keep(|del| (del.subxid != sub).then_some(*del)).map(|_| ());
        }
        for at in (first..self.dels.len()).rev() {
            if !self.places.is_empty() {
                del_htab_remove(&mut self.places, at, |at| self.dels[at].tid);
            }
            self.dels.truncate(at);
        }
        Ok(())
    }

    /// Keeps the deletes for which `keep` returns one, in their order, and says whether any went.
    pub fn keep(&mut self, mut keep: impl FnMut(&StagedDelete) -> Option<StagedDelete>) -> Result<bool, Full> {
        let before = self.dels.len();
        let mut kept = 0;
        for at in 0..before {
            if let Some(del) = keep(&self.dels[at]) {
                self.dels[kept] = del;
                kept += 1;
            }
        }
        self.dels.truncate(kept);
        if kept < before && !self.places.is_empty() {
            self.reindex()?;
        }
        Ok(kept < before)
    }

    fn reorder(&mut self, sort: impl FnOnce(&mut [StagedDelete])) {
        self.disordered = true;
        self.places.clear();
        sort(&mut self.dels);
    }

    /// Sorts the deletes by address. [`find`](Self::find) reads all of them until [`reindex`](Self::reindex).
    pub fn sort_by_tid(&mut self) {
        self.reorder(|dels| sift_host::sort::sort_by_key(dels, |del| del.tid));
    }

    /// Sorts the deletes by partition key, with the same effect on [`find`](Self::find).
    pub fn sort_by_key(&mut self) {
        self.reorder(sort_by_key);
    }

    pub fn mark_written(&mut self, range: Range<usize>) {
        self.dels[range].iter_mut().for_each(|del| del.written = true);
    }

    pub fn drop_written(&mut self) -> Result<(), Full> {
        self.keep(|del| (!del.written).then_some(*del)).map(|_| ())
    }

    pub fn clear(&mut self) {
        self.dels.clear();
        self.places.clear();
        self.disordered = false;
    }

    /// The deletes sorted by partition key; these stay as they are.
    pub fn sorted_by_key(&self) -> Result<BudgetVec<StagedDelete>, Full> {
        let mut dels = self.dels.beside(self.dels.len(), self.dels.iter().copied())?;
        sort_by_key(&mut dels);
        Ok(dels)
    }
}

fn sort_by_key(dels: &mut [StagedDelete]) {
    let order = |a: &StagedDelete, b: &StagedDelete| a.key.cmp(&b.key).then_with(|| a.tid.cmp(&b.tid));
    if !dels.is_sorted_by(|a, b| order(a, b).is_lt()) {
        sift_host::sort::sort_unstable_by(dels, &mut |a, b| order(a, b));
    }
}
