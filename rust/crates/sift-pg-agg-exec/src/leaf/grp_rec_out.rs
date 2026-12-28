use crate::abi::agg::CAggAcc;
use crate::abi::pg_leaves::c_try;
use crate::abi::spec::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::common::acc_count;
use crate::common::{agg_is_ext, set_err};
use crate::consts::AGG_KEYS_ALL;
use crate::consts::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_MIN,
};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::sift_rs_group_table_only;
use crate::group::dist_tiered::sift_ht_ext_ptr;
use crate::group::ext::sift_rs_group_ext_final;
use crate::group::out::{
    CGroupKeyCol, group_call_may_overflow, sift_rs_group_decode_keys, sift_rs_grouping_value,
};
use crate::group::rec::{
    CSiftAggAccIn, CSiftAggStrIn, group_bulk_free, group_rec_state, sift_rs_group_acc_of_in,
    sift_rs_group_bulk_alloc_slot, sift_rs_group_bulk_needs_flush, sift_rs_group_bulk_pop,
    sift_rs_group_bulk_view,
};
use crate::group::summary::sift_rs_group_tlht_next_slot;
use crate::host::sift_rs_group_merge_acc;
use crate::leaf::LeafOp;
use crate::leaf::SiftAggLeafArgs;
use crate::shared::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use crate::spill::group_ops::sift_rs_group_spill_if_over;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub unsafe fn group_key_datums_rs(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    ht: *const CSiftSaltedHT,
    s: &CSiftAggSlot64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut cols = [CGroupKeyCol::default(); SIFT_AGG_MAX_KEYS];
        let nc = sift_rs_group_decode_keys(g.cast(), set.cast(), ht, s, want, cols.as_mut_ptr());
        let needs_pg = cols[..nc]
            .iter()
            .any(|c| !c.is_null && (c.is_text || c.typid == NUMERICOID));
        if needs_pg {
            c_try(|| {
                for col in &cols[..nc] {
                    let k = col.kidx as usize;
                    *isnull.add(k) = col.is_null;
                    *values.add(k) = if col.is_null {
                        0
                    } else if col.is_text {
                        crate::abi::pg_sys::cstring_to_text_with_len(
                            col.sptr.cast_mut().cast(),
                            col.slen as i32,
                        )
                        .addr() as u64
                    } else if col.typid == NUMERICOID {
                        crate::abi::pg_sys::int64_to_numeric(col.ival).addr() as u64
                    } else {
                        int_datum_fast(col.typid, col.ival)
                    };
                }
            })?;
        } else {
            for col in &cols[..nc] {
                let k = col.kidx as usize;
                *isnull.add(k) = col.is_null;
                *values.add(k) = if col.is_null {
                    0
                } else {
                    int_datum_fast(col.typid, col.ival)
                };
            }
        }
        crate::leaf::resolve_genkeys_if_any((*g).gkeys, values, isnull, want)
    }
}
#[inline(always)]
fn int_datum_fast(typid: u32, x: i64) -> u64 {
    match typid {
        INT2OID => x as u16 as u64,
        INT4OID | DATEOID => x as u32 as u64,
        BOOLOID => u64::from(x != 0),
        _ => x as u64,
    }
}
pub(super) unsafe fn text_datum(bytes: *const u8, len: u32) -> Result<u64, SiftError> {
    unsafe {
        c_try(|| {
            crate::abi::pg_sys::cstring_to_text_with_len(bytes.cast_mut().cast(), len as i32)
                as usize as u64
        })
    }
}
pub(super) fn int_datum(typid: u32, x: i64) -> Result<u64, SiftError> {
    Ok(match typid {
        INT2OID => x as u16 as u64,
        INT4OID | DATEOID => x as u32 as u64,
        BOOLOID => u64::from(x != 0),
        NUMERICOID => unsafe { c_try(|| crate::abi::pg_sys::int64_to_numeric(x) as usize as u64)? },
        _ => x as u64,
    })
}
pub(crate) unsafe fn agg_datum(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
    mask: u32,
) -> Result<(u64, bool), SiftError> {
    unsafe {
        let kind = (*a).kind;
        let datum = match kind {
            SAGG_GROUPING => {
                sift_rs_grouping_value((*g).spec.cast(), (*a).arg.attno, mask) as u32 as u64
            }
            SAGG_COUNT_STAR | SAGG_COUNT | SAGG_COUNT_DISTINCT => acc_count(&*a, &*acc) as u64,
            SAGG_ARG_MAX | SAGG_ARG_MIN => {
                if (*acc).n == 0 || (*acc).aux != 0 {
                    return Ok((0, true));
                }
                int_datum((*a).arg.typid, (*acc).v1)?
            }
            _ if agg_is_ext(kind, (*a).arg.typid) => {
                let (mut iv, mut fv, mut p, mut len) = (0i64, 0.0f64, ptr::null(), 0u32);
                match sift_rs_group_ext_final(a.cast(), &*acc, &mut iv, &mut fv, &mut p, &mut len) {
                    tag if tag < 0 => return Err(SiftError::range("value out of range: overflow")),
                    0 => return Ok((0, true)),
                    1 => iv as u64,
                    2 => fv.to_bits(),
                    3 => u64::from(iv != 0),
                    _ => text_datum(p.cast(), len)?,
                }
            }
            _ => {
                let args = SiftAggLeafArgs::new(
                    &[
                        g.cast_mut().cast(),
                        a.cast_mut().cast(),
                        acc.cast_mut().cast(),
                    ],
                    &[8, u64::from(mask)],
                    &[],
                );
                let [_, _, value, null_flag, ..] = args.dispatch(LeafOp::GroupDatumOp as u32)?.u;
                return Ok((value, null_flag != 0));
            }
        };
        Ok((datum, false))
    }
}
pub unsafe fn sift_rs_group_tlht_next(
    g: *const CSiftAggGroup,
    set: *mut CAggSet,
    values: *mut u64,
    isnull: *mut bool,
    acc_out: *mut *const CAggAcc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut bht, mut s) = (ptr::null(), ptr::null());
        if !sift_rs_group_tlht_next_slot(set.cast(), &mut bht, &mut s) {
            *acc_out = ptr::null();
            return SiftStatus::Ok;
        }
        crate::try_status!(sift_rs_group_key_datums(SiftRsGroupKeyDatumsArgs {
            g,
            set,
            ht: bht,
            s: &*s,
            values,
            isnull,
            want: AGG_KEYS_ALL,
            err
        }));
        *acc_out = sift_ht_ext_ptr(bht, s).cast();
        SiftStatus::Ok
    }
}
unsafe fn rec_state_rs(
    g: *mut CSiftAggGroup,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    out: &mut *mut u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if (*(*g).set).nk > 0 {
            crate::try_status!(sift_rs_group_table_only(g, (*g).set, err));
        }
        crate::common::status(
            group_rec_state(g, key, str_in, key_nulls).map(|state| *out = state),
            err,
        )
    }
}
pub unsafe fn sift_rs_group_bulk_settle(g: *mut CSiftAggGroup, err: &mut SiftErrBuf) -> SiftStatus {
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
pub unsafe fn sift_rs_group_bulk_next(
    g: *mut CSiftAggGroup,
    values: *mut u64,
    isnull: *mut bool,
    got_out: *mut bool,
    err: &mut SiftErrBuf,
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
                crate::try_status!(crate::common::status(
                    int_datum((*spec.key.add(k)).typid, *key.add(k)).map(|v| *values.add(k) = v),
                    err
                ));
            }
        }
        for j in 0..spec.naggs as usize {
            let dst = spec.nkeys as usize + j;
            crate::try_status!(sift_rs_group_agg_datum(
                g,
                spec.agg.add(j),
                acc.add(j),
                set.mask,
                values.add(dst),
                isnull.add(dst),
                err,
            ));
        }
        *got_out = true;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_group_bulk_any(
    g: *const CSiftAggGroup,
    fn_cb: *mut c_void,
    found_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut accs = ptr::null();
        let n = sift_rs_group_bulk_view(g.cast(), ptr::null_mut(), ptr::null_mut(), &mut accs);
        let naggs = (*(*g).spec).naggs as usize;
        let mask = (*(*g).set).mask;
        for r in 0..n as usize {
            let mut hit = false;
            crate::try_status!(crate::leaf::call_group_acc_fn(
                fn_cb,
                g.cast(),
                accs.add(r * naggs).cast(),
                mask,
                &mut hit,
                err,
            ));
            if hit {
                *found_out = true;
                return SiftStatus::Ok;
            }
        }
        *found_out = false;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_group_fold_rec(
    g: *mut CSiftAggGroup,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    acc: *const CSiftAggAccIn,
    err: &mut SiftErrBuf,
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
                sift_rs_group_acc_of_in(spec.agg.add(j).cast(), acc.add(j), &mut inp);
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
            sift_rs_group_acc_of_in(a.cast(), acc.add(j), &mut inp);
            let dst = state.add(*(*g).off.add(j) as usize);
            let ai = &*acc.add(j);
            if !ai.str_ptr.is_null() {
                let st = crate::leaf::leaf_void(
                    LeafOp::DistCallbackOp as u32,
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
#[derive(Debug)]
pub struct SiftRsGroupKeyDatumsArgs<'a0, 'a1> {
    pub g: *const CSiftAggGroup,
    pub set: *const CAggSet,
    pub ht: *const CSiftSaltedHT,
    pub s: &'a0 CSiftAggSlot64,
    pub values: *mut u64,
    pub isnull: *mut bool,
    pub want: u32,
    pub err: &'a1 mut SiftErrBuf,
}
pub unsafe fn sift_rs_group_key_datums(
    SiftRsGroupKeyDatumsArgs {
        g,
        set,
        ht,
        s,
        values,
        isnull,
        want,
        err,
    }: SiftRsGroupKeyDatumsArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            group_key_datums_rs(g, set, ht, s, values, isnull, want),
            err,
        )
    }
}
pub unsafe fn sift_rs_group_agg_datum(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
    mask: u32,
    val_out: *mut u64,
    isnull_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            agg_datum(g, a, acc, mask).map(|v| (*val_out, *isnull_out) = v),
            err,
        )
    }
}
pub unsafe fn sift_rs_group_raise_overflow(
    g: *const CSiftAggGroup,
    mask: u32,
    acc: *const CAggAcc,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let spec = &*(*g).spec;
        for j in 0..spec.naggs as usize {
            let a = spec.agg.add(j);
            if group_call_may_overflow(a.cast()) {
                crate::try_status!(crate::common::status(
                    agg_datum(g, a, acc.add(j), mask).map(|_| ()),
                    err
                ));
            }
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_group_ht_any(
    g: *const CSiftAggGroup,
    mask: u32,
    ht: *const CSiftSaltedHT,
    fn_cb: *mut c_void,
    found_out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(native_group_ht_any(g, mask, ht, fn_cb, found_out), err) }
}
pub(crate) unsafe fn native_group_ht_any(
    g: *const CSiftAggGroup,
    mask: u32,
    ht: *const CSiftSaltedHT,
    fn_cb: *mut c_void,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = &*ht;
        for i in 0..h.capacity as usize {
            if (*h.ctrl.add(i) & 0x80) == 0 {
                continue;
            }
            let acc = sift_ht_ext_ptr(ht, h.slots.add(i));
            let mut hit = false;
            crate::leaf::native_call_group_acc_fn(fn_cb, g.cast(), acc.cast(), mask, &mut hit)?;
            if hit {
                *found_out = true;
                return Ok(());
            }
        }
        *found_out = false;
        Ok(())
    }
}
