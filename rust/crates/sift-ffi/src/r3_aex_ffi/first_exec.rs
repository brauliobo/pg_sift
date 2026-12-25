//! Live C-ABI replacement for `src/agg/first/first.c` (485 LOC).
//!
//! Hash-based `DISTINCT ON` first-row executor with recursive 16-way tuplestore
//! partitioning and bounded last-level `SiftBlockSort` fallback.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg1_exec_ffi::{alloc_pg_bytes, realloc_pg_bytes};
use crate::c_host::{sift_host_check_interrupts, sift_host_free};
use crate::flip5_agg_exec::PG_MAX_ALLOC_SIZE;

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

impl Default for CSiftAggFirstKeys {
    fn default() -> Self {
        // SAFETY: all fields are zero-valid integers/booleans.
        unsafe { core::mem::zeroed() }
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
    tup: *mut c_void,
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
    last: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct FirstSpill {
    rows: *mut c_void,
    level: i32,
}

/// Opaque PG-context-allocated `SiftAggFirst`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggFirst {
    cx: *mut HostMemCtx,
    desc: *mut c_void,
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

use super::leaf::{
    sift_r3_first_copy_min_tup, sift_r3_first_free_pg, sift_r3_first_init_pg,
    sift_r3_first_over_budget, sift_r3_first_pass_free_pg, sift_r3_first_pass_new_pg,
    sift_r3_first_row_cx_reset, sift_r3_first_row_hash, sift_r3_first_same_group_held,
    sift_r3_first_sort_next, sift_r3_first_sort_offer, sift_r3_first_sorts_before_held,
    sift_r3_first_spill_put, sift_r3_first_store_tup, sift_r3_first_tstore_end,
    sift_r3_first_tstore_get,
};

unsafe fn pass_new(
    f: &mut CSiftAggFirst,
    level: i32,
    out: &mut *mut FirstPass,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates `FirstPass` in `f.cx` and initializes pass context / optional sort.
    unsafe {
        let p_ptr = alloc_pg_bytes(f.cx, size_of::<FirstPass>(), 8, true, err).cast::<FirstPass>();
        if p_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let p = &mut *p_ptr;
        p.level = level;
        let st = sift_r3_first_pass_new_pg(
            f.cx,
            f.pg_state,
            &f.k,
            f.budget,
            level == FIRST_MAX_LEVEL,
            &mut p.cx,
            &mut p.sort,
            err,
        );
        if !st.is_ok() {
            sift_host_free(p_ptr.cast());
            return st;
        }
        f.st.passes += 1;
        *out = p_ptr;
    }
    SiftStatus::Ok
}

unsafe fn pass_free(p: *mut FirstPass) {
    // SAFETY: destroys pass sort/context and frees `p`.
    unsafe {
        sift_r3_first_pass_free_pg((*p).cx, (*p).sort);
        sift_host_free(p.cast());
    }
}

#[inline]
unsafe fn tab_insert(tab: *mut FirstEntry, cap: u32, e: FirstEntry) {
    let mask = cap - 1;
    let mut i = e.hash & mask;
    // SAFETY: load factor < 0.7 guarantees an empty slot.
    unsafe {
        while !(*tab.add(i as usize)).tup.is_null() {
            i = (i + 1) & mask;
        }
        *tab.add(i as usize) = e;
    }
}

unsafe fn tab_grow(p: &mut FirstPass, err: *mut SiftErrBuf) -> SiftStatus {
    let ncap = (p.cap * 2).max(FIRST_MIN_CAP);
    // SAFETY: allocates doubled table in `p.cx`, rehashes entries, frees old table.
    unsafe {
        let n = alloc_pg_bytes(
            p.cx,
            (ncap as usize) * size_of::<FirstEntry>(),
            8,
            true,
            err,
        )
        .cast::<FirstEntry>();
        if n.is_null() {
            return SiftStatus::ErrOom;
        }
        for i in 0..(p.cap as usize) {
            let e = *p.tab.add(i);
            if !e.tup.is_null() {
                tab_insert(n, ncap, e);
            }
        }
        if !p.tab.is_null() {
            sift_host_free(p.tab.cast());
        }
        p.tab = n;
        p.cap = ncap;
    }
    SiftStatus::Ok
}

unsafe fn hash_offer(
    f: &mut CSiftAggFirst,
    p: &mut FirstPass,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hash = 0u32;
    // SAFETY: computes hash of `slot` in `row_cx`.
    let st = unsafe { sift_r3_first_row_hash(f.pg_state, &f.k, slot, p.level, &mut hash, err) };
    if !st.is_ok() {
        return st;
    }
    let mut found_idx: Option<usize> = None;
    if p.cap > 0 {
        let mask = p.cap - 1;
        let mut i = hash & mask;
        loop {
            // SAFETY: `i < p.cap`.
            let e = unsafe { *p.tab.add(i as usize) };
            if e.tup.is_null() {
                break;
            }
            if e.hash == hash {
                let mut same = false;
                // SAFETY: compares `slot` against `e.tup`.
                let st = unsafe {
                    sift_r3_first_same_group_held(f.pg_state, &f.k, slot, e.tup, &mut same, err)
                };
                if !st.is_ok() {
                    return st;
                }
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
        // SAFETY: compares order keys against already-loaded `held` slot.
        let st =
            unsafe { sift_r3_first_sorts_before_held(f.pg_state, &f.k, slot, &mut before, err) };
        if !st.is_ok() || !before {
            return st;
        }
        let mut new_tup = ptr::null_mut();
        // SAFETY: copies minimal tuple into `p.cx`.
        let st = unsafe { sift_r3_first_copy_min_tup(p.cx, slot, &mut new_tup, err) };
        if !st.is_ok() {
            return st;
        }
        // SAFETY: replaces winner tuple and frees old tuple.
        unsafe {
            let e = &mut *p.tab.add(idx);
            sift_host_free(e.tup);
            e.tup = new_tup;
        }
        return SiftStatus::Ok;
    }
    // SAFETY: checks pass memory budget.
    let over = p.n > 0
        && (unsafe { sift_r3_first_over_budget(p.cx, slot, p.cap, f.budget) }
            || (p.cap as usize) >= PG_MAX_ALLOC_SIZE / size_of::<FirstEntry>() / 4);
    p.full = p.full || over;
    if p.full {
        let part = ((hash >> 24) as usize) % FIRST_PARTS;
        let kb = (f.budget / (1024 * FIRST_PARTS as u64)).clamp(1, FIRST_PART_KB) as i32;
        // SAFETY: appends row to partition tuplestore.
        let st = unsafe { sift_r3_first_spill_put(f.cx, &mut p.part[part], slot, kb, err) };
        if st.is_ok() {
            f.st.spilled_rows += 1;
        }
        return st;
    }
    if p.cap == 0 || (u64::from(p.n) + 1) * 10 > u64::from(p.cap) * 7 {
        // SAFETY: grows hash table.
        let st = unsafe { tab_grow(p, err) };
        if !st.is_ok() {
            return st;
        }
    }
    let mut tup = ptr::null_mut();
    // SAFETY: copies minimal tuple into `p.cx`.
    let st = unsafe { sift_r3_first_copy_min_tup(p.cx, slot, &mut tup, err) };
    if !st.is_ok() {
        return st;
    }
    // SAFETY: inserts entry into `p.tab`.
    unsafe { tab_insert(p.tab, p.cap, FirstEntry { hash, tup }) };
    p.n += 1;
    SiftStatus::Ok
}

unsafe fn pass_offer(
    f: &mut CSiftAggFirst,
    p: &mut FirstPass,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = if !p.sort.is_null() {
        let seq = p.seq;
        p.seq += 1;
        // SAFETY: pushes `(slot, seq)` into last-level block sort.
        unsafe { sift_r3_first_sort_offer(f.pg_state, p.sort, slot, seq, err) }
    } else {
        // SAFETY: inserts or spills via pass hash table.
        unsafe { hash_offer(f, p, slot, err) }
    };
    // SAFETY: resets per-row scratch context.
    unsafe { sift_r3_first_row_cx_reset(f.pg_state) };
    st
}

unsafe fn pass_park_partitions(
    f: &mut CSiftAggFirst,
    p: &mut FirstPass,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    for i in 0..FIRST_PARTS {
        if p.part[i].is_null() {
            continue;
        }
        if f.npending == f.pending_cap {
            let ncap = (f.pending_cap * 2).max(16);
            // SAFETY: allocates or grows pending spill stack in `f.cx`.
            let ptr = unsafe {
                if f.pending.is_null() {
                    alloc_pg_bytes(f.cx, ncap * size_of::<FirstSpill>(), 8, false, err)
                } else {
                    realloc_pg_bytes(f.pending.cast(), ncap * size_of::<FirstSpill>(), err)
                }
            };
            if ptr.is_null() {
                return SiftStatus::ErrOom;
            }
            f.pending = ptr.cast();
            f.pending_cap = ncap;
        }
        // SAFETY: LIFO push matches `lcons` order in C.
        unsafe {
            *f.pending.add(f.npending) = FirstSpill {
                rows: p.part[i],
                level: p.level + 1,
            };
        }
        f.npending += 1;
        p.part[i] = ptr::null_mut();
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_first_new`.
///
/// # Safety
/// `tupdesc`, `keys`, `out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_first_new(
    cx: *mut HostMemCtx,
    tupdesc: *mut c_void,
    keys: *const CSiftAggFirstKeys,
    budget: u64,
    out: *mut *mut CSiftAggFirst,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: allocates and initializes `CSiftAggFirst` in `cx`.
    unsafe {
        let f_ptr =
            alloc_pg_bytes(cx, size_of::<CSiftAggFirst>(), 8, true, err).cast::<CSiftAggFirst>();
        if f_ptr.is_null() {
            return SiftStatus::ErrOom;
        }
        let f = &mut *f_ptr;
        f.cx = cx;
        f.desc = tupdesc;
        f.k = *keys;
        f.budget = budget;
        let st = sift_r3_first_init_pg(cx, tupdesc, keys, &mut f.pg_state, err);
        if !st.is_ok() {
            return st;
        }
        *out = f_ptr;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_first_offer`.
///
/// # Safety
/// `f_ptr`, `slot`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_first_offer(
    f_ptr: *mut CSiftAggFirst,
    slot: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: lazily creates pass 0 and offers `slot`.
    unsafe {
        let f = &mut *f_ptr;
        if f.cur.is_null() {
            let mut p = ptr::null_mut();
            let st = pass_new(f, 0, &mut p, err);
            if !st.is_ok() {
                return st;
            }
            f.cur = p;
        }
        f.st.rows += 1;
        let cur = f.cur;
        pass_offer(f, &mut *cur, slot, err)
    }
}

/// Rust entrypoint for `sift_agg_first_next`.
///
/// # Safety
/// `f_ptr`, `slot`, `got_out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_first_next(
    f_ptr: *mut CSiftAggFirst,
    slot: *mut c_void,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: emits surviving distinct groups across current and pending spill passes.
    unsafe {
        let f = &mut *f_ptr;
        if !f.started {
            f.started = true;
            if f.cur.is_null() {
                *got_out = false;
                return SiftStatus::Ok;
            }
            let cur = f.cur;
            let st = pass_park_partitions(f, &mut *cur, err);
            if !st.is_ok() {
                return st;
            }
        }
        while !f.cur.is_null() {
            let cur_ptr = f.cur;
            let p = &mut *cur_ptr;
            if !p.sort.is_null() {
                let first_call = p.emit_at == 0;
                p.emit_at = p.emit_at.wrapping_add(1);
                let mut got = false;
                let st = sift_r3_first_sort_next(
                    f.pg_state,
                    &f.k,
                    p.cx,
                    p.sort,
                    first_call,
                    &mut p.last,
                    slot,
                    &mut got,
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
                if got {
                    f.st.groups += 1;
                    *got_out = true;
                    return SiftStatus::Ok;
                }
            } else {
                while p.emit_at < p.cap {
                    let idx = p.emit_at as usize;
                    p.emit_at += 1;
                    let tup = (*p.tab.add(idx)).tup;
                    if !tup.is_null() {
                        sift_r3_first_store_tup(tup, slot);
                        f.st.groups += 1;
                        *got_out = true;
                        return SiftStatus::Ok;
                    }
                }
            }
            pass_free(cur_ptr);
            f.cur = ptr::null_mut();
            if f.npending > 0 {
                f.npending -= 1;
                let sp = *f.pending.add(f.npending);
                let mut next_p = ptr::null_mut();
                let st = pass_new(f, sp.level, &mut next_p, err);
                if !st.is_ok() {
                    sift_r3_first_tstore_end(sp.rows);
                    return st;
                }
                loop {
                    let mut sp_slot = ptr::null_mut();
                    let mut got = false;
                    let st =
                        sift_r3_first_tstore_get(f.pg_state, sp.rows, &mut sp_slot, &mut got, err);
                    if !st.is_ok() {
                        sift_r3_first_tstore_end(sp.rows);
                        pass_free(next_p);
                        return st;
                    }
                    if !got {
                        break;
                    }
                    let st = sift_host_check_interrupts(err);
                    if !st.is_ok() {
                        sift_r3_first_tstore_end(sp.rows);
                        pass_free(next_p);
                        return st;
                    }
                    let st = pass_offer(f, &mut *next_p, sp_slot, err);
                    if !st.is_ok() {
                        sift_r3_first_tstore_end(sp.rows);
                        pass_free(next_p);
                        return st;
                    }
                }
                sift_r3_first_tstore_end(sp.rows);
                let st = pass_park_partitions(f, &mut *next_p, err);
                if !st.is_ok() {
                    pass_free(next_p);
                    return st;
                }
                f.cur = next_p;
            }
        }
        *got_out = false;
    }
    SiftStatus::Ok
}

/// Returns a pointer to `SiftAggFirst`'s stats block.
///
/// # Safety
/// `f` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_first_stats(
    f: *const CSiftAggFirst,
) -> *const CSiftAggFirstStats {
    // SAFETY: `f` is valid.
    unsafe { &(*f).st }
}

/// Frees `SiftAggFirst` and all open passes/tuplestores/slots.
///
/// # Safety
/// `f_ptr` must be a live `CSiftAggFirst`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_first_free(f_ptr: *mut CSiftAggFirst) {
    // SAFETY: releases active pass, pending tuplestores, and PG helper slots.
    unsafe {
        let f = &mut *f_ptr;
        if !f.cur.is_null() {
            let p = &mut *f.cur;
            for i in 0..FIRST_PARTS {
                if !p.part[i].is_null() {
                    sift_r3_first_tstore_end(p.part[i]);
                }
            }
            pass_free(f.cur);
        }
        for i in 0..f.npending {
            sift_r3_first_tstore_end((*f.pending.add(i)).rows);
        }
        if !f.pending.is_null() {
            sift_host_free(f.pending.cast());
        }
        sift_r3_first_free_pg(f.pg_state);
        sift_host_free(f_ptr.cast());
    }
}
