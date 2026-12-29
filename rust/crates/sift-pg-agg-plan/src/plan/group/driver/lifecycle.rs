use super::batch::{pack_plan_set, presize_set_inner};
use super::{CGrpArgs, exact_float};
use crate::c::sift_host_free;
use crate::guard::{call_host, opt_slice, opt_slice_mut};
use crate::hooks::{
    group_bulk_free, group_call_may_overflow, group_compact_eligible, group_compact_free,
    group_filter_free, group_note_peak, sift_agg_spec_fold_set, sift_ht_ext_ptr, sift_mem_end,
    sift_tlht_destroy, sift_wide_batch_free,
};
use crate::hooks::{group_dist_free, sift_rs_group_dist_finish};
use crate::hooks::{
    group_spill_own as sift_rs_group_spill_own, sift_rs_group_mem_begin, sift_rs_group_mem_check,
    sift_rs_group_spill_all, sift_rs_group_spill_if_over, sift_rs_group_spill_next,
    sift_rs_group_spill_open,
};
use crate::hooks::{
    sift_rs_group_rows_drain, sift_rs_group_rows_free, sift_rs_group_rows_held_next,
    sift_rs_group_rows_hold, sift_rs_group_rows_replay,
};
use crate::plan::group::node::{
    host_finish_cparts, host_free_host, host_hash_mem_limit, host_held_any_overflow,
    host_new_group, host_new_tail, host_raise_overflow, host_set_init_alloc,
};
use sift_pg_agg_exec::leaf::grp_compact::sift_rs_group_compact_next;
use sift_pg_agg_exec::leaf::grp_rec_out::{
    sift_rs_group_agg_datum, sift_rs_group_bulk_next, sift_rs_group_key_datums,
    sift_rs_group_tlht_next,
};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_vexpr::group::{all_keys_mask, is_text_oid, merge_may_raise};
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CAggAcc;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::externs::{sift_cpg_mcxt_switch as sift_r3_mcxt_switch, sift_r3_mcxt_delete};
use sift_pg_agg_abi::group::CSiftAggGroup;
use sift_pg_agg_abi::vector::{CSiftSaltedHT, CSiftTwoLevelHT};
use sift_pg_base::host_result;
pub unsafe fn group_new_run(
    spec: *const CSiftAggSpec,
    cx: *mut HostMemCtx,
    desc: *mut sift_abi::PgNode,
    mut budget: u64,
    use_default_budget: bool,
) -> Result<*mut CSiftAggGroup, SiftError> {
    unsafe {
        if use_default_budget {
            let mut ba = CGrpArgs::default();
            host_hash_mem_limit(&mut ba)?;
            budget = ba.u64_a;
        }
        let mut na = CGrpArgs {
            ptr_a: spec.cast_mut().cast(),
            ptr_b: cx.cast(),
            ptr_c: desc.cast(),
            u64_a: budget,
            ..CGrpArgs::default()
        };
        host_new_group(&mut na)?;
        let g = na.g;
        let old_cx = na.ptr_d;
        let res = (|| -> Result<(), SiftError> {
            let grp = &mut *g;
            let sp = &*grp.spec;
            let naggs = sp.naggs.max(0) as usize;
            for j in 0..naggs {
                *grp.off.add(j) = (j * size_of::<CAggAcc>()) as u32;
            }
            grp.stride = (naggs.max(1) * size_of::<CAggAcc>()) as u32;
            grp.fold = sift_agg_spec_fold_set(spec.cast());
            for j in 0..naggs {
                let call = &*sp.agg.add(j);
                grp.may_overflow |= group_call_may_overflow(sp.agg.add(j).cast());
                grp.merge_raises |= merge_may_raise(call.kind, call.arg.typid, exact_float());
            }
            let all = all_keys_mask(sp.nkeys);
            for s in 0..(grp.nsets.max(0) as usize) {
                let set_ptr = grp.set.add(s);
                let st = &mut *set_ptr;
                let mask = if sp.nsets == 0 {
                    all
                } else {
                    *sp.set_mask.add(s)
                };
                st.owner = g;
                st.mask = mask;
                for i in 0..(sp.nkeys.max(0) as usize) {
                    if ((mask >> i) & 1) != 0 {
                        st.kidx[st.nk as usize] = i as i32;
                        st.nk += 1;
                    }
                }
                st.packed = pack_plan_set(sp, st);
                st.wide = !st.packed
                    && (st.nk > 1
                        || (st.nk == 1 && is_text_oid((*sp.key.add(st.kidx[0] as usize)).typid)));
                st.plain_row = !sp.constant_groups;
                let mut sa = CGrpArgs {
                    g,
                    set: set_ptr,
                    ..CGrpArgs::default()
                };
                host_set_init_alloc(&mut sa)?;
                if sp.nsets == 0 && grp.ndist == 0 && st.nk > 0 {
                    st.ht.lock_at = sp.lock_k;
                }
            }
            let mut fin = CGrpArgs {
                g,
                ptr_a: spec.cast_mut().cast(),
                ..CGrpArgs::default()
            };
            host_new_tail(&mut fin)?;
            sift_rs_group_spill_own(g.cast());
            sift_rs_group_mem_begin(g.cast())?;
            for s in 0..(grp.nsets.max(0) as usize) {
                let set_ptr = grp.set.add(s);
                if !group_compact_eligible(g.cast(), set_ptr.cast()) {
                    presize_set_inner(g, set_ptr)?;
                }
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old_cx.cast::<HostMemCtx>());
        res?;
        Ok(g)
    }
}
pub unsafe fn group_finish_run(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        let grp = &mut *g;
        let old_cx = sift_r3_mcxt_switch(grp.cx);
        let res = (|| -> Result<(), SiftError> {
            sift_rs_group_rows_drain(g.cast())?;
            host_result!(sift_rs_group_dist_finish(g))?;
            let mut fa = CGrpArgs {
                g,
                flag_a: false,
                ..CGrpArgs::default()
            };
            host_finish_cparts(&mut fa)?;
            sift_rs_group_spill_if_over(g.cast())?;
            sift_rs_group_mem_check(g.cast(), true)?;
            if !grp.r#gen.is_null() {
                let mut ga = CGrpArgs {
                    g,
                    flag_a: true,
                    ..CGrpArgs::default()
                };
                host_finish_cparts(&mut ga)?;
                sift_rs_group_mem_check(g.cast(), true)?;
            }
            grp.cur = 0;
            for s in 0..(grp.nsets.max(0) as usize) {
                let st = &mut *grp.set.add(s);
                st.emit_at = 0;
                st.tlht_bucket = 0;
                st.emitted = false;
            }
            if grp.spilled {
                sift_rs_group_spill_all(g.cast())?;
            }
            let mut ra = CGrpArgs {
                g,
                ..CGrpArgs::default()
            };
            host_raise_overflow(&mut ra)?;
            group_note_peak(g.cast());
            if grp.spilled {
                sift_rs_group_spill_open(g.cast())?;
            }
            Ok(())
        })();
        sift_r3_mcxt_switch(old_cx);
        res
    }
}
pub unsafe fn group_may_overflow_run(g: *const CSiftAggGroup) -> Result<bool, SiftError> {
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
    host_held_any_overflow(&mut ha)?;
    Ok(ha.flag_a)
}
#[inline]
fn ht_next_occupied(ht: &CSiftSaltedHT, mut pos: u32) -> u32 {
    let cap = ht.capacity;
    if pos >= cap || ht.ctrl.is_null() {
        return cap;
    }
    let ctrl = unsafe { opt_slice(ht.ctrl, cap as usize) };
    while pos + 8 <= cap {
        let idx = pos as usize;
        let w = u64::from_le_bytes([
            ctrl[idx],
            ctrl[idx + 1],
            ctrl[idx + 2],
            ctrl[idx + 3],
            ctrl[idx + 4],
            ctrl[idx + 5],
            ctrl[idx + 6],
            ctrl[idx + 7],
        ]);
        let occ = w & 0x8080_8080_8080_8080;
        if occ != 0 {
            return pos + (occ.trailing_zeros() >> 3);
        }
        pos += 8;
    }
    while pos < cap {
        if (ctrl[pos as usize] & 0x80) != 0 {
            return pos;
        }
        pos += 1;
    }
    cap
}
pub(crate) unsafe fn tables_next_inner(
    g: *mut CSiftAggGroup,
    values: *mut u64,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let grp = &mut *g;
        let spec = &*grp.spec;
        let nkeys = spec.nkeys.max(0) as usize;
        let naggs = spec.naggs.max(0) as usize;
        loop {
            while grp.cur < grp.nsets {
                let set_ptr = grp.set.add(grp.cur as usize);
                let st = &mut *set_ptr;
                opt_slice_mut(isnull, nkeys).fill(true);
                opt_slice_mut(values, nkeys).fill(0);
                let acc_ptr: *const CAggAcc = if !st.cmp.is_null() {
                    let mut acc = ptr::null();
                    call_host(|eb| {
                        sift_rs_group_compact_next(
                            g.cast(),
                            set_ptr.cast(),
                            values,
                            isnull,
                            &raw mut acc,
                            eb,
                        )
                    })?;
                    acc.cast::<CAggAcc>()
                } else if !st.tlht.is_null() {
                    let mut acc = ptr::null();
                    sift_rs_group_tlht_next(
                        g.cast(),
                        set_ptr.cast(),
                        values,
                        isnull,
                        &raw mut acc,
                    )?;
                    acc.cast::<CAggAcc>()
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
                            st.emit_at = u64::from(ht_next_occupied(&*ht_ptr, st.emit_at as u32));
                            if st.emit_at < u64::from((*ht_ptr).capacity) {
                                break;
                            }
                        }
                        if st.it.is_null() {
                            ht_ptr = ptr::null();
                            break;
                        }
                        let next_ht = sift_rs_group_spill_next(set_ptr.cast())?;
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
                        let slot_ptr = (*ht_ptr).slots.add(slot_idx);
                        sift_rs_group_key_datums(
                            g.cast(),
                            set_ptr.cast(),
                            ht_ptr.cast(),
                            &*slot_ptr.cast(),
                            values,
                            isnull,
                            u32::MAX,
                        )?;
                        sift_ht_ext_ptr(ht_ptr, slot_ptr).cast::<CAggAcc>()
                    }
                };
                if acc_ptr.is_null() {
                    grp.cur += 1;
                    continue;
                }
                let mask = st.mask;
                for j in 0..naggs {
                    sift_rs_group_agg_datum(
                        g.cast(),
                        spec.agg.add(j).cast(),
                        acc_ptr.add(j).cast(),
                        mask,
                        values.add(nkeys + j),
                        isnull.add(nkeys + j),
                    )?;
                }
                return Ok(true);
            }
            if !sift_rs_group_rows_replay(g.cast())? {
                return Ok(false);
            }
        }
    }
}
pub unsafe fn group_next_run(
    g: *mut CSiftAggGroup,
    values: *mut usize,
    isnull: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let grp = &*g;
        if !grp.bulk.is_null() {
            let mut got = false;
            sift_rs_group_bulk_next(g.cast(), values.cast::<u64>(), isnull, &raw mut got)?;
            Ok(got)
        } else {
            if sift_rs_group_rows_hold(g.cast(), values, isnull)? {
                sift_rs_group_rows_held_next(g.cast(), values, isnull)
            } else {
                tables_next_inner(g, values.cast::<u64>(), isnull)
            }
        }
    }
}
pub unsafe fn group_free_run(g: *mut CSiftAggGroup) -> Result<(), SiftError> {
    unsafe {
        let grp = &mut *g;
        sift_rs_group_rows_free(g.cast())?;
        for s in 0..(grp.nsets.max(0) as usize) {
            group_compact_free(grp.set.add(s).cast());
        }
        group_dist_free(g);
        group_filter_free(g.cast());
        group_bulk_free(g.cast());
        if !grp.wb.buf.is_null() {
            sift_wide_batch_free(&mut grp.wb);
        }
        for s in 0..(grp.nsets.max(0) as usize) {
            let st = &mut *grp.set.add(s);
            if !st.tlht.is_null() {
                sift_tlht_destroy(st.tlht.cast::<CSiftTwoLevelHT>());
                sift_host_free(st.tlht);
                st.tlht = ptr::null_mut();
            }
        }
        if !grp.tx.chunks.is_null() {
            sift_r3_mcxt_delete(grp.tx.chunks);
        }
        let mut ha2 = CGrpArgs {
            g,
            ..CGrpArgs::default()
        };
        host_free_host(&mut ha2)?;
        sift_mem_end((&raw mut grp.mt).cast());
        Ok(())
    }
}
