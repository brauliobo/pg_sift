//! Live C-ABI replacement for `src/agg/group/dist.c` — grouped distinct rows,
//! spill transition, fold_value, recycle, finish, and teardown.

use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DICT32};
use crate::agg1_exec_ffi::group_dist_dict::group_dist_dict_pairs_free;
use crate::agg1_exec_ffi::{alloc_pg_bytes, vec_int_at, vec_is_valid};
use crate::c_host::sift_host_free;
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftSaltedHT};

use super::group_abi::{CAggDistBatch, CAggSet, CSiftAggGroup, CSiftBytes, group_dist_tiers};
use super::group_dist::{
    dict_slot_of, dist_by_row, dist_set_budget, dist_valued, flat_add, sift_dictseen_free,
    sift_distinct_count, sift_distinct_free, sift_distinct_reset, sift_distinct_set_budget,
    sift_distinct_stats, sift_dkey_free, sift_du64_count, sift_du64_free, sift_r3_dist_add_dkey,
    sift_r3_dist_add_raw, sift_r3_dist_dict_exact, sift_r3_dist_dict_rows,
    sift_r3_dist_finish_add_fn, sift_r3_dist_finish_d, sift_r3_dist_fold_value_pg,
    sift_r3_dist_gflat_add_batch, sift_r3_dist_gflat_create, sift_r3_dist_gflat_move,
    sift_r3_dist_put_slot_prefix_pg, sift_r3_dist_row_to_dist_pg, sift_rs_group_dist_dict_drain,
    sift_rs_group_dist_dist_of,
};
use super::group_dist_fused::sift_rs_group_dist_fused_single;
use super::group_dist_tiered::{
    DIST_PHASE_FINISHED, DIST_PHASE_SPILLED, DIST_TIER_MOVED, group_dist_fast,
    group_dist_gflat_free, group_dist_note_peak, group_dist_tiered_free_set, group_row_takes_c,
    sift_rs_group_dist_flush_set, sift_rs_group_dist_gflat_emit, sift_rs_group_dist_tiered_finish,
    sift_rs_group_dist_tiered_rows,
};

/// Rust entrypoint for `group_dist_slots_by_gid`.
///
/// # Safety
/// `ht`, `out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_slots_by_gid(
    ht: *const CSiftSaltedHT,
    out: *mut *mut *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: maps `ext_idx -> slot pointer` for all occupied slots of `ht`.
    unsafe {
        let ht_ref = &*ht;
        let n = ht_ref.ext_used.max(1) as usize;
        let by_gid = alloc_pg_bytes(
            ptr::null_mut(),
            n * size_of::<*const CSiftAggSlot64>(),
            8,
            false,
            err,
        )
        .cast::<*const CSiftAggSlot64>();
        if by_gid.is_null() {
            return SiftStatus::ErrOom;
        }
        for pos in 0..(ht_ref.capacity as usize) {
            if (*ht_ref.ctrl.add(pos) & 0x80) != 0 {
                let s = ht_ref.slots.add(pos);
                *by_gid.add((*s).ext_idx as usize) = s;
            }
        }
        *out = by_gid;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_gflat_flush`.
///
/// # Safety
/// `g`, `set`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_gflat_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: drains all grouped flat sets into `SiftDistinct` and marks moved.
    unsafe {
        let gflat = (*set).dstate.gflat;
        if gflat.is_null() {
            return SiftStatus::Ok;
        }
        let tier = (*set).dstate.tier;
        let nd = (*g).ndist as usize;
        for k in 0..nd {
            if !(*gflat.add(k)).is_null() {
                let st = sift_r3_dist_gflat_move(g, set, k as u32, err);
                if !st.is_ok() {
                    return st;
                }
            }
            *tier.add(k) = DIST_TIER_MOVED;
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_enter_spill`.
///
/// # Safety
/// `g`, `set`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_enter_spill(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: flushes tiered/fused/gflat stores and switches phase to SPILLED.
    unsafe {
        let st = sift_rs_group_dist_flush_set(g, set, err);
        if !st.is_ok() {
            return st;
        }
        let st = sift_rs_group_dist_gflat_flush(g, set, err);
        if !st.is_ok() {
            return st;
        }
        (*set).dstate.phase = DIST_PHASE_SPILLED;
    }
    SiftStatus::Ok
}

/// Returns whether group existence is tracked inside the distinct pair set.
///
/// # Safety
/// `g` and `set` must be valid pointers.
pub unsafe extern "C" fn group_dist_groups_in_pairs(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
) -> bool {
    // SAFETY: reads `dist_only`, `dist_done`, `dist_put`, and `set->cmp`.
    unsafe {
        let g = &*g;
        g.dist_only && !g.dist_done && g.dist_put.is_none() && (*set).cmp.is_null()
    }
}

/// Rust entrypoint for `group_dist_note_group`.
///
/// # Safety
/// `g`, `set`, `s`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_note_group(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    s: *const CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records group prefix in sentinel distinct slot `g->ndist`.
    unsafe {
        let dkey: *mut CSiftBytes = &raw mut (*g).dkey;
        let st = sift_r3_dist_put_slot_prefix_pg(g, set, dkey, s, err);
        if !st.is_ok() {
            return st;
        }
        let mut d = ptr::null_mut();
        let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        sift_r3_dist_add_dkey(d, (*g).ndist as u32, dkey, err)
    }
}

unsafe fn gflat_of(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    out: &mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: lazily initializes `dstate.gflat[slot]`.
    unsafe {
        if !group_dist_fast(set, slot) || ((*g).dist_done && !(*set).dstate.dist.is_null()) {
            *out = ptr::null_mut();
            return SiftStatus::Ok;
        }
        let cx = (*g).cx;
        let nd = (*g).ndist as usize;
        let ds = &mut (*set).dstate;
        let st = ensure_dist_slot_pair(cx, &mut ds.gflat, &mut ds.tier, nd, err);
        if !st.is_ok() {
            return st;
        }
        let gslot = (*set).dstate.gflat.add(slot as usize);
        if (*gslot).is_null() {
            let db = (*g).dist_budget;
            let nsets = (*g).nsets as u64;
            let st = sift_r3_dist_gflat_create(cx, db / (nsets * (nd as u64)), gslot, err);
            if !st.is_ok() {
                return st;
            }
        }
        *out = *gslot;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_group_rows`.
///
/// # Safety
/// `g`, `set`, `argvec`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_group_rows(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: dispatches grouped distinct rows across dict, fused, tiered, gflat, and exact paths.
    unsafe {
        let a = (*(*g).spec).agg.add(j as usize);
        let nxcols = (*a).nxcols;
        let v = &**argvec.add(j as usize);
        if nxcols == 0 && v.r#type == SVEC_DICT32 {
            return sift_r3_dist_dict_rows(g, set, j, argvec, n, err);
        }
        let flat = !dist_by_row(&*a);
        let slot = *(*g).dslot.add(j as usize) as u32;
        if flat && group_dist_tiers(&*g) {
            if *(*g).dfused.add(slot as usize) >= 0 {
                return sift_rs_group_dist_fused_single(g, set, j, argvec, n, err);
            }
            return sift_rs_group_dist_tiered_rows(g, set, j, argvec, n, err);
        }
        let has_put = (*g).dist_put.is_some();
        let mut d = ptr::null_mut();
        if !has_put && flat {
            let st = gflat_of(g, set, slot, &mut d, err);
            if !st.is_ok() {
                return st;
            }
        }
        if (*g).dbatch.is_null() {
            let dbatch = alloc_pg_bytes((*g).cx, size_of::<CAggDistBatch>(), 8, true, err)
                .cast::<CAggDistBatch>();
            if dbatch.is_null() {
                return SiftStatus::ErrOom;
            }
            (*g).dbatch = dbatch;
        }
        let dbatch = (*g).dbatch;
        let mut m = 0usize;

        for k in 0..(n as usize) {
            let r = (*g).sel[k];
            if !group_row_takes_c(g, a, r) || (nxcols == 0 && !vec_is_valid(v, usize::from(r))) {
                if group_dist_groups_in_pairs(g, set) {
                    let st = sift_rs_group_dist_note_group(g, set, (*g).slots[k], err);
                    if !st.is_ok() {
                        return st;
                    }
                }
                continue;
            }
            if d.is_null() {
                let st = sift_r3_dist_row_to_dist_pg(g, set, j, argvec, r, (*g).slots[k], err);
                if !st.is_ok() {
                    return st;
                }
                continue;
            }
            (*dbatch).gid[m] = (*(*g).slots[k]).ext_idx;
            (*dbatch).val[m] = vec_int_at(v, usize::from(r)) as u64;
            (*dbatch).row[m] = k as u16;
            m += 1;
        }
        if m == 0 {
            return SiftStatus::Ok;
        }
        let mut done = 0u32;
        let st = sift_r3_dist_gflat_add_batch(
            d,
            (*dbatch).gid.as_ptr(),
            (*dbatch).val.as_ptr(),
            m as u32,
            &mut done,
            err,
        );
        if !st.is_ok() || (done as usize) == m {
            return st;
        }
        let st = sift_r3_dist_gflat_move(g, set, slot, err);
        if !st.is_ok() {
            return st;
        }
        for i in (done as usize)..m {
            let k = usize::from((*dbatch).row[i]);
            let st =
                sift_r3_dist_row_to_dist_pg(g, set, j, argvec, (*g).sel[k], (*g).slots[k], err);
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_fold_value`.
///
/// # Safety
/// `g`, `key`, `str_in`, `text`, `err` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_group_dist_fold_value(
    g: *mut CSiftAggGroup,
    slot: u32,
    key: *const i64,
    str_in: *const c_void,
    nulls: u64,
    value: u64,
    text: *const u8,
    len: u32,
    is_text: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: routes ungrouped integer to `flat_add`, else delegates to `SiftDistinct`.
    unsafe {
        let set0 = (*g).set;
        let nk0 = (*set0).nk;
        if nk0 == 0 && !is_text {
            return flat_add(g, set0, slot, &value, 1, err);
        }
        if nk0 == 0 {
            let mut ds = ptr::null_mut();
            let st = dict_slot_of(g, set0, slot, &mut ds, err);
            if !st.is_ok() {
                return st;
            }
            (*ds).mixed = true;
        }
        sift_r3_dist_fold_value_pg(g, slot, key, str_in, nulls, value, text, len, is_text, err)
    }
}

/// Rust entrypoint for `group_dist_add`.
///
/// # Safety
/// `g`, `set`, `key`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_add(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    key: *const c_void,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: adds raw key to `set->dstate.dist`.
    unsafe {
        let mut d = ptr::null_mut();
        let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        sift_r3_dist_add_raw(d, slot, key, len, err)
    }
}

/// Rust entrypoint for `group_dist_add_dkey`.
///
/// # Safety
/// `g`, `set`, `k`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_add_dkey(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    slot: u32,
    k: *const CSiftBytes,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: adds `SiftDistinctKey` to `set->dstate.dist`.
    unsafe {
        let mut d = ptr::null_mut();
        let st = sift_rs_group_dist_dist_of(g, set, &mut d, err);
        if !st.is_ok() {
            return st;
        }
        sift_r3_dist_add_dkey(d, slot, k, err)
    }
}

unsafe fn dist_state_release(set: *mut CAggSet) {
    // SAFETY: frees dict, flat, tiered, gflat, and dpairs of `set` while keeping `dist`.
    unsafe {
        let owner = (*set).owner;
        let nd = (*owner).ndist as usize;
        let ds = &(*set).dstate;
        if !ds.dict.is_null() {
            for k in 0..nd {
                let seen = (*ds.dict.add(k)).seen;
                if !seen.is_null() {
                    sift_dictseen_free(seen);
                }
            }
            sift_host_free(ds.dict.cast());
        }
        if !ds.flat.is_null() {
            free_ptr_table(ds.flat, nd, sift_du64_free);
            if !ds.flat_moved.is_null() {
                sift_host_free(ds.flat_moved.cast());
            }
        }
        group_dist_tiered_free_set(set);
        group_dist_gflat_free(set);
        group_dist_dict_pairs_free(owner.cast(), set.cast());
    }
}

pub(super) unsafe fn alloc_i32_pair(
    n: usize,
    err: *mut SiftErrBuf,
) -> Option<(*mut i32, *mut i32)> {
    // SAFETY: allocates two `n`-element `i32` arrays in current PG context.
    unsafe {
        let a = alloc_pg_bytes(ptr::null_mut(), n * 4, 4, false, err).cast::<i32>();
        let b = alloc_pg_bytes(ptr::null_mut(), n * 4, 4, false, err).cast::<i32>();
        if a.is_null() || b.is_null() {
            None
        } else {
            Some((a, b))
        }
    }
}

pub(super) unsafe fn ensure_dist_slot_pair<T>(
    cx: *mut HostMemCtx,
    ptr_field: &mut *mut *mut c_void,
    aux_field: &mut *mut T,
    nd: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: lazily allocates parallel `(ptr_arr, aux_arr)` arrays on `dstate`.
    unsafe {
        if ptr_field.is_null() {
            let p1 = alloc_pg_bytes(cx, nd * size_of::<*mut c_void>(), 8, true, err);
            let p2 = alloc_pg_bytes(cx, nd * size_of::<T>(), align_of::<T>(), true, err);
            if p1.is_null() || p2.is_null() {
                return SiftStatus::ErrOom;
            }
            *ptr_field = p1.cast();
            *aux_field = p2.cast();
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe fn for_each_mask_bit(
    mask: *const u64,
    n_raw: usize,
    mut on_row: impl FnMut(usize) -> SiftStatus,
) -> SiftStatus {
    let nw = n_raw.div_ceil(64);
    for w in 0..nw {
        let rest = n_raw - (w << 6);
        // SAFETY: `mask` covers `nw` words.
        let raw_word = unsafe { *mask.add(w) };
        let mut bits = if rest >= 64 {
            raw_word
        } else {
            raw_word & ((1u64 << rest) - 1)
        };
        while bits != 0 {
            let r = (w << 6) + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let st = on_row(r);
            if !st.is_ok() {
                return st;
            }
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe fn free_ptr_table(
    table: *mut *mut c_void,
    n: usize,
    free_elem: unsafe extern "C" fn(*mut c_void),
) {
    if table.is_null() {
        return;
    }
    // SAFETY: frees non-null elements and releases `table`.
    unsafe {
        for k in 0..n {
            let p = *table.add(k);
            if !p.is_null() {
                free_elem(p);
            }
        }
        sift_host_free(table.cast());
    }
}

pub(super) unsafe fn sum_ptr_table_bytes(
    table: *const *const c_void,
    n: usize,
    bytes_of: unsafe extern "C" fn(*const c_void) -> u64,
) -> u64 {
    if table.is_null() {
        return 0;
    }
    let mut bytes = 0u64;
    // SAFETY: sums non-null element sizes across `table[0..n]`.
    unsafe {
        for k in 0..n {
            let p = *table.add(k);
            if !p.is_null() {
                bytes += bytes_of(p);
            }
        }
    }
    bytes
}

unsafe fn dist_note_stats(g: &mut CSiftAggGroup, d: *const c_void) {
    // SAFETY: accumulates spill/peak counters from `SiftDistinct`.
    let st = unsafe { &*sift_distinct_stats(d) };
    g.dist_spill_puts += st.spilled_records;
    g.dist_spill_bytes += st.spilled_bytes;
    g.dist_spill_parts += u64::from(st.passes);
    if st.peak_bytes > g.dist_peak_bytes {
        g.dist_peak_bytes = st.peak_bytes;
    }
}

unsafe fn group_dist_free_set(set: *mut CAggSet) {
    // SAFETY: records stats, frees `dist` and sub-stores, marks phase FINISHED.
    unsafe {
        let owner = (*set).owner;
        group_dist_note_peak(owner.cast());
        let dist = (*set).dstate.dist;
        if !dist.is_null() {
            dist_note_stats(&mut *owner, dist);
            sift_distinct_free(dist);
        }
        dist_state_release(set);
        ptr::write_bytes(&raw mut (*set).dstate, 0, 1);
        (*set).dstate.phase = DIST_PHASE_FINISHED;
    }
}

/// Resets distinct stores of every set for recycling across partitions.
///
/// # Safety
/// `g` must point to a valid `SiftAggGroup`.
pub unsafe extern "C" fn group_dist_recycle(g: *mut CSiftAggGroup) {
    // SAFETY: resets `dist` and frees auxiliary distinct stores on each set.
    unsafe {
        (*g).dist_done = false;
        let nsets = (*g).nsets as usize;
        let sets = (*g).set;
        for s in 0..nsets {
            let set = sets.add(s);
            let dist = (*set).dstate.dist;
            if !dist.is_null() {
                dist_note_stats(&mut *g, dist);
                sift_distinct_reset(dist);
            }
            dist_state_release(set);
            ptr::write_bytes(&raw mut (*set).dstate, 0, 1);
            (*set).dstate.dist = dist;
        }
    }
}

/// Rust entrypoint for `group_dist_count`.
///
/// # Safety
/// `g`, `count_out`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_count(
    g: *mut CSiftAggGroup,
    k: u32,
    count_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: finishes `set[0].dstate.dist` and reads count for slot `k`.
    unsafe {
        let dist = (*(*g).set).dstate.dist;
        if dist.is_null() {
            *count_out = 0;
            return SiftStatus::Ok;
        }
        let st = sift_r3_dist_finish_d(dist, err);
        if !st.is_ok() {
            return st;
        }
        *count_out = sift_distinct_count(dist, k);
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `group_dist_finish`.
///
/// # Safety
/// `g`, `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_finish(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: finalizes dict, tiered, fused, gflat, and exact distinct stores across sets.
    unsafe {
        group_dist_note_peak(g.cast());
        (*g).dist_done = true;
        let nsets = (*g).nsets as usize;
        let nd = (*g).ndist as usize;
        let sets = (*g).set;
        if (*g).dist_put.is_none() {
            for s in 0..nsets {
                let set = sets.add(s);
                if (*set).nk != 0 {
                    continue;
                }
                let dict = (*set).dstate.dict;
                if dict.is_null() {
                    continue;
                }
                for k in 0..nd {
                    let ent = dict.add(k);
                    if !(*ent).seen.is_null() && !(*ent).mixed {
                        let mut ok = false;
                        let mut cnt = 0u64;
                        let st = sift_r3_dist_dict_exact(ent, &mut ok, &mut cnt, err);
                        if !st.is_ok() {
                            return st;
                        }
                        (*ent).direct = ok && !(*ent).mixed;
                        (*ent).direct_n = cnt;
                    } else {
                        (*ent).direct = false;
                    }
                }
            }
        }
        let st = sift_rs_group_dist_dict_drain(g, sift_r3_dist_finish_add_fn(), g.cast(), err);
        if !st.is_ok() {
            return st;
        }
        for s in 0..nsets {
            let st = sift_rs_group_dist_tiered_finish(g, sets.add(s), err);
            if !st.is_ok() {
                return st;
            }
        }
        let dagg = (*g).dagg;
        for s in 0..nsets {
            let set = sets.add(s);
            let mut by_gid: *mut *const CSiftAggSlot64 = ptr::null_mut();
            if !(*set).dstate.gflat.is_null() {
                for k in 0..nd {
                    let st = sift_rs_group_dist_gflat_emit(g, set, k as i32, &mut by_gid, err);
                    if !st.is_ok() {
                        if !by_gid.is_null() {
                            sift_host_free(by_gid.cast());
                        }
                        return st;
                    }
                }
            }
            if !by_gid.is_null() {
                sift_host_free(by_gid.cast());
            }
            let dist = (*set).dstate.dist;
            if !dist.is_null() {
                sift_distinct_set_budget(dist, dist_set_budget(g, set));
                let st = sift_r3_dist_finish_d(dist, err);
                if !st.is_ok() {
                    return st;
                }
            }
            if (*set).nk == 0 {
                let plain = (*set).plain;
                let dict = (*set).dstate.dict;
                let flat = (*set).dstate.flat;
                for k in 0..nd {
                    if dist_valued(&*g, k as u32) {
                        continue;
                    }
                    let acc = plain.add(*dagg.add(k) as usize);
                    if !dict.is_null() && (*dict.add(k)).direct {
                        (*acc).v0 += (*dict.add(k)).direct_n;
                    } else if !flat.is_null() && !(*flat.add(k)).is_null() {
                        (*acc).v0 += sift_du64_count(*flat.add(k));
                    } else if !dist.is_null() {
                        (*acc).v0 += sift_distinct_count(dist, k as u32);
                    }
                }
            }
            group_dist_free_set(set);
        }
    }
    SiftStatus::Ok
}

/// Frees all distinct structures and scratch keys owned by `SiftAggGroup`.
///
/// # Safety
/// `g` must point to a valid `SiftAggGroup`.
pub unsafe extern "C" fn group_dist_free(g: *mut CSiftAggGroup) {
    // SAFETY: releases every set's distinct state plus `g->dkey` and `g->pkey`.
    unsafe {
        let nsets = (*g).nsets as usize;
        let sets = (*g).set;
        for s in 0..nsets {
            group_dist_free_set(sets.add(s));
        }
        sift_dkey_free((&raw mut (*g).dkey).cast());
        sift_dkey_free((&raw mut (*g).pkey).cast());
    }
}
