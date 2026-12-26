//! Lifecycle (new/finish/overflow/emit/free) C-ABI drivers for `group::driver`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_agg_vexpr::group_ops::{all_keys_mask, is_text_oid, merge_may_raise};
use sift_host::SiftError;

use crate::agg1_exec_ffi::CAggAcc;
use crate::agg1_exec_ffi::group_compact::group_compact_eligible;
use crate::agg1_exec_ffi::group_compact_emit::group_compact_free;
use crate::agg1_exec_ffi::group_fast::sift_wide_batch_free;
use crate::agg1_exec_ffi::group_filter_derive::group_filter_free;
use crate::agg1_exec_ffi::group_out::group_call_may_overflow;
use crate::agg1_exec_ffi::group_rec::group_bulk_free;
use crate::agg1_exec_ffi::group_sets::sift_agg_spec_fold_set;
use crate::agg1_exec_ffi::group_summary::group_note_peak;
use crate::c_host::sift_host_free;
use crate::flip5_agg_exec::ht_twolevel::sift_tlht_destroy;
use crate::flip5_agg_exec::{CSiftSaltedHT, CSiftTwoLevelHT};
use crate::guard::{host_try, opt_slice, opt_slice_mut};
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::group_abi::CSiftAggGroup;
use crate::r3_aex_ffi::group_dist_ops::{group_dist_free, sift_rs_group_dist_finish};
use crate::r3_aex_ffi::group_dist_tiered::sift_ht_ext_ptr;
use crate::r3_aex_ffi::group_rows_replay::{
    sift_rs_group_rows_drain, sift_rs_group_rows_free, sift_rs_group_rows_held_next,
    sift_rs_group_rows_hold, sift_rs_group_rows_replay,
};
use crate::r3_aex_ffi::group_spill_ops::{
    sift_rs_group_mem_begin, sift_rs_group_mem_check, sift_rs_group_spill_all,
    sift_rs_group_spill_if_over, sift_rs_group_spill_next, sift_rs_group_spill_open,
    sift_rs_group_spill_own,
};
use crate::r3_aex_ffi::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::r3_core_ffi::memtrack::sift_mem_end;

use super::batch::{pack_plan_set, presize_set_inner};
use super::{
    CGrpArgs, GOP_BULK_NEXT, GOP_FINISH_C_PARTS, GOP_FREE_HOST, GOP_HASH_MEM_LIMIT,
    GOP_HELD_ANY_OVERFLOW, GOP_NEW_GROUP, GOP_NEW_TAIL, GOP_RAISE_OVERFLOW, GOP_SET_INIT_ALLOC,
    GOP_TABLES_NEXT_STEP, exact_float, host_op,
};

/// `sift_agg_group_new_within` / `sift_agg_group_new` driver.
pub(crate) unsafe fn group_new_run(
    spec: *const CSiftAggSpec,
    cx: *mut c_void,
    desc: *mut c_void,
    mut budget: u64,
    use_default_budget: bool,
) -> Result<*mut CSiftAggGroup, SiftError> {
    if use_default_budget {
        let mut ba = CGrpArgs::default();
        host_op(GOP_HASH_MEM_LIMIT, &mut ba)?;
        budget = ba.u64_a;
    }
    let mut na = CGrpArgs {
        ptr_a: spec.cast_mut().cast(),
        ptr_b: cx,
        ptr_c: desc,
        u64_a: budget,
        ..CGrpArgs::default()
    };
    host_op(GOP_NEW_GROUP, &mut na)?;
    let g = na.g;
    let old_cx = na.ptr_d;
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: `g` and `grp.spec` were initialized by `GOP_NEW_GROUP`.
        let grp = unsafe { &mut *g };
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        let sp = unsafe { &*grp.spec };
        let naggs = sp.naggs.max(0) as usize;
        for j in 0..naggs {
            // SAFETY: `grp.off` covers `max(naggs, 1)`.
            unsafe { *grp.off.add(j) = (j * size_of::<CAggAcc>()) as u32 };
        }
        grp.stride = (naggs.max(1) * size_of::<CAggAcc>()) as u32;
        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
        grp.fold = unsafe { sift_agg_spec_fold_set(spec.cast()) };
        for j in 0..naggs {
            // SAFETY: `j < naggs`.
            let call = unsafe { &*sp.agg.add(j) };
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            grp.may_overflow |= unsafe { group_call_may_overflow(sp.agg.add(j).cast()) };
            grp.merge_raises |= merge_may_raise(call.kind, call.arg.typid, exact_float());
        }
        let all = all_keys_mask(sp.nkeys);
        for s in 0..(grp.nsets.max(0) as usize) {
            // SAFETY: `s < grp.nsets`.
            let set_ptr = unsafe { grp.set.add(s) };
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            let st = unsafe { &mut *set_ptr };
            let mask = if sp.nsets == 0 {
                all
            } else {
                // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                unsafe { *sp.set_mask.add(s) }
            };
            st.owner = g;
            st.mask = mask;
            for i in 0..(sp.nkeys.max(0) as usize) {
                if ((mask >> i) & 1) != 0 {
                    st.kidx[st.nk as usize] = i as c_int;
                    st.nk += 1;
                }
            }
            st.packed = pack_plan_set(sp, st);
            st.wide = !st.packed
                && (st.nk > 1
                    || (st.nk == 1
                        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                        && is_text_oid(unsafe { (*sp.key.add(st.kidx[0] as usize)).typid })));
            st.plain_row = !sp.constant_groups;
            let mut sa = CGrpArgs {
                g,
                set: set_ptr,
                ..CGrpArgs::default()
            };
            host_op(GOP_SET_INIT_ALLOC, &mut sa)?;
            if sp.nsets == 0 && grp.ndist == 0 && st.nk > 0 {
                st.ht.lock_at = sp.lock_k;
            }
        }
        let mut fin = CGrpArgs {
            g,
            ptr_a: spec.cast_mut().cast(),
            ..CGrpArgs::default()
        };
        host_op(GOP_NEW_TAIL, &mut fin)?;
        // SAFETY: `sift_rs_group_spill_own` updates `grp.own_recs`.
        unsafe { sift_rs_group_spill_own(g.cast()) };
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_mem_begin`.
            unsafe { sift_rs_group_mem_begin(g.cast(), eb) }
        })?;
        for s in 0..(grp.nsets.max(0) as usize) {
            // SAFETY: `s < grp.nsets`.
            let set_ptr = unsafe { grp.set.add(s) };
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            if !unsafe { group_compact_eligible(g.cast(), set_ptr.cast()) } {
                // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                unsafe { presize_set_inner(g, set_ptr)? };
            }
        }
        Ok(())
    })();
    // SAFETY: `old_cx` is the saved PG MemoryContext.
    unsafe { sift_r3_mcxt_switch(old_cx.cast::<HostMemCtx>()) };
    res?;
    Ok(g)
}

/// `sift_agg_group_finish` driver.
pub(crate) unsafe fn group_finish_run(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    // SAFETY: `g` is valid.
    let grp = unsafe { &mut *g };
    // SAFETY: `grp.cx` is a valid PG MemoryContext.
    let old_cx = unsafe { sift_r3_mcxt_switch(grp.cx) };
    let res = (|| -> Result<(), SiftError> {
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_rows_drain`.
            unsafe { sift_rs_group_rows_drain(g.cast(), eb) }
        })?;
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_dist_finish`.
            unsafe { sift_rs_group_dist_finish(g, eb) }
        })?;
        let mut fa = CGrpArgs {
            g,
            flag_a: false,
            ..CGrpArgs::default()
        };
        host_op(GOP_FINISH_C_PARTS, &mut fa)?;
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_spill_if_over`.
            unsafe { sift_rs_group_spill_if_over(g.cast(), eb) }
        })?;
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_mem_check`.
            unsafe { sift_rs_group_mem_check(g.cast(), true, eb) }
        })?;
        if !grp.r#gen.is_null() {
            let mut ga = CGrpArgs {
                g,
                flag_a: true,
                ..CGrpArgs::default()
            };
            host_op(GOP_FINISH_C_PARTS, &mut ga)?;
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_mem_check`.
                unsafe { sift_rs_group_mem_check(g.cast(), true, eb) }
            })?;
        }
        grp.cur = 0;
        for s in 0..(grp.nsets.max(0) as usize) {
            // SAFETY: `s < grp.nsets`.
            let st = unsafe { &mut *grp.set.add(s) };
            st.emit_at = 0;
            st.tlht_bucket = 0;
            st.emitted = false;
        }
        if grp.spilled {
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_spill_all`.
                unsafe { sift_rs_group_spill_all(g.cast(), eb) }
            })?;
        }
        let mut ra = CGrpArgs {
            g,
            ..CGrpArgs::default()
        };
        host_op(GOP_RAISE_OVERFLOW, &mut ra)?;
        // SAFETY: `group_note_peak` updates `grp.peak_bytes`.
        unsafe { group_note_peak(g.cast()) };
        if grp.spilled {
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_spill_open`.
                unsafe { sift_rs_group_spill_open(g.cast(), eb) }
            })?;
        }
        Ok(())
    })();
    // SAFETY: `old_cx` is the saved PG MemoryContext.
    unsafe { sift_r3_mcxt_switch(old_cx) };
    res
}

/// `sift_agg_group_may_overflow` driver.
pub(crate) unsafe fn group_may_overflow_run(g: *const CSiftAggGroup) -> Result<bool, SiftError> {
    // SAFETY: `g` is checked.
    let Some(grp) = (unsafe { g.as_ref() }) else {
        return Ok(false);
    };
    if grp.merge_raises {
        return Ok(true);
    }
    if !grp.may_overflow {
        return Ok(false);
    }
    if grp.spill_overflow {
        return Ok(true);
    }
    let mut ha = CGrpArgs {
        g: g.cast_mut(),
        ..CGrpArgs::default()
    };
    host_op(GOP_HELD_ANY_OVERFLOW, &mut ha)?;
    Ok(ha.flag_a)
}

#[inline]
unsafe fn ht_next_occupied(ht: &CSiftSaltedHT, mut pos: u32) -> u32 {
    let cap = ht.capacity;
    if pos >= cap || ht.ctrl.is_null() {
        return cap;
    }
    // SAFETY: `ht.ctrl` covers `cap` bytes.
    let ctrl = unsafe { opt_slice(ht.ctrl, cap as usize) };
    while pos < cap {
        if (ctrl[pos as usize] & 0x80) != 0 {
            return pos;
        }
        pos += 1;
    }
    cap
}

unsafe fn tables_next_inner(
    g: *mut CSiftAggGroup,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: `g` and `grp.spec` are valid.
    let grp = unsafe { &mut *g };
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    let spec = unsafe { &*grp.spec };
    let nkeys = spec.nkeys.max(0) as usize;
    loop {
        while grp.cur < grp.nsets {
            // SAFETY: `grp.cur < grp.nsets`.
            let set_ptr = unsafe { grp.set.add(grp.cur as usize) };
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            let st = unsafe { &mut *set_ptr };
            // SAFETY: `isnull` and `values` cover `nkeys`.
            unsafe {
                opt_slice_mut(isnull, nkeys).fill(true);
                opt_slice_mut(values, nkeys).fill(0);
            }
            let acc_ptr: *const CAggAcc = if !st.cmp.is_null() || !st.tlht.is_null() {
                let mut ha = CGrpArgs {
                    g,
                    set: set_ptr,
                    ptr_a: values.cast(),
                    ptr_b: isnull.cast(),
                    u32_a: 0,
                    ..CGrpArgs::default()
                };
                host_op(GOP_TABLES_NEXT_STEP, &mut ha)?;
                ha.ptr_c.cast::<CAggAcc>()
            } else if st.nk == 0 {
                if st.emitted || !st.plain_row {
                    ptr::null()
                } else {
                    st.emitted = true;
                    st.plain.cast_const()
                }
            } else {
                let mut ht_ptr: *const CSiftSaltedHT =
                    if !st.it.is_null() { st.out } else { &st.ht };
                loop {
                    if !ht_ptr.is_null() {
                        // SAFETY: `ht_ptr` points to a live `CSiftSaltedHT`.
                        st.emit_at =
                            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                            u64::from(unsafe { ht_next_occupied(&*ht_ptr, st.emit_at as u32) });
                        // SAFETY: caller upholds C-ABI pointer and bounds invariants.
                        if st.emit_at < u64::from(unsafe { (*ht_ptr).capacity }) {
                            break;
                        }
                    }
                    if st.it.is_null() {
                        ht_ptr = ptr::null();
                        break;
                    }
                    let mut next_ht: *const c_void = ptr::null();
                    host_try(|eb| {
                        // SAFETY: delegates directly to `sift_rs_group_spill_next`.
                        unsafe { sift_rs_group_spill_next(set_ptr.cast(), &mut next_ht, eb) }
                    })?;
                    ht_ptr = next_ht.cast::<CSiftSaltedHT>();
                    if ht_ptr.is_null() {
                        break;
                    }
                }
                if ht_ptr.is_null() {
                    ptr::null()
                } else {
                    let slot_idx = st.emit_at as usize;
                    st.emit_at += 1;
                    // SAFETY: `slot_idx < ht.capacity`.
                    let slot_ptr = unsafe { (*ht_ptr).slots.add(slot_idx) };
                    let mut ka = CGrpArgs {
                        g,
                        set: set_ptr,
                        ptr_a: values.cast(),
                        ptr_b: isnull.cast(),
                        ptr_c: ht_ptr.cast_mut().cast(),
                        ptr_d: slot_ptr.cast(),
                        u32_a: 2,
                        ..CGrpArgs::default()
                    };
                    host_op(GOP_TABLES_NEXT_STEP, &mut ka)?;
                    // SAFETY: `sift_ht_ext_ptr` returns the accumulator array of `slot_ptr`.
                    unsafe { sift_ht_ext_ptr(ht_ptr, slot_ptr).cast::<CAggAcc>() }
                }
            };
            if acc_ptr.is_null() {
                grp.cur += 1;
                continue;
            }
            let mut da = CGrpArgs {
                g,
                set: set_ptr,
                ptr_a: values.cast(),
                ptr_b: isnull.cast(),
                ptr_c: acc_ptr.cast_mut().cast(),
                u32_a: 3,
                ..CGrpArgs::default()
            };
            host_op(GOP_TABLES_NEXT_STEP, &mut da)?;
            return Ok(true);
        }
        let mut more = false;
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_rows_replay`.
            unsafe { sift_rs_group_rows_replay(g.cast(), &mut more, eb) }
        })?;
        if !more {
            return Ok(false);
        }
    }
}

/// `group_tables_next` driver.
pub(crate) unsafe fn group_tables_next_run(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer and bounds invariants.
    unsafe { tables_next_inner(g, values.cast::<u64>(), isnull) }
}

/// `sift_agg_group_next` driver.
pub(crate) unsafe fn group_next_run(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    // SAFETY: `g` is valid.
    let grp = unsafe { &*g };
    if !grp.bulk.is_null() {
        let mut ha = CGrpArgs {
            g,
            ptr_a: values.cast(),
            ptr_b: isnull.cast(),
            ..CGrpArgs::default()
        };
        host_op(GOP_BULK_NEXT, &mut ha)?;
        Ok(ha.flag_b)
    } else {
        let mut held = false;
        host_try(|eb| {
            // SAFETY: delegates directly to `sift_rs_group_rows_hold`.
            unsafe { sift_rs_group_rows_hold(g.cast(), values.cast(), isnull, &mut held, eb) }
        })?;
        if held {
            let mut g_hit = false;
            host_try(|eb| {
                // SAFETY: delegates directly to `sift_rs_group_rows_held_next`.
                unsafe {
                    sift_rs_group_rows_held_next(g.cast(), values.cast(), isnull, &mut g_hit, eb)
                }
            })?;
            Ok(g_hit)
        } else {
            // SAFETY: caller upholds C-ABI pointer and bounds invariants.
            unsafe { tables_next_inner(g, values.cast::<u64>(), isnull) }
        }
    }
}

/// `sift_agg_group_free` driver.
pub(crate) unsafe fn group_free_run(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    // SAFETY: `g` is valid.
    let grp = unsafe { &mut *g };
    host_try(|eb| {
        // SAFETY: delegates directly to `sift_rs_group_rows_free`.
        unsafe { sift_rs_group_rows_free(g.cast(), eb) }
    })?;
    for s in 0..(grp.nsets.max(0) as usize) {
        // SAFETY: `s < grp.nsets`.
        unsafe { group_compact_free(grp.set.add(s).cast()) };
    }
    // SAFETY: pure Rust teardown helpers on `g`.
    unsafe {
        group_dist_free(g);
        group_filter_free(g.cast());
        group_bulk_free(g.cast());
    }
    if !grp.wb.buf.is_null() {
        // SAFETY: `grp.wb` was initialized via `sift_wide_batch_init`.
        unsafe { sift_wide_batch_free(&mut grp.wb) };
    }
    for s in 0..(grp.nsets.max(0) as usize) {
        // SAFETY: `s < grp.nsets`.
        let st = unsafe { &mut *grp.set.add(s) };
        if !st.tlht.is_null() {
            // SAFETY: `st.tlht` is a live `CSiftTwoLevelHT` allocated in PG memory.
            unsafe {
                sift_tlht_destroy(st.tlht.cast::<CSiftTwoLevelHT>());
                sift_host_free(st.tlht);
            }
            st.tlht = ptr::null_mut();
        }
    }
    if !grp.tx.chunks.is_null() {
        // SAFETY: `grp.tx.chunks` is a live PG MemoryContext.
        unsafe { sift_r3_mcxt_delete(grp.tx.chunks) };
    }
    let mut ha2 = CGrpArgs {
        g,
        ..CGrpArgs::default()
    };
    host_op(GOP_FREE_HOST, &mut ha2)?;
    // SAFETY: `grp.mt` is a valid `CSiftMemTracker` matching `CMemTracker`.
    unsafe { sift_mem_end((&raw mut grp.mt).cast()) };
    Ok(())
}
