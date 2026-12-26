//! Live C-ABI exports for `src/agg/group/int.h`, replacing `src/agg/group/summary.c` (139 LOC).

use crate::agg::exec::group::compact_emit::group_compact_bytes;
use crate::agg::exec::group::rec::group_bulk_bytes;
use crate::r3_apv_ffi::ht_spill::{sift_gspill_bytes, sift_gspill_nparts, sift_gspill_puts};
use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_agg_group::filter::next_occupied_ctrl;

use crate::agg::exec::abi::vec::{
    CSiftAggSlot64, CSiftSaltedHT, CSiftTwoLevelHT, SIFT_TWOLEVEL_BUCKETS,
};
use crate::agg::exec::hash::twolevel::sift_tlht_bytes;

use crate::agg::exec::abi::agg::{CAggSet, CSiftAggGroup};
use crate::agg::exec::{
    abi::agg::CSiftAggBudget,
    common::{budget_update, ht_bytes},
    consts::{SIFT_AMEM_DIST, SIFT_AMEM_GROUP},
};

use crate::agg::exec::leaf::sift_distinct_stats;
use crate::agg::exec::spill::group::{
    sift_rs_group_dist_bytes as group_dist_bytes,
    sift_rs_group_dist_live_bytes as group_dist_live_bytes,
};
use crate::agg::exec::spill::rows::sift_rs_group_rows_stats as group_rows_stats;

#[inline]
unsafe fn set_bytes(set: &CAggSet) -> u64 {
    let tlht: *const CSiftTwoLevelHT = set.tlht;
    if !tlht.is_null() {
        // SAFETY: `tlht` is a valid `CSiftTwoLevelHT`.
        unsafe { sift_tlht_bytes(tlht) }
    } else {
        ht_bytes(&set.ht)
    }
}

/// Returns peak/current group memory bytes (`sift_agg_group_bytes`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_bytes(g_raw: *const c_void) -> u64 {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &*g_raw.cast::<CSiftAggGroup>() };
    // SAFETY: reads read-only accounting fields.
    let mut bytes = unsafe { group_bulk_bytes(g_raw) + group_dist_bytes(g_raw) };
    let nsets = g.nsets as usize;
    for s in 0..nsets {
        // SAFETY: `g.set` covers `g.nsets` entries.
        let set = unsafe { &*g.set.add(s) };
        if set.nk > 0 {
            // SAFETY: reads table and compact bytes.
            bytes += unsafe { set_bytes(set) + group_compact_bytes(ptr::from_ref(set).cast()) };
        }
    }
    g.peak_bytes.max(bytes)
}

/// Returns the group budget (`sift_agg_group_budget`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_budget(g_raw: *const c_void) -> u64 {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let b = unsafe { (*g_raw.cast::<CSiftAggGroup>()).budget };
    if b == u64::MAX { 0 } else { b }
}

/// Attaches a shared execution memory budget (`sift_agg_group_set_budget`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`; `exec_budget` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_set_budget(
    g_raw: *mut c_void,
    exec_budget: *mut CSiftAggBudget,
) {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    let cur = g.exec_budget;
    if exec_budget.is_null() || cur == exec_budget {
        return;
    }
    // SAFETY: releases tracked bytes from old budget and binds new budget.
    unsafe {
        budget_update(cur, SIFT_AMEM_GROUP, &mut g.tracked_group, 0);
        budget_update(cur, SIFT_AMEM_DIST, &mut g.tracked_dist, 0);
    }
    g.exec_budget = exec_budget;
    // SAFETY: refreshes peak tracking against new budget.
    unsafe { group_note_peak(g_raw) };
}

/// Returns the attached execution memory budget (`sift_agg_group_exec_budget`).
///
/// # Safety
/// `g_raw` must be null or a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_exec_budget(g_raw: *mut c_void) -> *mut CSiftAggBudget {
    if g_raw.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: `g_raw` points to a valid `SiftAggGroup`.
        unsafe { (*g_raw.cast::<CSiftAggGroup>()).exec_budget }
    }
}

/// Updates peak and live tracked group & distinct memory (`group_note_peak`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn group_note_peak(g_raw: *mut c_void) {
    // SAFETY: reads accounting totals before taking `&mut CSiftAggGroup`.
    let mut grp = unsafe { group_bulk_bytes(g_raw) };
    // SAFETY: reads live distinct bytes.
    let dist = unsafe { group_dist_live_bytes(g_raw) };
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    let nsets = g.nsets as usize;
    for s in 0..nsets {
        // SAFETY: `g.set` covers `g.nsets` entries.
        let set = unsafe { &*g.set.add(s) };
        if set.nk > 0 {
            // SAFETY: reads table and compact bytes.
            grp += unsafe { set_bytes(set) + group_compact_bytes(ptr::from_ref(set).cast()) };
        }
    }
    if dist > g.dist_peak_bytes {
        g.dist_peak_bytes = dist;
    }
    let cur = grp + g.dist_peak_bytes.max(dist);
    if cur > g.peak_bytes {
        g.peak_bytes = cur;
    }
    let eb = g.exec_budget;
    // SAFETY: updates tracked group and distinct budgets.
    unsafe {
        budget_update(eb, SIFT_AMEM_GROUP, &mut g.tracked_group, grp);
        budget_update(eb, SIFT_AMEM_DIST, &mut g.tracked_dist, dist);
    }
}

/// Updates distinct peak and live budget (`group_dist_note_peak`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
pub unsafe extern "C" fn group_dist_note_peak(g_raw: *mut c_void) {
    // SAFETY: reads live distinct bytes before taking `&mut CSiftAggGroup`.
    let cur = unsafe { group_dist_live_bytes(g_raw) };
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &mut *g_raw.cast::<CSiftAggGroup>() };
    if cur > g.dist_peak_bytes {
        g.dist_peak_bytes = cur;
    }
    let eb = g.exec_budget;
    // SAFETY: updates tracked distinct budget.
    unsafe { budget_update(eb, SIFT_AMEM_DIST, &mut g.tracked_dist, cur) };
}

/// Collects spill record and byte counts (`sift_agg_group_spill_stats`).
///
/// # Safety
/// `g_raw`, `puts`, and `bytes` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_spill_stats(
    g_raw: *const c_void,
    puts: *mut u64,
    bytes: *mut u64,
) {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &*g_raw.cast::<CSiftAggGroup>() };
    let mut p = g.dist_spill_puts;
    let mut b = g.dist_spill_bytes;
    let nsets = g.nsets as usize;
    for s in 0..nsets {
        // SAFETY: `g.set` covers `g.nsets` entries.
        let set = unsafe { &*g.set.add(s) };
        let dist = set.dstate.dist.cast_const();
        if !dist.is_null() {
            // SAFETY: reads distinct stats.
            let st = unsafe { &*sift_distinct_stats(dist) };
            p += st.spilled_records;
            b += st.spilled_bytes;
        }
        let sp = set.spill.cast_const();
        if !sp.is_null() {
            // SAFETY: reads group spill stats.
            p += u64::from(unsafe { sift_gspill_puts(sp) });
            // SAFETY: reads group spill bytes.
            b += unsafe { sift_gspill_bytes(sp) };
        }
    }
    // SAFETY: writes outputs and folds `group_rows_stats`.
    unsafe {
        *puts = p;
        *bytes = b;
        group_rows_stats(g_raw, puts, bytes);
    }
}

/// Counts total spill partitions (`sift_agg_group_spill_parts`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_spill_parts(g_raw: *const c_void) -> u64 {
    // SAFETY: caller guarantees `g_raw` points to a valid `SiftAggGroup`.
    let g = unsafe { &*g_raw.cast::<CSiftAggGroup>() };
    let mut parts = g.dist_spill_parts;
    let nsets = g.nsets as usize;
    for s in 0..nsets {
        // SAFETY: `g.set` covers `g.nsets` entries.
        let set = unsafe { &*g.set.add(s) };
        let dist = set.dstate.dist.cast_const();
        if !dist.is_null() {
            // SAFETY: reads distinct passes.
            parts += u64::from(unsafe { (*sift_distinct_stats(dist)).passes });
        }
        let sp = set.spill.cast_const();
        if !sp.is_null()
            // SAFETY: checks `sift_gspill_puts(sp) > 0`.
            && unsafe { sift_gspill_puts(sp) } > 0
        {
            // SAFETY: reads spill partition count.
            parts += u64::from(unsafe { sift_gspill_nparts(sp) });
        }
    }
    parts
}

/// Returns the EXPLAIN execution mode label (`sift_agg_group_mode`).
///
/// # Safety
/// `g_raw` must be a valid `SiftAggGroup *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_group_mode(g_raw: *const c_void) -> *const c_char {
    // SAFETY: caller guarantees `g_raw` and `g->spec` are valid.
    let (g, spec) = unsafe {
        let g = &*g_raw.cast::<CSiftAggGroup>();
        (g, &*g.spec)
    };
    if spec.nkeys == 0 {
        c"Global accumulator".as_ptr()
    } else if g.used_twolevel {
        c"Two-level hash table".as_ptr()
    } else {
        c"Hash table".as_ptr()
    }
}

/// Advances a two-level hash table iterator to the next occupied slot (`sift_rs_group_tlht_next_slot`).
///
/// # Safety
/// `set_raw`, `bht_out`, and `slot_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_group_tlht_next_slot(
    set_raw: *mut c_void,
    bht_out: *mut *const CSiftSaltedHT,
    slot_out: *mut *const CSiftAggSlot64,
) -> bool {
    // SAFETY: caller guarantees `set_raw` and `set->tlht` are valid.
    let (set, tlht) = unsafe {
        let set = &mut *set_raw.cast::<CAggSet>();
        let tlht = &*set.tlht;
        (set, tlht)
    };
    let mut bucket = set.tlht_bucket;
    let mut emit_at = set.emit_at;
    let mut bht: *const CSiftSaltedHT = ptr::null();
    while (bucket as usize) < SIFT_TWOLEVEL_BUCKETS {
        if tlht.bucket_init[bucket as usize] {
            let cand: *const CSiftSaltedHT = &tlht.buckets[bucket as usize];
            // SAFETY: `cand` is an initialized bucket hash table with `ctrl[..capacity]`.
            let found = unsafe {
                let ctrl = slice::from_raw_parts((*cand).ctrl, (*cand).capacity as usize);
                next_occupied_ctrl(ctrl, emit_at as usize)
            };
            if let Some(next) = found {
                emit_at = next as u64;
                bht = cand;
                break;
            }
        }
        bucket += 1;
        emit_at = 0;
    }
    set.tlht_bucket = bucket;
    set.emit_at = emit_at;
    if bht.is_null() {
        return false;
    }
    set.emit_at = emit_at + 1;
    // SAFETY: `emit_at < (*bht).capacity`; returns `(bht, slot)`.
    unsafe {
        let slot = (*bht).slots.add(emit_at as usize);
        *bht_out = bht;
        *slot_out = slot;
    }
    true
}
