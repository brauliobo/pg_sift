//! Safe dense chunked touched-row table, O(1) open-addressed `u32` hash index,
//! per-subtransaction doubly-linked lists, and spill-trigger state machine
//! (`src/table/f2/lock/touched.c` / `flip4_table_f2/lock_touched.rs`).
//!
//! Parameterized over [`TouchedStorage`] so the FFI layer can back chunks and
//! hash-index arrays directly in PostgreSQL's `sift_rowlock_txn_cx()` with exact
//! `sift_cache_room` / `sift_mem_release_os` accounting while 100% of the
//! algorithmic logic executes under `#![forbid(unsafe_code)]`.

use sift_host::SiftError;
use sift_shm::{RelFileLocator, fmix64};

use crate::lock::spill::{TouchedSpillRec, loc_eq};
use crate::lock::{RowLockKey, SIFT_ESC_PART_ALL};

pub const TOUCHED_INDEXED_AT: usize = 32;
pub const TOUCHED_CHUNK_SHIFT: usize = 9;
pub const TOUCHED_CHUNK: usize = 1 << TOUCHED_CHUNK_SHIFT;
pub const TOUCHED_SPILL_AT: usize = 65_536;
pub const TOP_SUB_TRANSACTION_ID: u32 = 1;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TouchedOwner {
    pub locator: RelFileLocator,
    pub xid: u32,
    pub part_id: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TouchedRowSlot {
    pub tid: u64,
    pub owner: u32,
    pub subxid: u32,
    pub sub_prev: i32,
    pub sub_next: i32,
}

const _: () = assert!(core::mem::size_of::<TouchedRowSlot>() == 24);

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SubList {
    pub sub: u32,
    pub head: i32,
}

#[inline]
pub const fn touched_hash_key(loc: RelFileLocator, tid: u64) -> usize {
    let mixed = tid
        ^ ((loc.rel_number as u64) << 32)
        ^ (loc.db_oid as u64)
        ^ (loc.spc_oid as u64).rotate_left(17);
    fmix64(mixed) as usize
}

/// Abstract backing storage for touched-row chunks and open-addressed hash slots.
pub trait TouchedStorage {
    fn chunk_count(&self) -> usize;
    fn row_at(&self, ci: usize, off: usize) -> TouchedRowSlot;
    fn set_row_at(&mut self, ci: usize, off: usize, slot: TouchedRowSlot);
    fn push_chunk(&mut self) -> Result<(), SiftError>;
    fn ix_len(&self) -> usize;
    fn ix_get(&self, idx: usize) -> u32;
    fn ix_set(&mut self, idx: usize, val: u32);
    fn alloc_ix(&mut self, cap: usize) -> Result<(), SiftError>;
    fn trim_storage(&mut self, ntouched: usize);
    fn reset_cx_gone(&mut self);
}

/// Pure safe in-memory [`TouchedStorage`] for standalone Rust usage and tests.
#[derive(Default, Debug)]
pub struct VecTouchedStorage {
    chunks: Vec<Box<[TouchedRowSlot]>>,
    ix: Vec<u32>,
}

impl TouchedStorage for VecTouchedStorage {
    #[inline]
    fn chunk_count(&self) -> usize {
        self.chunks.len()
    }
    #[inline]
    fn row_at(&self, ci: usize, off: usize) -> TouchedRowSlot {
        self.chunks[ci][off]
    }
    #[inline]
    fn set_row_at(&mut self, ci: usize, off: usize, slot: TouchedRowSlot) {
        self.chunks[ci][off] = slot;
    }
    fn push_chunk(&mut self) -> Result<(), SiftError> {
        self.chunks
            .push(vec![TouchedRowSlot::default(); TOUCHED_CHUNK].into_boxed_slice());
        Ok(())
    }
    #[inline]
    fn ix_len(&self) -> usize {
        self.ix.len()
    }
    #[inline]
    fn ix_get(&self, idx: usize) -> u32 {
        self.ix[idx]
    }
    #[inline]
    fn ix_set(&mut self, idx: usize, val: u32) {
        self.ix[idx] = val;
    }
    fn alloc_ix(&mut self, cap: usize) -> Result<(), SiftError> {
        self.ix = vec![0u32; cap];
        Ok(())
    }
    fn trim_storage(&mut self, ntouched: usize) {
        let keep = ntouched.div_ceil(TOUCHED_CHUNK);
        self.chunks.truncate(keep);
        if ntouched == 0 {
            let _ = core::mem::take(&mut self.chunks);
            let _ = core::mem::take(&mut self.ix);
        }
    }
    fn reset_cx_gone(&mut self) {
        let _ = core::mem::take(&mut self.chunks);
        let _ = core::mem::take(&mut self.ix);
    }
}

/// Generic safe touched-row table parameterized by chunk/index storage `S`.
#[derive(Default, Debug)]
pub struct TouchedCore<S: TouchedStorage> {
    pub storage: S,
    pub ntouched: usize,
    pub nstaged: u32,
    pub owners: Vec<TouchedOwner>,
    pub last_owner: usize,
    pub subs: Vec<SubList>,
}

impl<S: TouchedStorage> TouchedCore<S> {
    pub fn with_storage(storage: S) -> Self {
        Self {
            storage,
            ntouched: 0,
            nstaged: 0,
            owners: Vec::new(),
            last_owner: 0,
            subs: Vec::new(),
        }
    }

    #[inline]
    pub fn row_at(&self, i: usize) -> TouchedRowSlot {
        self.storage
            .row_at(i >> TOUCHED_CHUNK_SHIFT, i & (TOUCHED_CHUNK - 1))
    }

    #[inline]
    fn set_row_at(&mut self, i: usize, slot: TouchedRowSlot) {
        self.storage
            .set_row_at(i >> TOUCHED_CHUNK_SHIFT, i & (TOUCHED_CHUNK - 1), slot);
    }

    #[inline]
    pub fn key_of(&self, r: TouchedRowSlot) -> RowLockKey {
        RowLockKey::new(self.owners[r.owner as usize].locator, r.tid)
    }

    #[inline]
    pub fn rec_at(&self, i: usize) -> TouchedSpillRec {
        let r = self.row_at(i);
        let o = &self.owners[r.owner as usize];
        TouchedSpillRec {
            key: RowLockKey::new(o.locator, r.tid),
            part_id: o.part_id,
            xid: o.xid,
            subxid: r.subxid,
        }
    }

    #[inline]
    fn row_hash(&self, i: usize) -> usize {
        let r = self.row_at(i);
        touched_hash_key(self.owners[r.owner as usize].locator, r.tid)
    }

    #[inline]
    fn same(&self, i: usize, key: &RowLockKey, xid: u32) -> bool {
        let r = self.row_at(i);
        let o = &self.owners[r.owner as usize];
        o.xid == xid && r.tid == key.tid && loc_eq(o.locator, key.locator)
    }

    fn owner_of(&mut self, loc: RelFileLocator, part_id: u64, xid: u32) -> u32 {
        if let Some(o) = self.owners.get(self.last_owner)
            && o.part_id == part_id
            && o.xid == xid
            && loc_eq(o.locator, loc)
        {
            return self.last_owner as u32;
        }
        for (idx, o) in self.owners.iter().enumerate() {
            if o.part_id == part_id && o.xid == xid && loc_eq(o.locator, loc) {
                self.last_owner = idx;
                return idx as u32;
            }
        }
        let idx = self.owners.len();
        self.owners.push(TouchedOwner {
            locator: loc,
            xid,
            part_id,
        });
        self.last_owner = idx;
        idx as u32
    }

    fn ix_put(&mut self, i: usize) {
        let mask = self.storage.ix_len() - 1;
        let mut p = self.row_hash(i) & mask;
        while self.storage.ix_get(p) != 0 {
            p = (p + 1) & mask;
        }
        self.storage.ix_set(p, (i + 1) as u32);
    }

    fn ix_slot_of(&self, i: usize) -> usize {
        let mask = self.storage.ix_len() - 1;
        let target = (i + 1) as u32;
        let mut p = self.row_hash(i) & mask;
        while self.storage.ix_get(p) != target {
            p = (p + 1) & mask;
        }
        p
    }

    fn ix_delete_slot(&mut self, p: usize) {
        let mask = self.storage.ix_len() - 1;
        let mut i = p;
        let mut j = p;
        loop {
            self.storage.ix_set(i, 0);
            loop {
                j = (j + 1) & mask;
                let entry = self.storage.ix_get(j);
                if entry == 0 {
                    return;
                }
                let home = self.row_hash((entry - 1) as usize) & mask;
                let in_interval = if i <= j {
                    i < home && home <= j
                } else {
                    i < home || home <= j
                };
                if !in_interval {
                    break;
                }
            }
            let val = self.storage.ix_get(j);
            self.storage.ix_set(i, val);
            i = j;
        }
    }

    fn reindex(&mut self, n: usize) -> Result<(), SiftError> {
        let cap = (n * 2).max(128).next_power_of_two();
        self.storage.alloc_ix(cap)?;
        for i in 0..self.ntouched {
            self.ix_put(i);
        }
        Ok(())
    }

    pub fn lookup(&self, key: &RowLockKey, xid: u32) -> Option<usize> {
        let cap = self.storage.ix_len();
        if cap == 0 {
            for i in 0..self.ntouched {
                if self.same(i, key, xid) {
                    return Some(i);
                }
            }
            return None;
        }
        let mask = cap - 1;
        let mut p = touched_hash_key(key.locator, key.tid) & mask;
        loop {
            let slot = self.storage.ix_get(p);
            if slot == 0 {
                return None;
            }
            let idx = (slot - 1) as usize;
            if self.same(idx, key, xid) {
                return Some(idx);
            }
            p = (p + 1) & mask;
        }
    }

    pub fn find_sub(&self, sub: u32) -> Option<usize> {
        self.subs.iter().rposition(|s| s.sub == sub)
    }

    fn ensure_sub(&mut self, sub: u32) -> usize {
        if let Some(pos) = self.find_sub(sub) {
            return pos;
        }
        let mut at = self.subs.len();
        while at > 0 && self.subs[at - 1].sub > sub {
            at -= 1;
        }
        self.subs.insert(at, SubList { sub, head: -1 });
        at
    }

    fn link_front(&mut self, sub_pos: usize, idx: usize) {
        let old_head = self.subs[sub_pos].head;
        let mut row = self.row_at(idx);
        row.sub_prev = -1;
        row.sub_next = old_head;
        self.set_row_at(idx, row);
        if old_head >= 0 {
            let mut oh = self.row_at(old_head as usize);
            oh.sub_prev = idx as i32;
            self.set_row_at(old_head as usize, oh);
        }
        self.subs[sub_pos].head = idx as i32;
    }

    fn unlink(&mut self, idx: usize) {
        let r = self.row_at(idx);
        if r.sub_prev >= 0 {
            let mut p = self.row_at(r.sub_prev as usize);
            p.sub_next = r.sub_next;
            self.set_row_at(r.sub_prev as usize, p);
        } else if let Some(sp) = self.find_sub(r.subxid) {
            self.subs[sp].head = r.sub_next;
        }
        if r.sub_next >= 0 {
            let mut n = self.row_at(r.sub_next as usize);
            n.sub_prev = r.sub_prev;
            self.set_row_at(r.sub_next as usize, n);
        }
    }

    fn relink_moved(&mut self, idx: usize) {
        let r = self.row_at(idx);
        if r.sub_prev >= 0 {
            let mut p = self.row_at(r.sub_prev as usize);
            p.sub_next = idx as i32;
            self.set_row_at(r.sub_prev as usize, p);
        } else if let Some(sp) = self.find_sub(r.subxid) {
            self.subs[sp].head = idx as i32;
        }
        if r.sub_next >= 0 {
            let mut n = self.row_at(r.sub_next as usize);
            n.sub_prev = idx as i32;
            self.set_row_at(r.sub_next as usize, n);
        }
    }

    pub fn should_spill(&self, sub: u32) -> bool {
        self.ntouched >= TOUCHED_SPILL_AT
            && self.subs.len() == 1
            && self.subs[0].sub == TOP_SUB_TRANSACTION_ID
            && sub == TOP_SUB_TRANSACTION_ID
            && self.nstaged == 0
    }

    pub fn take_spill_batch(&mut self) -> Vec<TouchedSpillRec> {
        let mut batch = Vec::with_capacity(self.ntouched);
        for i in 0..self.ntouched {
            batch.push(self.rec_at(i));
        }
        self.ntouched = 0;
        if let Some(first) = self.subs.first_mut() {
            first.head = -1;
        }
        self.trim();
        batch
    }

    pub fn restore_spill_batch(&mut self, batch: Vec<TouchedSpillRec>) {
        self.reset();
        for rec in batch {
            let _ = self.insert_unchecked(rec);
        }
    }

    pub fn next_growth_room(&self) -> usize {
        let n = self.ntouched + 1;
        let mut need = 0usize;
        if self.ntouched >= self.storage.chunk_count() * TOUCHED_CHUNK {
            need += TOUCHED_CHUNK * core::mem::size_of::<TouchedRowSlot>();
        }
        let ixcap = self.storage.ix_len();
        if (ixcap == 0 && n >= TOUCHED_INDEXED_AT) || (ixcap != 0 && n * 4 > ixcap * 3) {
            let cap = (n * 2).max(128).next_power_of_two();
            need += cap * core::mem::size_of::<u32>();
        }
        need
    }

    pub fn insert_unchecked(&mut self, rec: TouchedSpillRec) -> Result<(), SiftError> {
        let n = self.ntouched + 1;
        if self.ntouched >= self.storage.chunk_count() * TOUCHED_CHUNK {
            self.storage.push_chunk()?;
        }
        let ixcap = self.storage.ix_len();
        if (ixcap == 0 && n >= TOUCHED_INDEXED_AT) || (ixcap != 0 && n * 4 > ixcap * 3) {
            self.reindex(n)?;
        }
        let owner = self.owner_of(rec.key.locator, rec.part_id, rec.xid);
        let idx = self.ntouched;
        self.set_row_at(
            idx,
            TouchedRowSlot {
                tid: rec.key.tid,
                owner,
                subxid: rec.subxid,
                sub_prev: -1,
                sub_next: -1,
            },
        );
        let sub_pos = self.ensure_sub(rec.subxid);
        self.link_front(sub_pos, idx);
        if self.storage.ix_len() != 0 {
            self.ix_put(idx);
        }
        if rec.part_id == SIFT_ESC_PART_ALL {
            self.nstaged = self.nstaged.saturating_add(1);
        }
        self.ntouched = n;
        Ok(())
    }

    pub fn remove(&mut self, idx: usize) -> i32 {
        let last = self.ntouched - 1;
        self.unlink(idx);
        let owner_idx = self.row_at(idx).owner as usize;
        if self.owners[owner_idx].part_id == SIFT_ESC_PART_ALL {
            self.nstaged = self.nstaged.saturating_sub(1);
        }
        if self.storage.ix_len() != 0 {
            let slot = self.ix_slot_of(idx);
            self.ix_delete_slot(slot);
        }
        if idx != last {
            if self.storage.ix_len() != 0 {
                let last_slot = self.ix_slot_of(last);
                self.storage.ix_set(last_slot, (idx + 1) as u32);
            }
            let moved = self.row_at(last);
            self.set_row_at(idx, moved);
            self.relink_moved(idx);
            self.ntouched = last;
            last as i32
        } else {
            self.ntouched = last;
            -1
        }
    }

    pub fn collect_staged_tids(&self, loc: RelFileLocator, dst: &mut [u64]) -> u32 {
        let mut n = 0usize;
        for i in 0..self.ntouched {
            let r = self.row_at(i);
            let o = &self.owners[r.owner as usize];
            if o.part_id == SIFT_ESC_PART_ALL && loc_eq(o.locator, loc) {
                if n < dst.len() {
                    dst[n] = r.tid;
                }
                n += 1;
            }
        }
        n.min(dst.len()) as u32
    }

    pub fn collect_sub_of(&self, loc: RelFileLocator, part_id: u64, sub: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut cur = self.find_sub(sub).map(|p| self.subs[p].head).unwrap_or(-1);
        while cur >= 0 {
            let r = self.row_at(cur as usize);
            let o = &self.owners[r.owner as usize];
            if loc_eq(o.locator, loc) && (part_id == SIFT_ESC_PART_ALL || o.part_id == part_id) {
                out.push(cur as u32);
            }
            cur = r.sub_next;
        }
        out.sort_unstable_by(|a, b| b.cmp(a));
        out
    }

    pub fn promote_sub(&mut self, sub: u32, parent: u32) -> Vec<TouchedSpillRec> {
        if self.subs.last().is_none_or(|s| s.sub != sub) {
            return Vec::new();
        }
        let head = self.subs.last().map(|s| s.head).unwrap_or(-1);
        let mut out = Vec::new();
        let mut cur = head;
        let mut tail = -1i32;
        while cur >= 0 {
            let idx = cur as usize;
            out.push(self.rec_at(idx));
            let mut r = self.row_at(idx);
            let next = r.sub_next;
            r.subxid = parent;
            self.set_row_at(idx, r);
            tail = cur;
            cur = next;
        }
        let nsubs = self.subs.len();
        if nsubs >= 2 && self.subs[nsubs - 2].sub == parent {
            let above_head = self.subs[nsubs - 2].head;
            if tail >= 0 {
                let mut tr = self.row_at(tail as usize);
                tr.sub_next = above_head;
                self.set_row_at(tail as usize, tr);
                if above_head >= 0 {
                    let mut ar = self.row_at(above_head as usize);
                    ar.sub_prev = tail;
                    self.set_row_at(above_head as usize, ar);
                }
                self.subs[nsubs - 2].head = head;
            }
            self.subs.pop();
        } else if let Some(last) = self.subs.last_mut() {
            last.sub = parent;
        }
        out
    }

    pub fn sub_close(&mut self, sub: u32) {
        if self.subs.last().is_some_and(|s| s.sub == sub) {
            debug_assert!(self.subs.last().is_some_and(|s| s.head < 0));
            self.subs.pop();
        }
    }

    pub fn trim(&mut self) {
        self.storage.trim_storage(self.ntouched);
    }

    pub fn reset(&mut self) {
        self.ntouched = 0;
        self.nstaged = 0;
        self.trim();
        let _ = core::mem::take(&mut self.owners);
        self.last_owner = 0;
        let _ = core::mem::take(&mut self.subs);
    }

    pub fn cx_gone(&mut self) {
        self.storage.reset_cx_gone();
        let _ = core::mem::take(&mut self.owners);
        let _ = core::mem::take(&mut self.subs);
        self.ntouched = 0;
        self.nstaged = 0;
        self.last_owner = 0;
    }
}
