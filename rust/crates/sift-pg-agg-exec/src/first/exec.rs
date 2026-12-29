use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::c::sift_host_free;
use crate::common::{pg_alloc_bytes, pg_realloc_bytes};
use crate::leaf::{
    sift_r3_first_copy_min_tup, sift_r3_first_free_pg, sift_r3_first_init_pg,
    sift_r3_first_over_budget, sift_r3_first_pass_free_pg, sift_r3_first_pass_new_pg,
    sift_r3_first_row_cx_reset, sift_r3_first_row_hash, sift_r3_first_same_group_held,
    sift_r3_first_sort_next, sift_r3_first_sort_offer, sift_r3_first_sorts_before_held,
    sift_r3_first_spill_put, sift_r3_first_store_tup, sift_r3_first_tstore_end,
    sift_r3_first_tstore_get,
};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::check_interrupts;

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
    tup: *mut sift_abi::handles::MinimalTupleData,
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
    part: [*mut c_void; FIRST_PARTS],
    sort: *mut c_void,
    seq: i64,
    last: *mut sift_abi::handles::MinimalTupleData,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct FirstSpill {
    rows: *mut sift_abi::handles::Tuplestorestate,
    level: i32,
}

#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggFirst {
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgTupleDesc,
    k: CSiftAggFirstKeys,
    budget: u64,
    pg_state: *mut c_void,
    cur: *mut FirstPass,
    pending: *mut FirstSpill,
    npending: usize,
    pending_cap: usize,
    started: bool,
    st: CSiftAggFirstStats,
}

unsafe fn pass_new(f: &mut CSiftAggFirst, level: i32) -> Result<*mut FirstPass, SiftError> {
    unsafe {
        let p_ptr = pg_alloc_bytes(f.cx, size_of::<FirstPass>(), 8, true)?.cast::<FirstPass>();
        let p = &mut *p_ptr;
        p.level = level;
        if let Err(e) = sift_r3_first_pass_new_pg(
            f.cx,
            f.pg_state.cast(),
            &f.k,
            f.budget,
            level == FIRST_MAX_LEVEL,
            &mut p.cx,
            &mut *(&raw mut p.sort).cast(),
        ) {
            sift_host_free(p_ptr);
            return Err(e);
        }
        f.st.passes += 1;
        Ok(p_ptr)
    }
}

unsafe fn pass_free(p: *mut FirstPass) {
    unsafe {
        sift_r3_first_pass_free_pg((*p).cx, (*p).sort.cast());
        sift_host_free(p);
    }
}

#[inline]
unsafe fn tab_insert(tab: *mut FirstEntry, cap: u32, e: FirstEntry) {
    let mask = cap - 1;
    let mut i = e.hash & mask;
    unsafe {
        while !(*tab.add(i as usize)).tup.is_null() {
            i = (i + 1) & mask;
        }
        *tab.add(i as usize) = e;
    }
}

unsafe fn tab_grow(p: &mut FirstPass) -> Result<(), SiftError> {
    let ncap = (p.cap * 2).max(FIRST_MIN_CAP);
    unsafe {
        let n = pg_alloc_bytes(p.cx, (ncap as usize) * size_of::<FirstEntry>(), 8, true)?
            .cast::<FirstEntry>();
        for &e in sift_pg_base::guard::opt_slice(p.tab, p.cap as usize) {
            if !e.tup.is_null() {
                tab_insert(n, ncap, e);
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

unsafe fn hash_offer(
    f: &mut CSiftAggFirst,
    p: &mut FirstPass,
    slot: *mut sift_abi::HostSlot,
) -> Result<(), SiftError> {
    unsafe {
        let hash = sift_r3_first_row_hash(f.pg_state.cast(), &f.k, slot, p.level)?;
        let mut found_idx: Option<usize> = None;
        if p.cap > 0 {
            let mask = p.cap - 1;
            let mut i = hash & mask;
            loop {
                let e = *p.tab.add(i as usize);
                if e.tup.is_null() {
                    break;
                }
                if e.hash == hash {
                    let mut same = false;
                    sift_r3_first_same_group_held(f.pg_state.cast(), &f.k, slot, e.tup, &mut same)?;
                    if same {
                        found_idx = Some(i as usize);
                        break;
                    }
                }
                i = (i + 1) & mask;
            }
        }
        if let Some(idx) = found_idx {
            let mut before = false;
            sift_r3_first_sorts_before_held(f.pg_state.cast(), &f.k, slot, &mut before)?;
            if !before {
                return Ok(());
            }
            let new_tup = sift_r3_first_copy_min_tup(p.cx, slot)?;
            let e = &mut *p.tab.add(idx);
            sift_host_free(e.tup);
            e.tup = new_tup;
            return Ok(());
        }
        let over = p.n > 0
            && (sift_r3_first_over_budget(p.cx, slot, p.cap, f.budget)
                || (p.cap as usize) >= PG_MAX_ALLOC_SIZE / size_of::<FirstEntry>() / 4);
        p.full = p.full || over;
        if p.full {
            let part = ((hash >> 24) as usize) % FIRST_PARTS;
            let kb = (f.budget / (1024 * FIRST_PARTS as u64)).clamp(1, FIRST_PART_KB) as i32;
            sift_r3_first_spill_put(f.cx, &mut *(&raw mut p.part[part]).cast(), slot, kb)?;
            f.st.spilled_rows += 1;
            return Ok(());
        }
        if p.cap == 0 || (u64::from(p.n) + 1) * 10 > u64::from(p.cap) * 7 {
            tab_grow(p)?;
        }
        let tup = sift_r3_first_copy_min_tup(p.cx, slot)?;
        tab_insert(p.tab, p.cap, FirstEntry { hash, tup });
        p.n += 1;
        Ok(())
    }
}

unsafe fn pass_offer(
    f: &mut CSiftAggFirst,
    p: &mut FirstPass,
    slot: *mut sift_abi::HostSlot,
) -> Result<(), SiftError> {
    unsafe {
        let res = if !p.sort.is_null() {
            let seq = p.seq;
            p.seq += 1;
            sift_r3_first_sort_offer(f.pg_state.cast(), p.sort.cast(), slot, seq)
        } else {
            hash_offer(f, p, slot)
        };
        sift_r3_first_row_cx_reset(f.pg_state.cast());
        res
    }
}

unsafe fn pass_park_partitions(f: &mut CSiftAggFirst, p: &mut FirstPass) -> Result<(), SiftError> {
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
            *f.pending.add(f.npending) = FirstSpill {
                rows: p.part[i].cast(),
                level: p.level + 1,
            };
            f.npending += 1;
            p.part[i] = ptr::null_mut();
        }
        Ok(())
    }
}

pub unsafe fn sift_rs_agg_first_new(
    cx: *mut HostMemCtx,
    tupdesc: *mut sift_abi::PgTupleDesc,
    keys: *const CSiftAggFirstKeys,
    budget: u64,
) -> Result<*mut CSiftAggFirst, SiftError> {
    unsafe {
        let f_ptr =
            pg_alloc_bytes(cx, size_of::<CSiftAggFirst>(), 8, true)?.cast::<CSiftAggFirst>();
        let f = &mut *f_ptr;
        f.cx = cx;
        f.desc = tupdesc.cast();
        f.k = *keys;
        f.budget = budget;
        sift_r3_first_init_pg(cx, tupdesc.cast(), keys, (&raw mut f.pg_state).cast())?;
        Ok(f_ptr)
    }
}

pub unsafe fn sift_rs_agg_first_offer(
    f_ptr: *mut CSiftAggFirst,
    slot: *mut sift_abi::HostSlot,
) -> Result<(), SiftError> {
    unsafe {
        let f = &mut *f_ptr;
        if f.cur.is_null() {
            f.cur = pass_new(f, 0)?;
        }
        f.st.rows += 1;
        let cur = f.cur;
        pass_offer(f, &mut *cur, slot)
    }
}

pub unsafe fn sift_rs_agg_first_next(
    f_ptr: *mut CSiftAggFirst,
    slot: *mut sift_abi::HostSlot,
) -> Result<bool, SiftError> {
    unsafe {
        let f = &mut *f_ptr;
        if !f.started {
            f.started = true;
            if f.cur.is_null() {
                return Ok(false);
            }
            let cur = f.cur;
            pass_park_partitions(f, &mut *cur)?;
        }
        while !f.cur.is_null() {
            let cur_ptr = f.cur;
            let p = &mut *cur_ptr;
            if !p.sort.is_null() {
                let first_call = p.emit_at == 0;
                p.emit_at = p.emit_at.wrapping_add(1);
                let mut got = false;
                sift_r3_first_sort_next(
                    f.pg_state.cast(),
                    &f.k,
                    p.cx,
                    p.sort.cast(),
                    first_call,
                    &mut p.last,
                    slot,
                    &mut got,
                )?;
                if got {
                    f.st.groups += 1;
                    return Ok(true);
                }
            } else {
                while p.emit_at < p.cap {
                    let idx = p.emit_at as usize;
                    p.emit_at += 1;
                    let tup = (*p.tab.add(idx)).tup;
                    if !tup.is_null() {
                        sift_r3_first_store_tup(tup, slot.cast());
                        f.st.groups += 1;
                        return Ok(true);
                    }
                }
            }
            pass_free(cur_ptr);
            f.cur = ptr::null_mut();
            if f.npending > 0 {
                f.npending -= 1;
                let sp = *f.pending.add(f.npending);
                let next_p = match pass_new(f, sp.level) {
                    Ok(p) => p,
                    Err(e) => {
                        sift_r3_first_tstore_end(sp.rows);
                        return Err(e);
                    }
                };
                let replay = (|| -> Result<(), SiftError> {
                    loop {
                        let (mut sp_slot, mut got) = (ptr::null_mut(), false);
                        sift_r3_first_tstore_get(
                            f.pg_state.cast(),
                            sp.rows,
                            &mut sp_slot,
                            &mut got,
                        )?;
                        if !got {
                            break;
                        }
                        check_interrupts()?;
                        pass_offer(f, &mut *next_p, sp_slot.cast())?;
                    }
                    Ok(())
                })();
                sift_r3_first_tstore_end(sp.rows);
                if let Err(e) = replay.and_then(|()| pass_park_partitions(f, &mut *next_p)) {
                    pass_free(next_p);
                    return Err(e);
                }
                f.cur = next_p;
            }
        }
        Ok(false)
    }
}

pub unsafe fn sift_agg_first_stats(f: *const CSiftAggFirst) -> *const CSiftAggFirstStats {
    unsafe { &(*f).st }
}

pub unsafe fn sift_agg_first_free(f_ptr: *mut CSiftAggFirst) {
    unsafe {
        let f = &mut *f_ptr;
        if !f.cur.is_null() {
            let p = &mut *f.cur;
            for i in 0..FIRST_PARTS {
                if !p.part[i].is_null() {
                    sift_r3_first_tstore_end(p.part[i].cast());
                }
            }
            pass_free(f.cur);
        }
        for i in 0..f.npending {
            sift_r3_first_tstore_end((*f.pending.add(i)).rows);
        }
        if !f.pending.is_null() {
            sift_host_free(f.pending);
        }
        sift_r3_first_free_pg(f.pg_state.cast());
        sift_host_free(f_ptr);
    }
}
