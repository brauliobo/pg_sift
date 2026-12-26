//! Grouped-batch key slot resolution, chunking, update-slice, and presizing for `group::driver`.

use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_agg_vexpr::agg_root::group_pack_oid_width;
use sift_agg_vexpr::group_ops::{plan_code_epoch, plan_wide_chunk, presize_target, wide_slice_cap};
use sift_host::SiftError;
use sift_simd::agg::hash1;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::group_lock::{
    sift_lock_compact, sift_lock_set_build, sift_lock_set_rows,
};
use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec, SVEC_DICT32, SVEC_I64, SVEC_STRVIEW};
use crate::agg1_exec_ffi::group_fast::{CSiftInlineKey16, sift_pack_batch, sift_pack_plan};
use crate::agg1_exec_ffi::group_filter_derive::group_filter_use;
use crate::agg1_exec_ffi::vec_int_at;
use crate::flip5_agg_exec::ht_twolevel::sift_tlht_bytes;
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftGranuleDict, CSiftTwoLevelHT, PG_MAX_ALLOC_SIZE};
use crate::guard::host_try;
use crate::r3_aex_ffi::agg_abi::{CSiftAggSpec, SIFT_AGG_MAX_KEYS};
use crate::r3_aex_ffi::aggk;
use crate::r3_aex_ffi::group_abi::{CAggCodeSlot, CAggSet, CSiftAggGroup, group_dist_tiers};
use crate::r3_aex_ffi::group_dist_fused::sift_rs_group_dist_fused_group;
use crate::r3_aex_ffi::group_dist_ops::sift_rs_group_dist_group_rows;
use crate::r3_aex_ffi::group_rows::sift_rs_group_rows_split;
use crate::r3_aex_ffi::group_spill_ops::{
    sift_rs_group_batch_chunk_cap, sift_rs_group_presize_room, sift_rs_group_rows_if_over,
    sift_rs_group_wide_row_bytes,
};
use crate::r3_aex_ffi::sift_r3_mcxt_switch;

use super::fold::{plain_batch_inner, vec_valid_at};
use super::{
    CGrpArgs, GOP_CODE_GROW, GOP_CODE_UPSERT_SLOT, GOP_COMPACT_BATCH, GOP_GEN_RESET_TMP,
    GOP_GENKEYS_APPLY, GOP_GID_FOLD_SLICE, GOP_HT_PRESIZE, GOP_HT_RESERVE_BATCH,
    GOP_HT_UPSERT_BATCH, GOP_STR_BATCH_UPSERT, GOP_WIDE_UPSERT, SIFT_PACK_MAX_KEYS, host_op,
};

#[inline]
fn set_locked(set: &CAggSet) -> bool {
    set.ht.lock_at != 0 && !set.frozen && set.ht.count >= set.ht.lock_at
}

#[inline]
fn set_ht_bytes(set: &CAggSet) -> u64 {
    if !set.tlht.is_null() {
        // SAFETY: `set.tlht` is a live `CSiftTwoLevelHT`.
        unsafe { sift_tlht_bytes(set.tlht.cast::<CSiftTwoLevelHT>()) }
    } else {
        u64::from(set.ht.capacity) * (size_of::<CSiftAggSlot64>() as u64 + 1)
            + u64::from(set.ht.ext_cap) * u64::from(set.ht.ext_stride)
            + set.ht.arena_cap
    }
}

#[inline]
fn set_needs_check(
    g: &CSiftAggGroup,
    set: &CAggSet,
    ht_bytes: u64,
    was_near: bool,
    chunk_cap: u16,
) -> bool {
    let near = !set.frozen
        && !set_locked(set)
        && u64::from(set.ht.count) + u64::from(chunk_cap) > u64::from(set.ht.grow_at);
    set_ht_bytes(set) != ht_bytes || (!was_near && near) || (g.spilled && near)
}

unsafe fn code_slots_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    kv: &CSiftVec,
    n: u16,
) -> Result<(), SiftError> {
    // SAFETY: `g`, `set`, and `kv.dict` are valid pointers.
    let (grp, d) = unsafe { (&mut *g, &*kv.dict.cast::<CSiftGranuleDict>()) };
    let ncodes = d.n + 1;
    let mut ra = CGrpArgs {
        g,
        set,
        u32_a: u32::from(n).min(ncodes),
        ..CGrpArgs::default()
    };
    host_op(GOP_HT_RESERVE_BATCH, &mut ra)?;
    let (new_cap, need_grow, new_epoch, zero_all) =
        plan_code_epoch(ncodes, grp.code_cap, grp.code_epoch_cur);
    if need_grow || zero_all {
        let mut ga = CGrpArgs {
            g,
            u32_a: new_cap,
            flag_a: need_grow,
            flag_b: zero_all,
            ..CGrpArgs::default()
        };
        host_op(GOP_CODE_GROW, &mut ga)?;
    }
    grp.code_epoch_cur = new_epoch;
    let n_u = n as usize;
    // SAFETY: `kv.data` holds `u32` dictionary codes covering `grp.sel[..n_u]`.
    let codes = kv.data.cast::<u32>();
    for k in 0..n_u {
        let row = grp.sel[k] as usize;
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        let c = if unsafe { vec_valid_at(kv, row) } {
            // SAFETY: `row` is within batch bounds.
            unsafe { *codes.add(row) }
        } else {
            d.n
        };
        let ci = c as usize;
        // SAFETY: `grp.code_epoch` and `grp.code_slots` cover `ncodes`.
        let (ep, cs) = unsafe { (&mut *grp.code_epoch.add(ci), &mut *grp.code_slots.add(ci)) };
        if *ep != grp.code_epoch_cur {
            let mut ua = CGrpArgs {
                g,
                set,
                ptr_a: kv.dict.cast_mut(),
                u32_a: c,
                ..CGrpArgs::default()
            };
            host_op(GOP_CODE_UPSERT_SLOT, &mut ua)?;
            *cs = CAggCodeSlot {
                slot: ua.ptr_b.cast::<CSiftAggSlot64>(),
                hash: ua.u64_a,
            };
            *ep = grp.code_epoch_cur;
        }
        grp.slots[k] = cs.slot;
        grp.hash[k] = cs.hash;
    }
    Ok(())
}

pub(crate) unsafe fn grouped_slots_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    keyvec: *const *mut CSiftVec,
) -> Result<*const u64, SiftError> {
    // SAFETY: `g`, `set`, and `keyvec` are valid.
    let (grp, st) = unsafe { (&mut *g, &mut *set) };
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let k0_ptr = unsafe { *keyvec.add(st.kidx[0] as usize) };
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let k0 = unsafe { &*k0_ptr };
    if st.wide && st.nk == 1 && k0.r#type == SVEC_DICT32 {
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        unsafe { code_slots_inner(g, set, k0, n)? };
        return Ok(grp.hash.as_ptr());
    }
    if st.packed {
        let mut kvs = [ptr::null_mut::<CSiftVec>(); SIFT_PACK_MAX_KEYS];
        let nk = (st.nk as usize).min(SIFT_PACK_MAX_KEYS);
        for (i, slot) in kvs.iter_mut().enumerate().take(nk) {
            // SAFETY: `st.kidx[i]` is a valid key index.
            *slot = unsafe { *keyvec.add(st.kidx[i] as usize) };
        }
        // SAFETY: `sift_pack_batch` packs `n` rows into `grp.hash` / `grp.ikey`.
        unsafe {
            sift_pack_batch(
                (&raw const st.pack).cast(),
                kvs.as_ptr().cast(),
                grp.sel.as_ptr(),
                n,
                grp.hash.as_mut_ptr(),
                grp.ikey.as_mut_ptr(),
            );
        }
        let mut ua = CGrpArgs {
            g,
            set,
            u32_a: u32::from(n),
            ..CGrpArgs::default()
        };
        host_op(GOP_HT_UPSERT_BATCH, &mut ua)?;
        return Ok(grp.hash.as_ptr());
    }
    if st.wide && st.nk == 1 && k0.r#type == SVEC_STRVIEW {
        let mut ua = CGrpArgs {
            g,
            set,
            ptr_a: k0_ptr.cast(),
            u32_a: u32::from(n),
            ..CGrpArgs::default()
        };
        host_op(GOP_STR_BATCH_UPSERT, &mut ua)?;
        return Ok(grp.hash.as_ptr());
    }
    if st.wide {
        let mut ua = CGrpArgs {
            g,
            set,
            ptr_a: keyvec.cast_mut().cast(),
            u32_a: u32::from(n),
            ..CGrpArgs::default()
        };
        host_op(GOP_WIDE_UPSERT, &mut ua)?;
        return Ok(ua.ptr_b.cast::<u64>());
    }
    for k in 0..(n as usize) {
        let r = grp.sel[k] as usize;
        // SAFETY: `k0` covers `r`.
        let valid = unsafe { vec_valid_at(k0, r) };
        let x = if valid {
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            unsafe { vec_int_at(k0, r) }
        } else {
            0
        };
        grp.ikey[k] = CSiftInlineKey16 {
            u64s: [x as u64, u64::from(!valid)],
        };
        grp.hash[k] = hash1(x as u64);
    }
    let mut ua = CGrpArgs {
        g,
        set,
        u32_a: u32::from(n),
        ..CGrpArgs::default()
    };
    host_op(GOP_HT_UPSERT_BATCH, &mut ua)?;
    Ok(grp.hash.as_ptr())
}

unsafe fn grouped_slice_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    mut n: u16,
    keyvec: *const *mut CSiftVec,
    raw_keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: `g` and `set` are valid pointers.
    let (grp, st) = unsafe { (&mut *g, &mut *set) };
    let hash = if st.frozen && st.ht.count == 0 {
        for slot in grp.slots.iter_mut().take(n as usize) {
            *slot = ptr::null_mut();
        }
        ptr::null()
    } else {
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        unsafe { grouped_slots_inner(g, set, n, keyvec)? }
    };
    if st.frozen {
        let mut kept = 0u16;
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_rows_split`.
            unsafe {
                sift_rs_group_rows_split(
                    g.cast(),
                    set.cast(),
                    raw_keyvec.cast(),
                    argvec.cast(),
                    hash,
                    n,
                    &mut kept,
                    eb,
                )
            }
        })?;
        n = kept;
    } else if set_locked(st) {
        // SAFETY: `sift_lock_compact` compacts `grp.sel` and `grp.slots` for `n` rows.
        n = unsafe { sift_lock_compact(grp.sel.as_mut_ptr(), grp.slots.as_mut_ptr().cast(), n) };
    }
    let tiers = group_dist_tiers(grp);
    for d in 0..(grp.ndist.max(0) as usize) {
        // SAFETY: `grp.dfused` covers `ndist`.
        if !tiers || unsafe { *grp.dfused.add(d) } < 0 {
            // SAFETY: `grp.dagg` covers `ndist`.
            let agg_j = unsafe { *grp.dagg.add(d) };
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_dist_group_rows`.
                unsafe { sift_rs_group_dist_group_rows(g, set, agg_j, argvec, n, eb) }
            })?;
        }
    }
    if tiers {
        for f in 0..grp.nfused {
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_dist_fused_group`.
                unsafe { sift_rs_group_dist_fused_group(g, set, f, argvec, n, eb) }
            })?;
        }
    }
    let mut ga = CGrpArgs {
        g,
        set,
        ptr_a: argvec.cast_mut().cast(),
        u32_a: u32::from(n),
        ..CGrpArgs::default()
    };
    host_op(GOP_GID_FOLD_SLICE, &mut ga)
}

unsafe fn batch_rows_inner(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    bs: &CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
) -> u16 {
    // SAFETY: `keyvec` covers `set.kidx[0]`.
    let k0_ptr = unsafe { *keyvec.add(set.kidx[0] as usize) };
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let k0 = unsafe { &*k0_ptr };
    if !set_locked(set) {
        // SAFETY: SIMD `mask_to_sel16` writes into `g.sel`.
        return unsafe { (aggk().mask_to_sel16)(g.sel.as_mut_ptr(), bs.mask.as_ptr(), bs.n_raw) };
    }
    if !set.lock.built {
        // SAFETY: `sift_lock_set_build` populates `set.lock` from `set.ht`.
        unsafe {
            sift_lock_set_build(
                &mut set.lock,
                (&raw const set.ht).cast(),
                set.packed,
                &set.pack,
                k0.r#type == SVEC_I64,
            );
        }
    }
    if !set.lock.usable || k0.r#type != SVEC_I64 {
        // SAFETY: SIMD `mask_to_sel16` writes into `g.sel`.
        return unsafe { (aggk().mask_to_sel16)(g.sel.as_mut_ptr(), bs.mask.as_ptr(), bs.n_raw) };
    }
    let mut hit = [0u64; VEC_WORDS];
    // SAFETY: `sift_lock_set_rows` filters `bs.mask` into `hit`.
    unsafe {
        sift_lock_set_rows(
            &set.lock,
            k0_ptr,
            bs.mask.as_ptr(),
            bs.n_raw,
            hit.as_mut_ptr(),
        );
        (aggk().mask_to_sel16)(g.sel.as_mut_ptr(), hit.as_ptr(), bs.n_raw)
    }
}

fn wide_row_bytes_at(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    row: u16,
) -> Result<u64, SiftError> {
    let mut rb = 0u64;
    host_try(|eb| {
        // SAFETY: delegates directly to `sift_rs_group_wide_row_bytes`.
        unsafe {
            sift_rs_group_wide_row_bytes(
                g.cast(),
                set.cast(),
                keyvec.cast(),
                argvec.cast(),
                row,
                &mut rb,
                eb,
            )
        }
    })?;
    Ok(rb)
}

unsafe fn grouped_batch_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    raw_keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: pointers are valid for the active batch.
    let (grp, st, bsel) = unsafe { (&mut *g, &mut *set, &*bs) };
    let row_cap = if !st.frozen && !set_locked(st) {
        // SAFETY: `sift_rs_group_batch_chunk_cap` is a pure read of `g`.
        unsafe { sift_rs_group_batch_chunk_cap(g.cast()) }
    } else {
        VEC_LEN as u16
    };
    let mut cmp_a = CGrpArgs {
        g,
        set,
        ptr_a: bs.cast_mut().cast(),
        ptr_b: keyvec.cast_mut().cast(),
        ptr_c: argvec.cast_mut().cast(),
        ..CGrpArgs::default()
    };
    host_op(GOP_COMPACT_BATCH, &mut cmp_a)?;
    if cmp_a.flag_a {
        return Ok(());
    }
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let n = unsafe { batch_rows_inner(grp, st, bsel, keyvec) };
    if n == 0 {
        return Ok(());
    }
    grp.filters_active = grp.nfilters > 0;
    let mut cap = 0u64;
    let mut wide_over = false;
    let mut row_bytes = [0u64; VEC_LEN];
    if (st.wide || grp.own_recs) && n > 1 {
        cap = wide_slice_cap(grp.budget, grp.dist_budget, PG_MAX_ALLOC_SIZE as u64);
        let mut total = 0u64;
        for k in 0..(n as usize) {
            let rb = wide_row_bytes_at(g, set, keyvec, argvec, grp.sel[k])?;
            row_bytes[k] = rb;
            total = total.saturating_add(rb);
            if total > cap {
                wide_over = true;
                for (m, rb_slot) in row_bytes
                    .iter_mut()
                    .enumerate()
                    .take(n as usize)
                    .skip(k + 1)
                {
                    *rb_slot = wide_row_bytes_at(g, set, keyvec, argvec, grp.sel[m])?;
                }
                break;
            }
        }
    }
    if !wide_over && row_cap >= n {
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        return unsafe { grouped_slice_inner(g, set, n, keyvec, raw_keyvec, argvec) };
    }
    let mut saved = [0u16; VEC_LEN];
    let n_u = n as usize;
    saved[..n_u].copy_from_slice(&grp.sel[..n_u]);
    let mut off = 0usize;
    while off < n_u {
        let arena_cap = grp.tx.cap;
        let ht_bytes = set_ht_bytes(st);
        let unfrozen = !st.frozen && !set_locked(st);
        let lim = if unfrozen {
            (row_cap as usize).min(n_u - off)
        } else {
            n_u - off
        };
        let was_near =
            unfrozen && u64::from(st.ht.count) + u64::from(row_cap) > u64::from(st.ht.grow_at);
        let chunk = if wide_over {
            plan_wide_chunk(&row_bytes[off..off + lim], cap)
        } else {
            lim
        };
        if grp.spilled
            && unfrozen
            && u64::from(st.ht.count) + (chunk as u64) > u64::from(st.ht.grow_at)
        {
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_rows_if_over`.
                unsafe { sift_rs_group_rows_if_over(g.cast(), arena_cap, eb) }
            })?;
        }
        grp.sel[..chunk].copy_from_slice(&saved[off..off + chunk]);
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        unsafe { grouped_slice_inner(g, set, chunk as u16, keyvec, raw_keyvec, argvec)? };
        off += chunk;
        if off < n_u
            && (wide_over
                || grp.tx.cap != arena_cap
                || set_needs_check(grp, st, ht_bytes, was_near, row_cap))
        {
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_rows_if_over`.
                unsafe { sift_rs_group_rows_if_over(g.cast(), arena_cap, eb) }
            })?;
        }
    }
    Ok(())
}

pub(crate) unsafe fn update_slice_inner(
    g: *mut CSiftAggGroup,
    mut only: c_int,
    bs: *const CSiftBatchSel,
    mut keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
) -> Result<(), SiftError> {
    // SAFETY: `g` is valid.
    let grp = unsafe { &mut *g };
    let arena_cap = grp.tx.cap;
    // SAFETY: `sift_rs_group_batch_chunk_cap` is a pure read of `g`.
    let chunk_cap = unsafe { sift_rs_group_batch_chunk_cap(g.cast()) };
    // SAFETY: `grp.cx` is a valid PG MemoryContext.
    let old_cx = unsafe { sift_r3_mcxt_switch(grp.cx) };
    let res = (|| -> Result<(), SiftError> {
        let raw_keyvec = keyvec;
        // SAFETY: `group_filter_use` uses pre-allocated masks in `g`.
        unsafe { group_filter_use(g.cast(), bs, argvec) };
        if !grp.gkeys.is_null() {
            let mut ka = CGrpArgs {
                g,
                ptr_a: bs.cast_mut().cast(),
                ptr_b: keyvec.cast_mut().cast(),
                ..CGrpArgs::default()
            };
            host_op(GOP_GENKEYS_APPLY, &mut ka)?;
            keyvec = ka.ptr_c.cast();
        }
        grp.codes_in_flight = !grp.gkeys.is_null();
        if only < 0 && grp.fold >= 0 && !grp.fold_off {
            only = grp.fold;
            grp.fold_owed = true;
        }
        let nsets = grp.nsets;
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        let const_groups = unsafe { (*grp.spec).constant_groups };
        for s in 0..nsets {
            if only >= 0 && s != only {
                continue;
            }
            // SAFETY: `s < nsets` within `grp.set`.
            let set_ptr = unsafe { grp.set.add(s as usize) };
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            let st = unsafe { &mut *set_ptr };
            if st.nk == 0 {
                st.plain_row |= const_groups;
                // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                unsafe { plain_batch_inner(g, set_ptr, bs, argvec)? };
            } else {
                let ht_bytes = set_ht_bytes(st);
                let was_near = !st.frozen
                    && !set_locked(st)
                    && u64::from(st.ht.count) + u64::from(chunk_cap) > u64::from(st.ht.grow_at);
                let tx_before = grp.tx.cap;
                // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                unsafe { grouped_batch_inner(g, set_ptr, bs, keyvec, raw_keyvec, argvec)? };
                if only < 0
                    && nsets > 1
                    && s + 1 < nsets
                    && (grp.tx.cap != tx_before
                        || set_needs_check(grp, st, ht_bytes, was_near, chunk_cap))
                {
                    host_try(|eb| {
                        // SAFETY: delegates directly to `sift_rs_group_rows_if_over`.
                        unsafe { sift_rs_group_rows_if_over(g.cast(), arena_cap, eb) }
                    })?;
                }
            }
        }
        if !grp.r#gen.is_null() {
            let mut ra = CGrpArgs {
                g,
                ..CGrpArgs::default()
            };
            host_op(GOP_GEN_RESET_TMP, &mut ra)?;
        }
        grp.codes_in_flight = false;
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_rows_if_over`.
            unsafe { sift_rs_group_rows_if_over(g.cast(), arena_cap, eb) }
        })
    })();
    // SAFETY: `old_cx` is the saved PG MemoryContext.
    unsafe { sift_r3_mcxt_switch(old_cx) };
    res
}

pub(crate) fn pack_plan_set(spec: &CSiftAggSpec, set: &mut CAggSet) -> bool {
    let nk = set.nk.max(0) as usize;
    if nk > SIFT_PACK_MAX_KEYS {
        return false;
    }
    let mut width = [0u8; SIFT_AGG_MAX_KEYS];
    let mut sign = [false; SIFT_AGG_MAX_KEYS];
    for i in 0..nk {
        // SAFETY: `set.kidx[i]` is within `0..spec.nkeys`.
        let typid = unsafe { (*spec.key.add(set.kidx[i] as usize)).typid };
        let (w, s) = group_pack_oid_width(typid);
        width[i] = w;
        sign[i] = s;
    }
    // SAFETY: `sift_pack_plan` reads `nk` items from `width`/`sign` and writes `set.pack`.
    unsafe {
        sift_pack_plan(
            width.as_ptr(),
            sign.as_ptr(),
            set.nk,
            (&raw mut set.pack).cast(),
        )
    }
}

pub(crate) unsafe fn presize_set_inner(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
) -> Result<(), SiftError> {
    // SAFETY: `g`, `set`, and `spec` are valid.
    let (grp, st) = unsafe { (&*g, &mut *set) };
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let spec = unsafe { &*grp.spec };
    let filtered = !spec.indexqual.is_null() || !spec.vqual.is_null() || !spec.jsonqual.is_null();
    let max_presize = if filtered {
        sift_agg_vexpr::group_ops::SET_FILTERED_PRESIZE_MAX
    } else {
        sift_agg_vexpr::group_ops::SET_PRESIZE_MAX
    };
    // SAFETY: `sift_rs_group_presize_room` is a pure read of `g` and `set`.
    let room = unsafe { sift_rs_group_presize_room(g.cast(), set.cast(), max_presize) };
    let target = presize_target(spec.groups_est, grp.nsets, filtered, room, st.nk);
    if target > 0 {
        let mut pa = CGrpArgs {
            g,
            set,
            u32_a: target,
            ..CGrpArgs::default()
        };
        host_op(GOP_HT_PRESIZE, &mut pa)?;
    }
    Ok(())
}
