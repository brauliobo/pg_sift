//! Live Rust C-ABI cutover for `src/agg/group/spill.c` (spill triggers, TLHT, iterators).

use crate::agg::exec::spill::rows_abi::G_BUDGET;
use crate::agg::exec::spill::rows_abi::G_FOLD;
use crate::agg::exec::spill::rows_abi::G_FROZEN;
use crate::agg::exec::spill::rows_abi::G_GEN;
use crate::agg::exec::spill::rows_abi::G_GKEYS;
use crate::agg::exec::spill::rows_abi::G_MAY_OVERFLOW;
use crate::agg::exec::spill::rows_abi::G_MERGE_RAISES;
use crate::agg::exec::spill::rows_abi::G_NDIST;
use crate::agg::exec::spill::rows_abi::G_NSETS;
use crate::agg::exec::spill::rows_abi::G_OWN_RECS;
use crate::agg::exec::spill::rows_abi::G_SPEC;
use crate::agg::exec::spill::rows_abi::G_SPILLED;
use crate::agg::exec::spill::rows_abi::G_TX;
use crate::agg::exec::spill::rows_abi::GDICT_OFF;
use crate::agg::exec::spill::rows_abi::HT_COUNT;
use crate::agg::exec::spill::rows_abi::HT_LOCK_AT;
use crate::agg::exec::spill::rows_abi::SET_HT;
use crate::agg::exec::spill::rows_abi::SET_KIDX;
use crate::agg::exec::spill::rows_abi::SET_NK;
use crate::agg::exec::spill::rows_abi::SET_TLHT;
use crate::agg::exec::spill::rows_abi::SPEC_NAGGS;
use crate::agg::exec::spill::rows_abi::TARENA_CAP;
use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::spill::group::{group_group_bytes, values_reset};
use crate::agg::exec::spill::group_abi::*;

pub use group_batch_chunk_cap as sift_rs_group_batch_chunk_cap;
pub use group_presize_room as sift_rs_group_presize_room;
pub use group_spill_own as sift_rs_group_spill_own;

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_states_spill(g: *const c_void) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe { states_spill_impl(g) }
}

/// # Safety
/// `g`, `set` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_presize_room(
    g: *const c_void,
    set: *const c_void,
    max_presize: u64,
) -> u64 {
    // SAFETY: g and set are valid pointers.
    unsafe {
        let sbytes = SIZEOF_SLOT64 + 1;
        let inline_ext: bool = rd(fp(set, SET_HT), HT_INLINE_EXT);
        let stride: u32 = rd(g, G_STRIDE);
        let per_group = sbytes + if inline_ext { 0 } else { stride as u64 };
        let budget: u64 = rd(g, G_BUDGET);
        let dist_budget: u64 = rd(g, G_DIST_BUDGET);
        let avail = budget.saturating_sub(dist_budget);
        let nsets = (rd::<i32>(g, G_NSETS) as u64).max(1);
        let cap_bytes = if budget == u64::MAX {
            u64::MAX
        } else if states_spill_impl(g) && avail >= 1024 * 1024 {
            (avail * 9 / 16) / nsets
        } else {
            (avail / 4) / nsets
        };
        let fit = if cap_bytes == u64::MAX {
            max_presize.saturating_mul(2)
        } else {
            cap_bytes / per_group
        };
        let max_cap = if fit <= SIFT_HT_MIN_SLOTS as u64 {
            0
        } else {
            prevpower2_32(fit.min(max_presize.saturating_mul(2)) as u32) as u64
        };
        max_cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_mem_begin(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe { sift_r3_sp_mem_begin(g, states_spill_impl(g), err) }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_mem_check(
    g: *mut c_void,
    exact: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let dist_put: *const c_void = rd(g, G_DIST_PUT);
        if !dist_put.is_null() {
            return SiftStatus::Ok;
        }
        sift_r3_sp_mem_check(fpm(g, G_MT), exact, err)
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_spill_own(g: *mut c_void) {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let spec: *const c_void = rd(g, G_SPEC);
        let gkeys: *const c_void = rd(g, G_GKEYS);
        let agen: *const c_void = rd(g, G_GEN);
        let mut values = !gkeys.is_null() || !agen.is_null();
        let naggs: i32 = rd(spec, SPEC_NAGGS);
        for j in 0..naggs {
            values |= is_text_slot(call_at(spec, j));
        }
        if !values || (!agen.is_null() && !states_spill_impl(g)) {
            return;
        }
        wr::<bool>(g, G_OWN_RECS, true);
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            sift_r3_sp_install_own_cbs(set_at_mut(g, s));
        }
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_batch_chunk_cap(g: *const c_void) -> u16 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe { batch_chunk_cap_impl(g) }
}

unsafe fn tlht_eligible(g: *const c_void, set: *const c_void) -> bool {
    // SAFETY: g and set are valid pointers.
    unsafe {
        let budget: u64 = rd(g, G_BUDGET);
        let dist_budget: u64 = rd(g, G_DIST_BUDGET);
        let avail = budget.saturating_sub(dist_budget);
        let inline_ext: bool = rd(fp(set, SET_SHAPE), SHAPE_INLINE_EXT);
        let stride: u32 = rd(g, G_STRIDE);
        let per_slot = SIZEOF_SLOT64 + 1 + if inline_ext { 0 } else { stride as u64 };
        let min_bytes =
            SIFT_TWOLEVEL_BUCKETS as u64 * SIFT_HT_MIN_SLOTS as u64 * per_slot + SIZEOF_TLHT;
        let spec: *const c_void = rd(g, G_SPEC);
        rd::<i32>(g, G_NSETS) == 1
            && rd::<i32>(set, SET_NK) > 0
            && !rd::<bool>(set, SET_WIDE)
            && rd::<u32>(fp(set, SET_HT), HT_LOCK_AT) == 0
            && rd::<*const c_void>(set, SET_CMP).is_null()
            && !rd::<bool>(g, G_OWN_RECS)
            && rd::<i32>(g, G_NDIST) == 0
            && rd::<*const c_void>(g, G_GEN).is_null()
            && !rd::<bool>(g, G_FROZEN)
            && rd::<*const c_void>(g, G_GKEYS).is_null()
            && !rd::<bool>(g, G_MAY_OVERFLOW)
            && !rd::<bool>(g, G_MERGE_RAISES)
            && rd::<i32>(spec, SPEC_PAR_STRATEGY) == 0
            && rd::<*const c_void>(fp(set, SET_SHAPE), SHAPE_FLUSH).is_null()
            && budget != u64::MAX
            && avail >= min_bytes * 2
    }
}

unsafe fn group_try_twolevel(g: *mut c_void, set: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g and set are valid pointers.
    unsafe {
        let budget: u64 = rd(g, G_BUDGET);
        let dist_budget: u64 = rd(g, G_DIST_BUDGET);
        let avail = budget.saturating_sub(dist_budget);
        if !rd::<*const c_void>(set, SET_TLHT).is_null() || !tlht_eligible(g, set) {
            return SiftStatus::Ok;
        }
        let ht = fp(set, SET_HT);
        let count: u32 = rd(ht, HT_COUNT);
        if count < 4096 {
            return SiftStatus::Ok;
        }
        if (count as u64) < SIFT_TWOLEVEL_THRESHOLD as u64 && ht_bytes(ht) < avail / 3 {
            return SiftStatus::Ok;
        }
        let st = sift_r3_sp_tlht_promote(g, set, err);
        if st != SiftStatus::Ok {
            return st;
        }
        wr::<bool>(g, G_USED_TWOLEVEL, true);
        group_note_peak(g);
        SiftStatus::Ok
    }
}

unsafe fn group_spill_twolevel(
    g: *mut c_void,
    set: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g and set are valid pointers.
    unsafe {
        let target = spill_cache_budget(g) / 2;
        group_note_peak(g);
        if rd::<*const c_void>(set, SET_SPILL).is_null() {
            let st = sift_r3_sp_gspill_ensure(g, set, spill_io_budget(g), err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let st = sift_r3_sp_tlht_evict(set, target, err);
        if st != SiftStatus::Ok {
            return st;
        }
        wr::<bool>(g, G_SPILLED, true);
        SiftStatus::Ok
    }
}

unsafe fn release_set_text(g: *mut c_void, ht: *const c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g and ht are valid pointers.
    unsafe {
        let spec: *const c_void = rd(g, G_SPEC);
        let naggs: i32 = rd(spec, SPEC_NAGGS);
        let off: *const u32 = rd(g, G_OFF);
        let cap: u32 = rd(ht, HT_CAPACITY);
        let slots: *const u8 = rd(ht, HT_SLOTS);
        let tx = fpm(g, G_TX);
        for j in 0..naggs {
            if !is_text_slot(call_at(spec, j)) {
                continue;
            }
            let jo = *off.add(j as usize) as usize;
            let mut i = ht_next_occupied(ht, 0);
            while i < cap {
                let s = slots
                    .add((i as usize) * (SIZEOF_SLOT64 as usize))
                    .cast::<c_void>();
                let ts = ptr::read(ht_ext(ht, s).add(jo).cast::<SiftTextSlot>());
                if ts.n > 0 && (ts.pad & SIFT_TSLOT_INLINE as i64) == 0 {
                    let st = sift_r3_sp_tarena_resize(
                        tx,
                        ts.v0 as usize as *mut c_void,
                        (ts.pad >> 8) as usize,
                        0,
                        err,
                    );
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
                i = ht_next_occupied(ht, i + 1);
            }
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `set`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_spill_set(
    g: *mut c_void,
    set: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g and set are valid pointers.
    unsafe {
        let cap = spill_local_cap(g);
        group_note_peak(g);
        let tlht: *const c_void = rd(set, SET_TLHT);
        if !tlht.is_null() {
            if rd::<u64>(tlht, TLHT_COUNT) == 0 {
                return SiftStatus::Ok;
            }
            if rd::<*const c_void>(set, SET_SPILL).is_null() {
                let st = sift_r3_sp_gspill_ensure(g, set, spill_io_budget(g), err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            let st = sift_r3_sp_tlht_flush(set, err);
            if st != SiftStatus::Ok {
                return st;
            }
            wr::<bool>(g, G_SPILLED, true);
            return SiftStatus::Ok;
        }
        let ht = fpm(set, SET_HT);
        if rd::<i32>(set, SET_NK) == 0 || rd::<u32>(ht, HT_LOCK_AT) != 0 {
            return SiftStatus::Ok;
        }
        if rd::<u32>(ht, HT_COUNT) == 0 {
            if rd::<u32>(ht, HT_CAPACITY) > cap {
                return sift_r3_sp_ht_shrink_to(ht, cap, err);
            }
            return SiftStatus::Ok;
        }
        let st = sift_r3_sp_dist_enter_spill(g, set, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if !group_dist_groups_in_pairs(g.cast(), set.cast()) {
            if rd::<*const c_void>(set, SET_SPILL).is_null() {
                let st = sift_r3_sp_gspill_ensure(g, set, spill_io_budget(g), err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            if rd::<bool>(g, G_MAY_OVERFLOW) {
                let mut any = false;
                let st = sift_r3_sp_ht_any_overflow(g, rd(set, SET_MASK), ht, &mut any, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                if any {
                    wr::<bool>(g, G_SPILL_OVERFLOW, true);
                }
            }
            let spill: *mut c_void = rd(set, SET_SPILL);
            let st = sift_r3_sp_gspill_put_ht(spill, ht, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        let st = release_set_text(g, ht, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_r3_sp_ht_clear(ht, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let st = sift_r3_sp_ht_shrink_to(ht, cap, err);
        if st != SiftStatus::Ok {
            return st;
        }
        wr::<bool>(g, G_SPILLED, true);
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_spill_sets(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let fold_owed: bool = rd(g, G_FOLD_OWED);
        let fold_off: bool = rd(g, G_FOLD_OFF);
        let nsets: i32 = rd(g, G_NSETS);
        if fold_owed && !fold_off {
            let cap = spill_local_cap(g);
            let fold: i32 = rd(g, G_FOLD);
            let st = sift_rs_group_spill_set(g, set_at_mut(g, fold), err);
            if st != SiftStatus::Ok {
                return st;
            }
            for s in 0..nsets {
                if s == fold {
                    continue;
                }
                let set = set_at_mut(g, s);
                let ht = fpm(set, SET_HT);
                if rd::<i32>(set, SET_NK) > 0
                    && rd::<u32>(ht, HT_LOCK_AT) == 0
                    && rd::<u32>(ht, HT_COUNT) == 0
                    && rd::<u32>(ht, HT_CAPACITY) > cap
                {
                    let st = sift_r3_sp_ht_shrink_to(ht, cap, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
            SiftStatus::Ok
        } else {
            for s in 0..nsets {
                let st = sift_rs_group_spill_set(g, set_at_mut(g, s), err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            SiftStatus::Ok
        }
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_spill_all(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let st = sift_rs_group_spill_sets(g, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if rd::<bool>(g, G_OWN_RECS) {
            return values_reset(g, err);
        }
        SiftStatus::Ok
    }
}

unsafe fn group_payload(g: *const c_void) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let mut bytes = if rd::<bool>(g, G_OWN_RECS) {
            values_held(g)
        } else {
            0
        };
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            let set = set_at(g, s);
            if rd::<i32>(set, SET_NK) > 0 {
                let ht = fp(set, SET_HT);
                let ext_cap: u32 = rd(ht, HT_EXT_CAP);
                let ext_stride: u32 = rd(ht, HT_EXT_STRIDE);
                let arena_cap: u64 = rd(ht, HT_ARENA_CAP);
                bytes += (ext_cap as u64) * (ext_stride as u64) + arena_cap;
            }
        }
        bytes
    }
}

unsafe fn arena_full(g: *const c_void) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let limit = sift_r3_sp_arena_limit();
        if limit < MAX_ALLOC_SIZE / 2 {
            let nsets: i32 = rd(g, G_NSETS);
            for s in 0..nsets {
                let set = set_at(g, s);
                if rd::<i32>(set, SET_NK) > 0 && rd::<u64>(fp(set, SET_HT), HT_ARENA_CAP) >= limit {
                    return true;
                }
            }
        }
        false
    }
}

unsafe fn in_local_tables(g: *const c_void) -> bool {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let cap = spill_local_cap(g);
        let chunk = batch_chunk_cap_impl(g) as u32;
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            let set = set_at(g, s);
            if rd::<i32>(set, SET_NK) == 0 {
                continue;
            }
            let tlht: *const c_void = rd(set, SET_TLHT);
            if !tlht.is_null() {
                if sift_tlht_bytes(tlht.cast()) > spill_cache_budget(g) {
                    return false;
                }
                continue;
            }
            let ht = fp(set, SET_HT);
            let hcap: u32 = rd(ht, HT_CAPACITY);
            let hcnt: u32 = rd(ht, HT_COUNT);
            let grow: u32 = rd(ht, HT_GROW_AT);
            if hcap > cap || (hcap >= cap && hcnt + chunk > grow) {
                return false;
            }
        }
        group_payload(g) <= spill_cache_budget(g) && !arena_full(g)
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_rs_group_spill_if_over(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        group_note_peak(g);
        let st = sift_rs_group_mem_check(g, false, err);
        if st != SiftStatus::Ok {
            return st;
        }
        if !rd::<*const c_void>(g, G_DIST_PUT).is_null()
            || rd::<bool>(g, G_FROZEN)
            || group_rows_sorting(g)
        {
            return SiftStatus::Ok;
        }
        let nsets: i32 = rd(g, G_NSETS);
        if nsets == 1 {
            let st = group_try_twolevel(g, set_at_mut(g, 0), err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if nsets == 1 {
            let set0 = set_at_mut(g, 0);
            let tlht: *const c_void = rd(set0, SET_TLHT);
            if !tlht.is_null() {
                if sift_tlht_bytes(tlht.cast()) > spill_cache_budget(g) {
                    return group_spill_twolevel(g, set0, err);
                }
                return SiftStatus::Ok;
            }
        }
        if rd::<bool>(g, G_SPILLED) {
            if in_local_tables(g) {
                return SiftStatus::Ok;
            }
        } else if !(arena_full(g) || group_group_bytes(g) > spill_avail(g)) {
            return SiftStatus::Ok;
        }
        if !group_can_freeze(g) {
            return SiftStatus::Ok;
        }
        if !rd::<*const c_void>(g, G_GEN).is_null() && !states_spill_impl(g) {
            return sift_r3_sp_group_freeze(g, err);
        }
        if rd::<bool>(g, G_FOLD_OWED) && !rd::<bool>(g, G_FOLD_OFF) {
            let fold: i32 = rd(g, G_FOLD);
            sift_rs_group_spill_set(g, set_at_mut(g, fold), err)
        } else {
            sift_rs_group_spill_all(g, err)
        }
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_rows_if_over(
    g: *mut c_void,
    arena_cap: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let lim = rd::<u64>(g, G_BUDGET).wrapping_sub(rd::<u64>(g, G_DIST_BUDGET));
        if !rd::<*const c_void>(g, G_DIST_PUT).is_null() {
            return SiftStatus::Ok;
        }
        if rd::<bool>(g, G_FROZEN) {
            let st = sift_r3_sp_rows_spill_if_grown(g, err);
            if st != SiftStatus::Ok {
                return st;
            }
            return sift_rs_group_mem_check(g, false, err);
        }
        if rd::<i32>(g, G_NSETS) == 1 && !group_rows_sorting(g) {
            let st = group_try_twolevel(g, set_at_mut(g, 0), err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        group_note_peak(g);
        let bytes = group_group_bytes(g);
        let tx_cap: u64 = rd(fp(g, G_TX), TARENA_CAP);
        let growth = tx_cap - tx_cap.min(arena_cap);
        let set0 = set_at(g, 0);
        if !group_rows_sorting(g)
            && rd::<*const c_void>(set0, SET_TLHT).is_null()
            && bytes.wrapping_sub(growth) > lim
            && bytes <= lim.saturating_add(lim / 2)
            && !arena_full(g)
            && group_rows_cheaper(g)
        {
            sift_r3_sp_group_freeze(g, err)
        } else {
            sift_rs_group_spill_if_over(g, err)
        }
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_spill_open(
    g: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        group_note_peak(g);
        let nsets: i32 = rd(g, G_NSETS);
        let iter_budget = rd::<u64>(g, G_BUDGET) / 4 * 3;
        for s in 0..nsets {
            let set = set_at_mut(g, s);
            if rd::<i32>(set, SET_NK) > 0 {
                if !rd::<*const c_void>(set, SET_TLHT).is_null() {
                    let st = sift_r3_sp_tlht_free(set, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                } else {
                    let st = sift_r3_sp_ht_destroy(fpm(set, SET_HT), err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
                let spill: *mut c_void = rd(set, SET_SPILL);
                if !spill.is_null() {
                    let mut it: *mut c_void = ptr::null_mut();
                    let st = sift_r3_sp_gspill_iter_begin(spill, iter_budget, &mut it, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    wr(set, SET_IT, it);
                }
            }
        }
        SiftStatus::Ok
    }
}

unsafe fn vec_row_bytes(
    v: *const c_void,
    r: u16,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: v is either null or a valid SiftVec.
    unsafe {
        if v.is_null() {
            *out = 0;
            return SiftStatus::Ok;
        }
        let all_valid: bool = rd(v, VEC_ALL_VALID);
        let valid = if all_valid {
            true
        } else {
            let vp: *const u64 = rd(v, VEC_VALID);
            ((*vp.add((r >> 6) as usize) >> (r & 63)) & 1) != 0
        };
        if !valid {
            *out = 0;
            return SiftStatus::Ok;
        }
        let vtype: i32 = rd(v, VEC_TYPE);
        let data: *const u8 = rd(v, VEC_DATA);
        if vtype == (SVEC_STRVIEW as i32) {
            let len: u32 = ptr::read(data.add((r as usize) * 16).cast::<u32>());
            *out = 4 + len as u64;
            return SiftStatus::Ok;
        }
        if vtype == (SVEC_DICT32 as i32) {
            let dict: *const c_void = rd(v, VEC_DICT);
            let off: *const u32 = rd(dict, GDICT_OFF);
            let c: u32 = ptr::read(data.add((r as usize) * 4).cast::<u32>());
            *out = 4 + (*off.add(c as usize + 1) - *off.add(c as usize)) as u64;
            return SiftStatus::Ok;
        }
        if vtype == (SVEC_DATUM as i32) && !rd::<bool>(v, VEC_TYPBYVAL) {
            let d: usize = ptr::read(data.add((r as usize) * 8).cast::<usize>());
            let typlen: i16 = rd(v, VEC_TYPLEN);
            return sift_r3_sp_datum_size(d, typlen, out, err);
        }
        *out = 8;
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `set`, `keyvec`, `argvec`, `out_bytes`, `err` must be valid per the C-ABI contract.
pub unsafe extern "C" fn sift_rs_group_wide_row_bytes(
    g: *const c_void,
    set: *const c_void,
    keyvec: *const *const c_void,
    argvec: *const *const c_void,
    r: u16,
    out_bytes: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers to SiftAggGroup, AggSet, and vector arrays.
    unsafe {
        let mut bytes: u64 = 0;
        if rd::<bool>(set, SET_WIDE) {
            let nk: i32 = rd(set, SET_NK);
            let kidx = fp(set, SET_KIDX).cast::<i32>();
            for i in 0..nk {
                let mut b: u64 = 0;
                let st = vec_row_bytes(*keyvec.add(*kidx.add(i as usize) as usize), r, &mut b, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                bytes += b;
            }
        }
        if rd::<bool>(g, G_OWN_RECS) {
            let spec: *const c_void = rd(g, G_SPEC);
            let naggs: i32 = rd(spec, SPEC_NAGGS);
            for j in 0..naggs {
                let call = call_at(spec, j);
                if is_text_slot(call) || is_gen_call(call) {
                    let mut b: u64 = 0;
                    let st = vec_row_bytes(*argvec.add(j as usize), r, &mut b, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    bytes += b;
                }
            }
        }
        *out_bytes = bytes;
        SiftStatus::Ok
    }
}

/// # Safety
/// `set`, `out_ht`, `err` must be valid per the C-ABI contract.
pub(crate) unsafe fn sift_rs_group_spill_next(
    set: *mut c_void,
    out_ht: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: set points to a valid AggSet.
    unsafe {
        wr::<u64>(set, SET_EMIT_AT, 0);
        let it: *mut c_void = rd(set, SET_IT);
        let mut out: *const c_void = ptr::null();
        if !it.is_null() {
            let st = sift_r3_sp_gspill_iter_next(it, &mut out, err);
            if st != SiftStatus::Ok {
                return st;
            }
        }
        wr(set, SET_OUT, out);
        *out_ht = out;
        SiftStatus::Ok
    }
}
