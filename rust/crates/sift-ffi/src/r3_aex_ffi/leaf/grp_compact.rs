//! Rust orchestration replacing the multi-line C loops from
//! `agg_exec_host_grp1.c`, `agg_exec_host_grp2.c`, and `agg_exec_host_grp3.c`:
//! `group_dist_dict_rows`, `group_sets_{settle,unfold}`, `group_compact_*`,
//! `group_gid_fold_slice`, `group_bulk_*`, `sift_agg_group_fold_rec`,
//! `sift_agg_group_absorb`, `group_key_datums`, `group_agg_datum`,
//! `group_raise_overflow`, `group_ht_any`, `group_tlht_next`, and `group_ext_datum`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_LEN;

use crate::agg_exec_f2_ffi::{CSiftBatchSel, CSiftVec, SVEC_F64};
use crate::agg1_exec_ffi::group_compact::sift_rs_group_compact_batch;
use crate::agg1_exec_ffi::group_compact_emit::{
    group_compact_acc, group_compact_free, sift_rs_compact_next_slot, sift_rs_compact_slot_key,
    sift_rs_compact_slot_text, sift_rs_compact_upsert,
};
use crate::agg1_exec_ffi::group_dist_dict::sift_rs_group_dist_dict_filter;
use crate::agg1_exec_ffi::group_ext::sift_rs_group_ext_final;
use crate::agg1_exec_ffi::group_gid_compact::sift_rs_group_compact_gid_fold;
use crate::agg1_exec_ffi::group_gid_fold::{
    CCompactFoldFallback, CSliceFoldFallback, sift_rs_group_gid_fold_slice,
};
use crate::agg1_exec_ffi::group_out::{
    CGroupKeyCol, group_call_may_overflow, sift_rs_group_decode_keys, sift_rs_grouping_value,
    sift_rs_wide_acc_decimal,
};
use crate::agg1_exec_ffi::group_rec::CSiftAggStrIn;
use crate::agg1_exec_ffi::group_rec::{
    group_bulk_free, sift_rs_group_acc_of_in, sift_rs_group_bulk_alloc_slot,
    sift_rs_group_bulk_needs_flush, sift_rs_group_bulk_pop, sift_rs_group_bulk_view,
    sift_rs_group_rec_state,
};
use crate::agg1_exec_ffi::group_sets::{
    sift_rs_group_sets_parent, sift_rs_group_sets_plan, sift_rs_group_sets_pos,
};
use crate::agg1_exec_ffi::group_summary::{sift_agg_group_bytes, sift_rs_group_tlht_next_slot};
use crate::agg1_exec_ffi::{
    CAggAcc, SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
    SAGG_SUM_DISTINCT, agg_class_of_oid, agg_is_ext, alloc_pg_bytes, ht_bytes, set_err, vec_int_at,
    vec_is_valid,
};
use crate::c_host::{sift_host_check_interrupts, sift_host_free, sift_host_limit_get};
use crate::flip5_agg_exec::group_cmp::CSiftCompact;
use crate::flip5_agg_exec::ht::sift_rs_ht_reserve;
use crate::flip5_agg_exec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::r3_aex_ffi::group_abi::{CAggSet, CSiftAggGroup};
use crate::r3_aex_ffi::group_cells::sift_rs_group_table_only;
use crate::r3_aex_ffi::group_dist_tiered::sift_ht_ext_ptr;
use crate::r3_aex_ffi::group_spill::{group_slot_keys, sift_rs_group_slot_of};
use crate::r3_aex_ffi::group_spill_ops::{
    sift_rs_group_mem_check, sift_rs_group_spill_if_over, sift_rs_group_spill_next,
    sift_rs_group_spill_set, sift_rs_group_spill_sets,
};
use crate::r3_aex_ffi::sift_r3_mcxt_switch;
use crate::r3_apv_ffi::group_ffi::{sift_rs_group_fold_row, sift_rs_group_merge_acc};

use super::dist_rows::sift_r3_dist_row_to_dist_pg;
use super::first_cells::{group_row_takes_c, sift_r3_cstring_to_text_in};
use super::grp_rec_out::group_int_datum_rs;
use super::spill_stream::sift_r3_sp_arena_limit;
use super::{
    LOP_AGG_GEN_OP, LOP_GENKEYS_OP, LOP_GROUP_CALL_CB, LOP_GROUP_DATUM_OP, LOP_TLHT_GSPILL_OP,
    LQ_CHECK_INTERRUPTS, SiftAggLeafArgs, leaf_op, leaf_q,
};

const AGG_KEYS_ALL: u32 = u32::MAX;

#[inline]
unsafe fn ht_next_occ(ht: &CSiftSaltedHT, mut pos: u32) -> u32 {
    while pos < ht.capacity {
        if (unsafe { *ht.ctrl.add(pos as usize) } & 0x80) != 0 {
            break;
        }
        pos += 1;
    }
    pos
}

// ---- 1. `group_dist_dict_rows` ----

pub(crate) unsafe fn group_dist_dict_rows_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    j: i32,
    argvec: *const *mut CSiftVec,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut miss_rows = [0u16; VEC_LEN];
    let mut miss_slots = [ptr::null_mut::<CSiftAggSlot64>(); VEC_LEN];
    let mut n_miss = 0u16;
    let st = unsafe {
        sift_rs_group_dist_dict_filter(
            g.cast(),
            set.cast(),
            j,
            argvec,
            n,
            miss_rows.as_mut_ptr(),
            miss_slots.as_mut_ptr(),
            &mut n_miss,
            err,
        )
    };
    if !st.is_ok() {
        return st;
    }
    for i in 0..n_miss as usize {
        let st = unsafe {
            sift_r3_dist_row_to_dist_pg(g, set, j, argvec, miss_rows[i], miss_slots[i], err)
        };
        if !st.is_ok() {
            return st;
        }
    }
    SiftStatus::Ok
}

// ---- 2. `group_sets_settle` & `group_sets_unfold` ----

unsafe fn sets_fold_spill_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*set).nk == 0 {
            return SiftStatus::Ok;
        }
        let st = sift_rs_group_spill_set(g.cast(), set.cast(), err);
        if !st.is_ok() {
            return st;
        }
        if !(*set).spill.is_null() {
            let mut a = SiftAggLeafArgs::default();
            a.u[0] = 9; // sift_gspill_flush
            a.p[0] = (*set).spill;
            return leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err);
        }
        SiftStatus::Ok
    }
}

unsafe fn sets_fold_into_rs(
    g: *mut CSiftAggGroup,
    from: *const CAggSet,
    ht: *const CSiftSaltedHT,
    to: *mut CAggSet,
    limit: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let arena_mark = (*g).tx.cap;
        let naggs = (*(*g).spec).naggs as usize;
        if (*from).nk == 0 {
            for j in 0..naggs {
                let st = sift_rs_group_merge_acc(
                    g,
                    (*(*g).spec).agg.add(j),
                    (*to).plain.add(j),
                    (*from).plain.add(j),
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            }
            return SiftStatus::Ok;
        }
        let mut pos = [0i32; SIFT_AGG_MAX_KEYS];
        sift_rs_group_sets_pos(from.cast(), to.cast(), pos.as_mut_ptr());
        let h = &*ht;
        let mut i = ht_next_occ(h, 0);
        let mut n = 0u32;
        while i < h.capacity {
            let mut key = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [CSiftAggStrIn {
                p: ptr::null(),
                len: 0,
            }; SIFT_AGG_MAX_KEYS];
            let mut nulls = 0u64;
            let s = h.slots.add(i as usize);
            group_slot_keys(
                g.cast(),
                from.cast(),
                ht.cast(),
                s.cast(),
                key.as_mut_ptr(),
                str_in.as_mut_ptr().cast(),
                &mut nulls,
            );
            let mut to_nulls = 0u64;
            for k in 0..(*to).nk as usize {
                to_nulls |= ((nulls >> (pos[k] as u32)) & 1) << k;
            }
            let src = sift_ht_ext_ptr(ht, s).cast::<CAggAcc>();
            let dst = if (*to).nk == 0 {
                (*to).plain
            } else {
                let mut slot_out = ptr::null_mut();
                let st = sift_rs_group_slot_of(
                    g.cast(),
                    to.cast(),
                    (&raw mut (*to).ht).cast(),
                    key.as_ptr(),
                    str_in.as_ptr().cast(),
                    to_nulls,
                    &mut slot_out,
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
                sift_ht_ext_ptr(&(*to).ht, slot_out.cast()).cast::<CAggAcc>()
            };
            for j in 0..naggs {
                let st = sift_rs_group_merge_acc(
                    g,
                    (*(*g).spec).agg.add(j),
                    dst.add(j),
                    src.add(j),
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            }
            n = n.wrapping_add(1);
            if (n & 31) == 0 {
                leaf_q(LQ_CHECK_INTERRUPTS, ptr::null(), ptr::null(), 0);
                if (*to).nk > 0
                    && ht_bytes(&(*to).ht) + ((*g).tx.cap - (*g).tx.cap.min(arena_mark)) > limit
                {
                    let st = sets_fold_spill_rs(g, to, err);
                    if !st.is_ok() {
                        return st;
                    }
                }
            }
            i = ht_next_occ(h, i + 1);
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn group_sets_settle_rs(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !(*g).fold_owed {
            return SiftStatus::Ok;
        }
        (*g).fold_owed = false;
        let old = sift_r3_mcxt_switch((*g).cx);
        let fine = (*g).set.add((*g).fold as usize);
        let mut limit = u64::MAX;
        let st = if sift_rs_group_sets_plan(g.cast(), &mut limit) {
            let st = sift_rs_group_spill_set(g.cast(), fine.cast(), err);
            if !st.is_ok() {
                sift_r3_mcxt_switch(old);
                return st;
            }
            let mut a = SiftAggLeafArgs::default();
            a.u[0] = 6; // gspill_iter_begin(keep=false)
            a.p[0] = (*fine).spill;
            a.u[1] = ((*g).budget - (*g).dist_budget) / 4 * 3;
            a.u[2] = 0;
            let st = leaf_op(LOP_TLHT_GSPILL_OP, &mut a, err);
            if !st.is_ok() {
                sift_r3_mcxt_switch(old);
                return st;
            }
            let it = a.p[1];
            let mut res = SiftStatus::Ok;
            loop {
                let mut na = SiftAggLeafArgs::default();
                na.u[0] = 7; // gspill_iter_next
                na.p[0] = it;
                let st = leaf_op(LOP_TLHT_GSPILL_OP, &mut na, err);
                if !st.is_ok() {
                    res = st;
                    break;
                }
                let ht = na.p[1].cast::<CSiftSaltedHT>();
                if ht.is_null() {
                    break;
                }
                for t in 0..(*g).nsets as usize {
                    let target = (*g).set.add(t);
                    if target == fine {
                        continue;
                    }
                    leaf_q(LQ_CHECK_INTERRUPTS, ptr::null(), ptr::null(), 0);
                    let st = sets_fold_into_rs(g, fine, ht, target, limit, err);
                    if !st.is_ok() {
                        res = st;
                        break;
                    }
                    if (*g).own_recs {
                        let st = sets_fold_spill_rs(g, target, err);
                        if !st.is_ok() {
                            res = st;
                            break;
                        }
                    }
                }
                if !res.is_ok() {
                    break;
                }
            }
            let mut ea = SiftAggLeafArgs::default();
            ea.u[0] = 8; // gspill_iter_end
            ea.p[0] = it;
            let _ = leaf_op(LOP_TLHT_GSPILL_OP, &mut ea, err);
            res
        } else {
            let nsets = (*g).nsets as usize;
            let mut done = vec![false; nsets];
            done[(*g).fold as usize] = true;
            let mut res = SiftStatus::Ok;
            for nk in (0..=(*fine).nk).rev() {
                for t in 0..nsets {
                    if !done[t] && (*(*g).set.add(t)).nk == nk {
                        let p = sift_rs_group_sets_parent(g.cast(), t as i32, done.as_ptr());
                        if p < 0 {
                            set_err(
                                err,
                                SiftStatus::ErrInvariant,
                                "grouping set has no summed parent set",
                            );
                            res = SiftStatus::ErrInvariant;
                            break;
                        }
                        let from = (*g).set.add(p as usize);
                        let st =
                            sets_fold_into_rs(g, from, &(*from).ht, (*g).set.add(t), u64::MAX, err);
                        if !st.is_ok() {
                            res = st;
                            break;
                        }
                        done[t] = true;
                    }
                }
                if !res.is_ok() {
                    break;
                }
            }
            res
        };
        sift_r3_mcxt_switch(old);
        st
    }
}

pub(crate) unsafe fn group_sets_unfold_rs(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let st = unsafe { group_sets_settle_rs(g, err) };
    if st.is_ok() {
        unsafe { (*g).fold_off = true };
    }
    st
}

// ---- 3. `group_compact_*` & `group_gid_fold_slice` ----

pub(crate) unsafe fn group_compact_flush_rs(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    spill: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*set).cmp.is_null() {
            return SiftStatus::Ok;
        }
        let spill_at = (((*g).budget - (*g).dist_budget) / 4).min(sift_r3_sp_arena_limit());
        let old = sift_r3_mcxt_switch((*g).cx);
        let c = (*set).cmp.cast::<CSiftCompact>();
        let cap = if spill {
            let denom = u64::from((*g).stride) + size_of::<CSiftAggSlot64>() as u64 + 1;
            (*c).count.min((spill_at / denom).max(1024)) as u32
        } else {
            (*c).count.min(u64::from(u32::MAX)) as u32
        };
        let st = sift_rs_ht_reserve(&raw mut (*set).ht, cap, err);
        if !st.is_ok() {
            sift_r3_mcxt_switch(old);
            return st;
        }
        let mut at = 0u64;
        loop {
            let slot = sift_rs_compact_next_slot(c, &mut at);
            if slot.is_null() {
                break;
            }
            let mut ht_slot = ptr::null_mut();
            let st = sift_rs_compact_upsert(g.cast(), set.cast(), c, slot, &mut ht_slot, err);
            if !st.is_ok() {
                sift_r3_mcxt_switch(old);
                return st;
            }
            group_compact_acc(
                g.cast(),
                set.cast(),
                slot,
                sift_ht_ext_ptr(&(*set).ht, ht_slot).cast(),
            );
            if spill && sift_agg_group_bytes(g.cast()) >= spill_at {
                let st = sift_rs_group_spill_sets(g.cast(), err);
                if !st.is_ok() {
                    sift_r3_mcxt_switch(old);
                    return st;
                }
            }
        }
        let st = sift_rs_group_mem_check(g.cast(), true, err);
        group_compact_free(set.cast());
        (*set).cmp_off = true;
        sift_r3_mcxt_switch(old);
        st
    }
}

unsafe fn compact_state_fold_rs(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    state: *mut u64,
    v: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*v).r#type == SVEC_F64 && ((*a).kind == SAGG_SUM || (*a).kind == SAGG_AVG) {
            return sift_rs_group_fold_row(g, a, state.cast(), v, ptr::null(), r, err);
        }
        if vec_is_valid(&*v, usize::from(r)) {
            if (*a).kind == SAGG_SUM || (*a).kind == SAGG_AVG {
                let x = vec_int_at(&*v, usize::from(r));
                if (*a).arg.typid == INT8OID {
                    let s = ((i128::from(*state.add(2) as i64)) << 64) | i128::from(*state.add(1));
                    let sum = s.wrapping_add(i128::from(x));
                    *state.add(1) = sum as u64;
                    *state.add(2) = (sum >> 64) as u64;
                } else {
                    *state.add(1) = (*state.add(1)).wrapping_add(x as u64);
                }
            } else if (*a).kind == SAGG_MIN || (*a).kind == SAGG_MAX {
                let st = fold_two_word_acc(g, a, state, v, r, err);
                if !st.is_ok() {
                    return st;
                }
                return SiftStatus::Ok;
            }
            *state = (*state).wrapping_add(1);
        }
        SiftStatus::Ok
    }
}

unsafe fn fold_two_word_acc(
    g: *mut CSiftAggGroup,
    a: *const CSiftAggCall,
    st_p: *mut u64,
    v: *const CSiftVec,
    r: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut acc = CAggAcc {
            n: *st_p as i64,
            v0: *st_p.add(1),
            v1: 0,
            aux: 0,
        };
        let st = sift_rs_group_fold_row(g, a, &raw mut acc, v, ptr::null(), r, err);
        if st.is_ok() {
            *st_p = acc.n as u64;
            *st_p.add(1) = acc.v0;
        }
        st
    }
}

unsafe fn compact_gid_fold_rs(
    c: *mut CSiftCompact,
    g: *mut CSiftAggGroup,
    cslots: *const *mut u64,
    n: u16,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut gid_by_row = [0u32; VEC_LEN];
        let mut uniq = [ptr::null_mut::<u64>(); VEC_LEN];
        let naggs = ((*(*g).spec).naggs as usize).max(1);
        let mut fb = vec![
            CCompactFoldFallback {
                agg_idx: 0,
                wo: 0,
                is_f64_sum: false,
                all_valid: false,
            };
            naggs
        ];
        let n_fb = sift_rs_group_compact_gid_fold(
            c,
            g.cast(),
            cslots,
            n,
            argvec,
            gid_by_row.as_mut_ptr(),
            uniq.as_mut_ptr(),
            fb.as_mut_ptr(),
            naggs,
        );
        for item in fb.iter().take(n_fb) {
            let j = item.agg_idx as usize;
            let a = (*(*g).spec).agg.add(j);
            let v = *argvec.add(j);
            for k in 0..n as usize {
                let r = (*g).sel[k];
                if !item.all_valid && !vec_is_valid(&*v, usize::from(r)) {
                    continue;
                }
                let st_p = uniq[gid_by_row[usize::from(r)] as usize].add(item.wo as usize);
                if item.is_f64_sum {
                    let st = sift_rs_group_fold_row(g, a, st_p.cast(), v, ptr::null(), r, err);
                    if !st.is_ok() {
                        return st;
                    }
                } else {
                    let st = fold_two_word_acc(g, a, st_p, v, r, err);
                    if !st.is_ok() {
                        return st;
                    }
                }
            }
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn group_compact_key_datums_rs(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    slot: *const u64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = (*set).cmp.cast::<CSiftCompact>();
        for i in 0..(*set).nk as usize {
            let k = (*set).kidx[i] as usize;
            if ((want >> k) & 1) == 0 {
                continue;
            }
            let mut x = 0i64;
            let valid = sift_rs_compact_slot_key(c, slot, i as i32, &mut x);
            *isnull.add(k) = !valid;
            if !valid {
                *values.add(k) = 0;
            } else if i as i32 == (*c).strk {
                let mut p: *const c_char = ptr::null();
                let mut len = 0u32;
                sift_rs_compact_slot_text(c, slot, x, &mut p, &mut len);
                let st =
                    sift_r3_cstring_to_text_in(ptr::null_mut(), p.cast(), len, values.add(k), err);
                if !st.is_ok() {
                    return st;
                }
            } else {
                let typid = (*(*(*g).spec).key.add(k)).typid;
                let st = group_int_datum_rs(typid, x, values.add(k), err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        super::resolve_genkeys_if_any((*g).gkeys, values, isnull, want, err)
    }
}

// ---- Exported C-API entrypoints for `agg_exec_leaf_api.c` ----

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_sets_settle(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { group_sets_settle_rs(g, err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_sets_unfold(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { group_sets_unfold_rs(g, err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_compact_flush(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { group_compact_flush_rs(g, set, false, err) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_compact_batch_run(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    bs: *const CSiftBatchSel,
    keyvec: *const *mut CSiftVec,
    argvec: *const *mut CSiftVec,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cslots = [ptr::null_mut::<u64>(); VEC_LEN];
        let mut n = 0u16;
        let mut action = 0u8;
        let st = sift_rs_group_compact_batch(
            g.cast(),
            set.cast(),
            bs,
            keyvec,
            cslots.as_mut_ptr(),
            &mut n,
            &mut action,
            err,
        );
        if !st.is_ok() {
            return st;
        }
        match action {
            0 => {
                *handled_out = false;
                SiftStatus::Ok
            }
            1 => {
                *handled_out = true;
                SiftStatus::Ok
            }
            2 | 3 => {
                let st = group_compact_flush_rs(g, set, action == 3, err);
                *handled_out = false;
                st
            }
            4 => {
                let st = compact_gid_fold_rs((*set).cmp.cast(), g, cslots.as_ptr(), n, argvec, err);
                *handled_out = true;
                st
            }
            _ => {
                let c = &*(*set).cmp.cast::<CSiftCompact>();
                let naggs = (*(*g).spec).naggs as usize;
                for k in 0..n as usize {
                    let r = (*g).sel[k];
                    for j in 0..naggs {
                        let wo = *c.word.add(j);
                        if wo >= 0 {
                            let st = compact_state_fold_rs(
                                g,
                                (*(*g).spec).agg.add(j),
                                cslots[k].add(wo as usize),
                                *argvec.add(j),
                                r,
                                err,
                            );
                            if !st.is_ok() {
                                return st;
                            }
                        }
                    }
                }
                *handled_out = true;
                SiftStatus::Ok
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_gid_fold_slice_run(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    n: u16,
    argvec: *const *mut CSiftVec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let naggs = ((*(*g).spec).naggs as usize).max(1);
        let mut fb = vec![
            CSliceFoldFallback {
                agg_idx: 0,
                kind: 0,
                fc: 0,
                vbits: ptr::null(),
            };
            naggs
        ];
        let n_fb =
            sift_rs_group_gid_fold_slice(g.cast(), set.cast(), n, argvec, fb.as_mut_ptr(), naggs);
        for item in fb.iter().take(n_fb) {
            let j = item.agg_idx as usize;
            let a = (*(*g).spec).agg.add(j);
            let v = *argvec.add(j);
            let off = *(*g).off.add(j) as usize;
            if item.kind == 1 {
                for k in 0..n as usize {
                    let r = (*g).sel[k];
                    if group_row_takes_c(g, a, r) {
                        let acc = sift_ht_ext_ptr(&(*set).ht, (*g).slots[k]).add(off);
                        let mut la = SiftAggLeafArgs::default();
                        la.u[0] = 4; // agg_gen_fold
                        la.p[0] = (*g).r#gen;
                        la.p[1] = acc.cast();
                        la.p[2] = argvec.cast_mut().cast();
                        la.i[0] = j as i64;
                        la.u[1] = u64::from(r);
                        let st = leaf_op(LOP_AGG_GEN_OP, &mut la, err);
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
            } else {
                let v2 = *argvec.add((*(*g).spec).naggs as usize + j);
                for k in 0..n as usize {
                    let r = (*g).sel[k];
                    if group_row_takes_c(g, a, r) {
                        let acc = sift_ht_ext_ptr(&(*set).ht, (*g).slots[k]).add(off);
                        let st = sift_rs_group_fold_row(g, a, acc.cast(), v, v2, r, err);
                        if !st.is_ok() {
                            return st;
                        }
                    }
                }
            }
        }
        SiftStatus::Ok
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_compact_any(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    fn_cb: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let naggs = ((*(*g).spec).naggs as usize).max(1);
        let mut acc = vec![
            CAggAcc {
                n: 0,
                v0: 0,
                v1: 0,
                aux: 0
            };
            naggs
        ];
        let mut at = 0u64;
        let mut found = false;
        while !found {
            let slot = sift_rs_compact_next_slot((*set).cmp.cast(), &mut at);
            if slot.is_null() {
                break;
            }
            group_compact_acc(g.cast(), set.cast(), slot, acc.as_mut_ptr());
            let mut la = SiftAggLeafArgs::default();
            la.u[0] = 3; // GroupAccFn(g, mask, acc)
            la.p[0] = fn_cb;
            la.p[1] = g.cast_mut().cast();
            la.p[2] = acc.as_mut_ptr().cast();
            la.u[1] = u64::from((*set).mask);
            let st = leaf_op(LOP_GROUP_CALL_CB, &mut la, err);
            if !st.is_ok() {
                return st;
            }
            found = la.u[2] != 0;
        }
        *found_out = found;
        SiftStatus::Ok
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_compact_next(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    values: *mut u64,
    isnull: *mut bool,
    acc_out: *mut *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let c = (*set).cmp.cast::<CSiftCompact>();
        let slot = sift_rs_compact_next_slot(c, &raw mut (*set).emit_at);
        if slot.is_null() {
            *acc_out = ptr::null();
            return SiftStatus::Ok;
        }
        if (*c).emit_acc.is_null() {
            let bytes = ((*(*g).spec).naggs as usize).max(1) * size_of::<CAggAcc>();
            let mem = alloc_pg_bytes((*g).cx, bytes, 8, false, err);
            if mem.is_null() {
                return SiftStatus::ErrOom;
            }
            (*c).emit_acc = mem.cast();
        }
        let st = group_compact_key_datums_rs(g, set, slot, values, isnull, AGG_KEYS_ALL, err);
        if !st.is_ok() {
            return st;
        }
        group_compact_acc(g.cast(), set.cast(), slot, (*c).emit_acc.cast());
        *acc_out = (*c).emit_acc.cast();
        SiftStatus::Ok
    }
}
