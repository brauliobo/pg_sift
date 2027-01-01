use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::c::sift_host_free;
use crate::common::{pg_alloc_bytes, pg_realloc_bytes};
use crate::leaf::{
    sift_r3_first_copy_min_tup, sift_r3_first_free_pg, sift_r3_first_init_pg, sift_r3_first_over_budget,
    sift_r3_first_pass_free_pg, sift_r3_first_pass_new_pg, sift_r3_first_row_cx_reset, sift_r3_first_row_hash,
    sift_r3_first_same_group_held, sift_r3_first_sort_next, sift_r3_first_sort_offer, sift_r3_first_sorts_before_held,
    sift_r3_first_spill_put, sift_r3_first_store_tup, sift_r3_first_tstore_end, sift_r3_first_tstore_get,
};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::{FirstPgState, SiftBlockSort};
use sift_abi::{HostMemCtx, HostSlot, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;
use sift_pg_base::sys::pg::Tuplestorestate;

const FIRST_PARTS: usize = 16;
const FIRST_MAX_LEVEL: i32 = 4;
const FIRST_MIN_CAP: u32 = 64;
const FIRST_PART_KB: u64 = 8;
const SIFT_AGG_FIRST_MAX_COLS: usize = 32;

/// C-ABI mirror of `SiftAggFirstKeys` (size 1196).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFirstKeys {
    pub nkey: i32,
    pub key_att: [i16; SIFT_AGG_FIRST_MAX_COLS],
    pub key_eqop: [u32; SIFT_AGG_FIRST_MAX_COLS],
    pub key_coll: [u32; SIFT_AGG_FIRST_MAX_COLS],
    pub key_sortop: [u32; SIFT_AGG_FIRST_MAX_COLS],
    pub key_nulls_first: [bool; SIFT_AGG_FIRST_MAX_COLS],
    pub nord: i32,
    pub ord_att: [i16; SIFT_AGG_FIRST_MAX_COLS],
    pub ord_sortop: [u32; SIFT_AGG_FIRST_MAX_COLS],
    pub ord_coll: [u32; SIFT_AGG_FIRST_MAX_COLS],
    pub ord_nulls_first: [bool; SIFT_AGG_FIRST_MAX_COLS],
    pub nsort: i32,
    pub sort_att: [i16; SIFT_AGG_FIRST_MAX_COLS],
    pub sort_op: [u32; SIFT_AGG_FIRST_MAX_COLS],
    pub sort_coll: [u32; SIFT_AGG_FIRST_MAX_COLS],
    pub sort_nulls_first: [bool; SIFT_AGG_FIRST_MAX_COLS],
}
sift_pg_base::from_zeros!(CSiftAggFirstKeys);
impl Default for CSiftAggFirstKeys {
    fn default() -> Self {
        sift_pg_base::zero::FromZeros::new_zeroed()
    }
}

/// C-ABI mirror of `SiftAggFirstStats` (size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggFirstStats {
    pub rows: u64,
    pub groups: u64,
    pub spilled_rows: u64,
    pub passes: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct FirstEntry {
    hash: u32,
    tup: *mut sift_pg_base::sys::pg::MinimalTupleData,
}

#[repr(C)]
struct FirstPass {
    cx: *mut HostMemCtx,
    tab: *mut FirstEntry,
    cap: u32,
    n: u32,
    emit_at: u32,
    level: i32,
    full: bool,
    part: [*mut Tuplestorestate; FIRST_PARTS],
    sort: *mut SiftBlockSort,
    seq: i64,
    last: *mut sift_pg_base::sys::pg::MinimalTupleData,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct FirstSpill {
    rows: *mut Tuplestorestate,
    level: i32,
}

#[derive(Debug)]
pub struct First {
    cx: *mut HostMemCtx,
    k: CSiftAggFirstKeys,
    budget: u64,
    pg_state: *mut FirstPgState,
    cur: *mut FirstPass,
    pending: *mut FirstSpill,
    npending: usize,
    pending_cap: usize,
    started: bool,
    st: CSiftAggFirstStats,
}

unsafe fn pass_new(f: &mut First, level: i32) -> Result<*mut FirstPass, SiftError> {
    unsafe {
        let p_ptr = pg_alloc_bytes(f.cx, size_of::<FirstPass>(), 8, true)?.cast::<FirstPass>();
        let p = &mut *p_ptr;
        p.level = level;
        match sift_r3_first_pass_new_pg(&*f.cx, &*f.pg_state, &f.k, f.budget, level == FIRST_MAX_LEVEL) {
            Ok((cx, sort)) => {
                p.cx = cx;
                p.sort = sort;
            }
            Err(e) => {
                sift_host_free(p_ptr);
                return Err(e);
            }
        }
        f.st.passes += 1;
        Ok(p_ptr)
    }
}

unsafe fn pass_free(p: *mut FirstPass) {
    unsafe {
        sift_r3_first_pass_free_pg((*p).cx, (*p).sort);
        sift_host_free(p);
    }
}

#[inline]
fn tab_insert(tab: &mut [FirstEntry], e: FirstEntry) {
    let mask = tab.len() - 1;
    let mut i = e.hash as usize & mask;
    while !tab[i].tup.is_null() {
        i = (i + 1) & mask;
    }
    tab[i] = e;
}

unsafe fn tab_grow(p: &mut FirstPass) -> Result<(), SiftError> {
    let ncap = (p.cap * 2).max(FIRST_MIN_CAP);
    unsafe {
        let n = pg_alloc_bytes(p.cx, (ncap as usize) * size_of::<FirstEntry>(), 8, true)?.cast::<FirstEntry>();
        let table = crate::guard::opt_slice_mut(n, ncap as usize);
        for &e in crate::guard::opt_slice(p.tab, p.cap as usize) {
            if !e.tup.is_null() {
                tab_insert(table, e);
            }
        }
        if !p.tab.is_null() {
            sift_host_free(p.tab);
        }
        p.tab = n;
        p.cap = ncap;
    }
    Ok(())
}

unsafe fn hash_offer(f: &mut First, p: &mut FirstPass, slot: &HostSlot) -> Result<(), SiftError> {
    unsafe {
        let hash = sift_r3_first_row_hash(&*f.pg_state, &f.k, slot, p.level)?;
        let tab = crate::guard::opt_slice_mut(p.tab, p.cap as usize);
        let mut found_idx: Option<usize> = None;
        if p.cap > 0 {
            let mask = p.cap - 1;
            let mut i = hash & mask;
            loop {
                let e = tab[i as usize];
                if e.tup.is_null() {
                    break;
                }
                if e.hash == hash && sift_r3_first_same_group_held(&*f.pg_state, &f.k, slot, e.tup)? {
                    found_idx = Some(i as usize);
                    break;
                }
                i = (i + 1) & mask;
            }
        }
        if let Some(idx) = found_idx {
            if !sift_r3_first_sorts_before_held(&*f.pg_state, &f.k, slot)? {
                return Ok(());
            }
            let new_tup = sift_r3_first_copy_min_tup(&*p.cx, slot)?;
            let e = &mut tab[idx];
            sift_host_free(e.tup);
            e.tup = new_tup;
            return Ok(());
        }
        let over = p.n > 0
            && (sift_r3_first_over_budget(&*p.cx, slot, p.cap, f.budget)
                || (p.cap as usize) >= PG_MAX_ALLOC_SIZE / size_of::<FirstEntry>() / 4);
        p.full = p.full || over;
        if p.full {
            let part = ((hash >> 24) as usize) % FIRST_PARTS;
            let kb = (f.budget / (1024 * FIRST_PARTS as u64)).clamp(1, FIRST_PART_KB) as i32;
            sift_r3_first_spill_put(&*f.cx, &mut p.part[part], slot, kb)?;
            f.st.spilled_rows += 1;
            return Ok(());
        }
        if p.cap == 0 || (u64::from(p.n) + 1) * 10 > u64::from(p.cap) * 7 {
            tab_grow(p)?;
        }
        let tup = sift_r3_first_copy_min_tup(&*p.cx, slot)?;
        tab_insert(crate::guard::opt_slice_mut(p.tab, p.cap as usize), FirstEntry { hash, tup });
        p.n += 1;
        Ok(())
    }
}

unsafe fn pass_offer(f: &mut First, p: &mut FirstPass, slot: &HostSlot) -> Result<(), SiftError> {
    unsafe {
        let res = if !p.sort.is_null() {
            let seq = p.seq;
            p.seq += 1;
            sift_r3_first_sort_offer(&*f.pg_state, &*p.sort, slot, seq)
        } else {
            hash_offer(f, p, slot)
        };
        sift_r3_first_row_cx_reset(&*f.pg_state);
        res
    }
}

unsafe fn pass_park_partitions(f: &mut First, p: &mut FirstPass) -> Result<(), SiftError> {
    unsafe {
        for i in 0..FIRST_PARTS {
            if p.part[i].is_null() {
                continue;
            }
            if f.npending == f.pending_cap {
                let ncap = (f.pending_cap * 2).max(16);
                let ptr = if f.pending.is_null() {
                    pg_alloc_bytes(f.cx, ncap * size_of::<FirstSpill>(), 8, false)?
                } else {
                    pg_realloc_bytes(f.pending.cast(), ncap * size_of::<FirstSpill>())?
                };
                f.pending = ptr.cast();
                f.pending_cap = ncap;
            }
            *f.pending.add(f.npending) = FirstSpill { rows: p.part[i], level: p.level + 1 };
            f.npending += 1;
            p.part[i] = ptr::null_mut();
        }
        Ok(())
    }
}

impl First {
    pub unsafe fn new(
        cx: &HostMemCtx,
        desc: &PgTupleDesc,
        keys: &CSiftAggFirstKeys,
        budget: u64,
    ) -> Result<Self, SiftError> {
        Ok(Self {
            cx: cx.as_ptr(),
            k: *keys,
            budget,
            pg_state: unsafe { sift_r3_first_init_pg(cx, desc, keys)? },
            cur: ptr::null_mut(),
            pending: ptr::null_mut(),
            npending: 0,
            pending_cap: 0,
            started: false,
            st: CSiftAggFirstStats::default(),
        })
    }
    pub unsafe fn offer(&mut self, slot: &HostSlot) -> Result<(), SiftError> {
        unsafe {
            if self.cur.is_null() {
                self.cur = pass_new(self, 0)?;
            }
            self.st.rows += 1;
            let cur = self.cur;
            pass_offer(self, &mut *cur, slot)
        }
    }

    pub unsafe fn next(&mut self, slot: &HostSlot) -> Result<bool, SiftError> {
        unsafe {
            if !self.started {
                self.started = true;
                if self.cur.is_null() {
                    return Ok(false);
                }
                let cur = self.cur;
                pass_park_partitions(self, &mut *cur)?;
            }
            while !self.cur.is_null() {
                let cur_ptr = self.cur;
                let p = &mut *cur_ptr;
                if !p.sort.is_null() {
                    let first_call = p.emit_at == 0;
                    p.emit_at = p.emit_at.wrapping_add(1);
                    if sift_r3_first_sort_next(
                        &*self.pg_state,
                        &self.k,
                        &*p.cx,
                        &*p.sort,
                        first_call,
                        &mut p.last,
                        slot,
                    )? {
                        self.st.groups += 1;
                        return Ok(true);
                    }
                } else {
                    let tab = crate::guard::opt_slice(p.tab, p.cap as usize);
                    while p.emit_at < p.cap {
                        let idx = p.emit_at as usize;
                        p.emit_at += 1;
                        let tup = tab[idx].tup;
                        if !tup.is_null() {
                            sift_r3_first_store_tup(tup, slot);
                            self.st.groups += 1;
                            return Ok(true);
                        }
                    }
                }
                pass_free(cur_ptr);
                self.cur = ptr::null_mut();
                if self.npending > 0 {
                    self.npending -= 1;
                    let sp = *self.pending.add(self.npending);
                    let next_p = match pass_new(self, sp.level) {
                        Ok(p) => p,
                        Err(e) => {
                            sift_r3_first_tstore_end(sp.rows);
                            return Err(e);
                        }
                    };
                    let replay = (|| -> Result<(), SiftError> {
                        while let Some(sp_slot) = sift_r3_first_tstore_get(&*self.pg_state, sp.rows)? {
                            check_interrupts()?;
                            pass_offer(self, &mut *next_p, sp_slot)?;
                        }
                        Ok(())
                    })();
                    sift_r3_first_tstore_end(sp.rows);
                    if let Err(e) = replay.and_then(|()| pass_park_partitions(self, &mut *next_p)) {
                        pass_free(next_p);
                        return Err(e);
                    }
                    self.cur = next_p;
                }
            }
            Ok(false)
        }
    }

    pub fn stats(&self) -> CSiftAggFirstStats {
        self.st
    }

    pub unsafe fn finish(self) -> CSiftAggFirstStats {
        unsafe {
            if !self.cur.is_null() {
                let p = &mut *self.cur;
                for part in p.part {
                    if !part.is_null() {
                        sift_r3_first_tstore_end(part);
                    }
                }
                pass_free(self.cur);
            }
            for spill in crate::guard::opt_slice(self.pending, self.npending) {
                sift_r3_first_tstore_end(spill.rows);
            }
            if !self.pending.is_null() {
                sift_host_free(self.pending);
            }
            sift_r3_first_free_pg(&*self.pg_state);
            self.st
        }
    }
}
