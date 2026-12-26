//! Rust orchestration for `group_key_datums`, `group_agg_datum`, `group_tlht_next`,
//! `group_bulk_*`, `sift_agg_group_fold_rec`, `group_raise_overflow`, and `group_ht_any`.

use core::ffi::c_void;
use core::ptr;

use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::spec::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::agg::exec::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::agg::exec::common::sift_r3_mcxt_switch;
use crate::agg::exec::group::abi::{CAggSet, CSiftAggGroup};
use crate::agg::exec::group::cells::sift_rs_group_table_only;
use crate::agg::exec::group::dist_tiered::sift_ht_ext_ptr;
use crate::agg::exec::group::ext::sift_rs_group_ext_final;
use crate::agg::exec::group::out::{
    CGroupKeyCol, group_call_may_overflow, sift_rs_group_decode_keys, sift_rs_grouping_value,
};
use crate::agg::exec::group::rec::{
    CSiftAggAccIn, CSiftAggStrIn, group_bulk_free, sift_rs_group_acc_of_in,
    sift_rs_group_bulk_alloc_slot, sift_rs_group_bulk_needs_flush, sift_rs_group_bulk_pop,
    sift_rs_group_bulk_view, sift_rs_group_rec_state,
};
use crate::agg::exec::group::summary::sift_rs_group_tlht_next_slot;
use crate::agg::exec::spill::group_ops::sift_rs_group_spill_if_over;
use crate::agg::exec::{
    abi::agg::CAggAcc,
    common::{agg_is_ext, set_err},
    consts::{
        SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
        SAGG_GROUPING, SAGG_MIN,
    },
};
use crate::r3_apv_ffi::group_ffi::sift_rs_group_merge_acc;

use crate::agg::exec::leaf::first_cells::sift_r3_cstring_to_text_in;
use crate::agg::exec::leaf::{LOP_DIST_CALLBACK_OP, LOP_GROUP_DATUM_OP, SiftAggLeafArgs, leaf_op};

use crate::agg::exec::consts::AGG_KEYS_ALL;

pub(crate) unsafe fn group_key_datums_rs(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    ht: *const CSiftSaltedHT,
    s: *const CSiftAggSlot64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut cols = [CGroupKeyCol {
            kidx: 0,
            is_null: false,
            is_text: false,
            _pad: [0; 2],
            typid: 0,
            slen: 0,
            ival: 0,
            sptr: ptr::null(),
        }; SIFT_AGG_MAX_KEYS];
        let nc = sift_rs_group_decode_keys(g.cast(), set.cast(), ht, s, want, cols.as_mut_ptr());
        for col in cols.iter().take(nc) {
            let k = col.kidx as usize;
            *isnull.add(k) = col.is_null;
            if col.is_null {
                *values.add(k) = 0;
            } else if col.is_text {
                let st = sift_r3_cstring_to_text_in(
                    ptr::null_mut(),
                    col.sptr.cast(),
                    col.slen,
                    values.add(k),
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            } else {
                let st = group_int_datum_rs(col.typid, col.ival, values.add(k), err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        crate::agg::exec::leaf::resolve_genkeys_if_any((*g).gkeys, values, isnull, want, err)
    }
}

pub(crate) unsafe fn group_int_datum_rs(
    typid: u32,
    x: i64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match typid {
        INT2OID => {
            unsafe { *out = (x as i16 as u16) as u64 };
            SiftStatus::Ok
        }
        INT4OID | DATEOID => {
            unsafe { *out = (x as i32 as u32) as u64 };
            SiftStatus::Ok
        }
        BOOLOID => {
            unsafe { *out = u64::from(x != 0) };
            SiftStatus::Ok
        }
        NUMERICOID => {
            let mut a = SiftAggLeafArgs::default();
            a.u[0] = 6; // int64_to_numeric
            a.i[0] = x;
            let st = unsafe { leaf_op(LOP_GROUP_DATUM_OP, &mut a, err) };
            if st.is_ok() {
                unsafe { *out = a.u[1] };
            }
            st
        }
        _ => {
            unsafe { *out = x as u64 };
            SiftStatus::Ok
        }
    }
}

pub(crate) unsafe fn group_agg_datum_rs(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
    mask: u32,
    val_out: *mut u64,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let spec = (*g).spec;
        *isnull_out = false;
        let kind = (*a).kind;
        if kind == SAGG_GROUPING {
            *val_out = sift_rs_grouping_value(spec.cast(), (*a).arg.attno, mask) as u32 as u64;
            return SiftStatus::Ok;
        }
        if kind == SAGG_COUNT_STAR {
            *val_out = (*acc).n as u64;
            return SiftStatus::Ok;
        }
        if kind == SAGG_COUNT || kind == SAGG_COUNT_DISTINCT {
            *val_out = if kind == SAGG_COUNT_DISTINCT {
                (*acc).v0
            } else {
                (*acc).n as u64
            };
            return SiftStatus::Ok;
        }
        if kind == SAGG_ARG_MAX || kind == SAGG_ARG_MIN {
            let nul = (*acc).n == 0 || (*acc).aux != 0;
            *isnull_out = nul;
            if nul {
                *val_out = 0;
                return SiftStatus::Ok;
            }
            return group_int_datum_rs((*a).arg.typid, (*acc).v1, val_out, err);
        }
        if agg_is_ext(kind, (*a).arg.typid) {
            let (mut iv, mut fv, mut p, mut len) = (0i64, 0.0f64, ptr::null(), 0u32);
            let tag = sift_rs_group_ext_final(a.cast(), acc, &mut iv, &mut fv, &mut p, &mut len);
            if tag < 0 {
                set_err(err, SiftStatus::ErrRange, "value out of range: overflow");
                return SiftStatus::ErrRange;
            }
            *isnull_out = tag == 0;
            return match tag {
                0 => {
                    *val_out = 0;
                    SiftStatus::Ok
                }
                1 => {
                    *val_out = iv as u64;
                    SiftStatus::Ok
                }
                2 => {
                    *val_out = fv.to_bits();
                    SiftStatus::Ok
                }
                3 => {
                    *val_out = u64::from(iv != 0);
                    SiftStatus::Ok
                }
                _ => sift_r3_cstring_to_text_in(ptr::null_mut(), p.cast(), len, val_out, err),
            };
        }
        // Delegate generic agg / numeric / float8 / scaled numeric conversion to leaf op 8
        let mut la = SiftAggLeafArgs::default();
        la.u[0] = 8;
        la.p[0] = g.cast_mut().cast();
        la.p[1] = a.cast_mut().cast();
        la.p[2] = acc.cast_mut().cast();
        la.u[1] = u64::from(mask);
        let st = leaf_op(LOP_GROUP_DATUM_OP, &mut la, err);
        if st.is_ok() {
            *val_out = la.u[2];
            *isnull_out = la.u[3] != 0;
        }
        st
    }
}

pub(crate) unsafe fn sift_rs_group_tlht_next(
    g: *const CSiftAggGroup,
    set: *mut CAggSet,
    values: *mut u64,
    isnull: *mut bool,
    acc_out: *mut *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut bht: *const CSiftSaltedHT = ptr::null();
        let mut s: *const CSiftAggSlot64 = ptr::null();
        if !sift_rs_group_tlht_next_slot(set.cast(), &mut bht, &mut s) {
            *acc_out = ptr::null();
            return SiftStatus::Ok;
        }
        let st = group_key_datums_rs(g, set, bht, s, values, isnull, AGG_KEYS_ALL, err);
        if !st.is_ok() {
            return st;
        }
        *acc_out = sift_ht_ext_ptr(bht, s).cast();
        SiftStatus::Ok
    }
}

unsafe fn rec_state_rs(
    g: *mut CSiftAggGroup,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    out: *mut *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*(*g).set).nk > 0 {
            let st = sift_rs_group_table_only(g, (*g).set, err);
            if !st.is_ok() {
                return st;
            }
        }
        sift_rs_group_rec_state(g.cast(), key, str_in.cast(), key_nulls, out, err)
    }
}

pub(crate) unsafe fn sift_rs_group_bulk_settle(
    g: *mut CSiftAggGroup,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if !sift_rs_group_bulk_needs_flush(g.cast()) {
            return SiftStatus::Ok;
        }
        let spec = &*(*g).spec;
        let (mut keys, mut nulls, mut accs) = (ptr::null(), ptr::null(), ptr::null());
        let n = sift_rs_group_bulk_view(g.cast(), &mut keys, &mut nulls, &mut accs);
        let old = sift_r3_mcxt_switch((*g).cx);
        let mut res = SiftStatus::Ok;
        for r in 0..n as usize {
            let mut state = ptr::null_mut();
            let st = rec_state_rs(
                g,
                keys.add(r * spec.nkeys as usize),
                ptr::null(),
                *nulls.add(r),
                &mut state,
                err,
            );
            if !st.is_ok() {
                res = st;
                break;
            }
            for j in 0..spec.naggs as usize {
                let st = sift_rs_group_merge_acc(
                    g,
                    spec.agg.add(j),
                    state.add(*(*g).off.add(j) as usize).cast(),
                    accs.add(r * spec.naggs as usize + j),
                    err,
                );
                if !st.is_ok() {
                    res = st;
                    break;
                }
            }
            if !res.is_ok() {
                break;
            }
            let st = sift_rs_group_spill_if_over(g.cast(), err);
            if !st.is_ok() {
                res = st;
                break;
            }
        }
        sift_r3_mcxt_switch(old);
        group_bulk_free(g.cast());
        res
    }
}

pub(crate) unsafe fn sift_rs_group_bulk_next(
    g: *mut CSiftAggGroup,
    values: *mut u64,
    isnull: *mut bool,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let spec = &*(*g).spec;
        let set = &*(*g).set;
        let (mut key, mut acc, mut nulls) = (ptr::null(), ptr::null(), 0u64);
        if !sift_rs_group_bulk_pop(g.cast(), &mut key, &mut nulls, &mut acc) {
            *got_out = false;
            return SiftStatus::Ok;
        }
        for i in 0..set.nk as usize {
            let k = set.kidx[i] as usize;
            let nul = ((nulls >> i) & 1) != 0;
            *isnull.add(k) = nul;
            if nul {
                *values.add(k) = 0;
            } else {
                let st =
                    group_int_datum_rs((*spec.key.add(k)).typid, *key.add(k), values.add(k), err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        for j in 0..spec.naggs as usize {
            let dst = spec.nkeys as usize + j;
            let st = group_agg_datum_rs(
                g,
                spec.agg.add(j),
                acc.add(j),
                set.mask,
                values.add(dst),
                isnull.add(dst),
                err,
            );
            if !st.is_ok() {
                return st;
            }
        }
        *got_out = true;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_rs_group_bulk_any(
    g: *const CSiftAggGroup,
    fn_cb: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut accs = ptr::null();
        let n = sift_rs_group_bulk_view(g.cast(), ptr::null_mut(), ptr::null_mut(), &mut accs);
        let naggs = (*(*g).spec).naggs as usize;
        let mask = (*(*g).set).mask;
        for r in 0..n as usize {
            let mut hit = false;
            let st = crate::agg::exec::leaf::call_group_acc_fn(
                fn_cb,
                g.cast(),
                accs.add(r * naggs).cast(),
                mask,
                &mut hit,
                err,
            );
            if !st.is_ok() {
                return st;
            }
            if hit {
                *found_out = true;
                return SiftStatus::Ok;
            }
        }
        *found_out = false;
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_rs_group_fold_rec(
    g: *mut CSiftAggGroup,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    acc: *const CSiftAggAccIn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*g).frozen {
            set_err(
                err,
                SiftStatus::ErrInvariant,
                "a record of states reached a frozen table",
            );
            return SiftStatus::ErrInvariant;
        }
        let old = sift_r3_mcxt_switch((*g).cx);
        (*g).dist_done = true;
        let spec = &*(*g).spec;
        let bulk_slot = sift_rs_group_bulk_alloc_slot(g.cast(), key, key_nulls);
        if !bulk_slot.is_null() {
            for j in 0..spec.naggs as usize {
                let mut inp = CAggAcc {
                    n: 0,
                    v0: 0,
                    v1: 0,
                    aux: 0,
                };
                sift_rs_group_acc_of_in(spec.agg.add(j).cast(), acc.add(j).cast(), &mut inp);
                let st = sift_rs_group_merge_acc(
                    g,
                    spec.agg.add(j),
                    bulk_slot.add(j),
                    &raw const inp,
                    err,
                );
                if !st.is_ok() {
                    sift_r3_mcxt_switch(old);
                    return st;
                }
            }
            sift_r3_mcxt_switch(old);
            return SiftStatus::Ok;
        }
        let mut state = ptr::null_mut();
        let st = rec_state_rs(g, key, str_in, key_nulls, &mut state, err);
        if !st.is_ok() {
            sift_r3_mcxt_switch(old);
            return st;
        }
        for j in 0..spec.naggs as usize {
            let a = spec.agg.add(j);
            let mut inp = CAggAcc {
                n: 0,
                v0: 0,
                v1: 0,
                aux: 0,
            };
            sift_rs_group_acc_of_in(a.cast(), acc.add(j).cast(), &mut inp);
            let dst = state.add(*(*g).off.add(j) as usize);
            let ai = &*acc.add(j);
            if !ai.str_ptr.is_null() {
                let st = crate::agg::exec::leaf::leaf_void(
                    LOP_DIST_CALLBACK_OP,
                    &[
                        (&raw mut (*g).tx).cast(),
                        dst.cast(),
                        ai.str_ptr.cast_mut().cast(),
                    ],
                    &[1, u64::from((*a).kind == SAGG_MIN), u64::from(ai.len)],
                    &[],
                    err,
                );
                if !st.is_ok() {
                    sift_r3_mcxt_switch(old);
                    return st;
                }
            } else {
                let st = sift_rs_group_merge_acc(g, a, dst.cast(), &raw const inp, err);
                if !st.is_ok() {
                    sift_r3_mcxt_switch(old);
                    return st;
                }
            }
        }
        let st = sift_rs_group_spill_if_over(g.cast(), err);
        sift_r3_mcxt_switch(old);
        st
    }
}

pub(crate) unsafe fn sift_rs_group_key_datums(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    ht: *const CSiftSaltedHT,
    s: *const CSiftAggSlot64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { group_key_datums_rs(g, set, ht, s, values, isnull, want, err) }
}

pub(crate) unsafe fn sift_rs_group_agg_datum(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
    mask: u32,
    val_out: *mut u64,
    isnull_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { group_agg_datum_rs(g, a, acc, mask, val_out, isnull_out, err) }
}

pub(crate) unsafe fn sift_rs_group_raise_overflow(
    g: *const CSiftAggGroup,
    mask: u32,
    acc: *const CAggAcc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let spec = &*(*g).spec;
        for j in 0..spec.naggs as usize {
            let a = spec.agg.add(j);
            if group_call_may_overflow(a.cast()) {
                let (mut v, mut nul) = (0u64, false);
                let st = group_agg_datum_rs(g, a, acc.add(j), mask, &mut v, &mut nul, err);
                if !st.is_ok() {
                    return st;
                }
            }
        }
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_rs_group_ht_any(
    g: *const CSiftAggGroup,
    mask: u32,
    ht: *const CSiftSaltedHT,
    fn_cb: *mut c_void,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let h = &*ht;
        for i in 0..h.capacity as usize {
            if (*h.ctrl.add(i) & 0x80) == 0 {
                continue;
            }
            let acc = sift_ht_ext_ptr(ht, h.slots.add(i));
            let mut hit = false;
            let st = crate::agg::exec::leaf::call_group_acc_fn(
                fn_cb,
                g.cast(),
                acc.cast(),
                mask,
                &mut hit,
                err,
            );
            if !st.is_ok() {
                return st;
            }
            if hit {
                *found_out = true;
                return SiftStatus::Ok;
            }
        }
        *found_out = false;
        SiftStatus::Ok
    }
}
