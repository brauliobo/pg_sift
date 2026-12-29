use crate::abi::agg::CAggAcc;
use crate::abi::misc::sift_agg_exact_float;
use crate::abi::pg_leaves::c_try;
use crate::abi::spec::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::common::{acc_count, agg_class_of_oid, agg_is_ext, agg_is_gen, set_err};
use crate::consts::{
    AGG_KEYS_ALL, FLOAT4OID, FLOAT8OID, INT8OID, SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG,
    SAGG_AVG_DISTINCT, SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING,
    SAGG_MAX, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::sift_rs_group_table_only;
use crate::group::dist_tiered::sift_ht_ext_ptr;
use crate::group::ext::sift_rs_group_ext_final;
use crate::group::out::{
    CGroupKeyCol, group_call_may_overflow, int_datum_fast, sift_rs_group_decode_keys_direct,
    sift_rs_grouping_value,
};
use crate::group::rec::{
    CSiftAggAccIn, CSiftAggStrIn, group_bulk_free, group_rec_state, sift_rs_group_acc_of_in,
    sift_rs_group_bulk_alloc_slot, sift_rs_group_bulk_needs_flush, sift_rs_group_bulk_pop,
    sift_rs_group_bulk_view,
};
use crate::group::summary::sift_rs_group_tlht_next_slot;
use crate::host::sift_rs_group_merge_acc;
use crate::shared::externs::sift_cpg_mcxt_switch as sift_r3_mcxt_switch;
use crate::spill::group_ops::sift_rs_group_spill_if_over;
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{
    FSUM_BITS, FSUM_COUNT_MASK, FSUM_FLAG_SHIFT, FSUM_HI_SHIFT, FSUM_NAN, FSUM_NINF, FSUM_PINF,
    FSUM_POS_ZERO,
};
pub unsafe fn group_key_datums_rs(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    _ht: *const CSiftSaltedHT,
    s: &CSiftAggSlot64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut pg_cols = [core::mem::MaybeUninit::<CGroupKeyCol>::uninit(); SIFT_AGG_MAX_KEYS];
        let npg = sift_rs_group_decode_keys_direct(
            g.cast(),
            set.cast(),
            s,
            want,
            values,
            isnull,
            pg_cols.as_mut_ptr(),
        );
        if npg > 0 {
            c_try(|| {
                for slot in &pg_cols[..npg] {
                    let col = slot.assume_init_ref();
                    let k = col.kidx as usize;
                    *values.add(k) = if col.is_text {
                        crate::abi::pg_sys::cstring_to_text_with_len(
                            col.sptr.cast_mut().cast(),
                            col.slen as i32,
                        )
                        .addr() as u64
                    } else {
                        crate::abi::pg_sys::int64_to_numeric(col.ival).addr() as u64
                    };
                }
            })?;
        }
        if !(*g).gkeys.is_null() {
            crate::leaf::resolve_genkeys_if_any((*g).gkeys, values, isnull, want)?;
        }
        Ok(())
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
const SIFT_AGG_FSUM_MAX_ROWS: i64 = 137_438_953_472;

#[inline(always)]
fn try_fsum_finite(acc: &CAggAcc) -> Option<f64> {
    let u = acc.n as u64;
    let flags = (u >> FSUM_FLAG_SHIFT) as u32;
    if (flags & (FSUM_NAN | FSUM_PINF | FSUM_NINF)) != 0 {
        return None;
    }
    let top = (((u >> FSUM_HI_SHIFT) & 0xff) as i32) - 1;
    if top < 0 {
        return Some(if (flags & FSUM_POS_ZERO) != 0 {
            0.0
        } else {
            -0.0
        });
    }
    let exp = FSUM_BITS * (top - 2) - 1074;
    if !(-1022..=1023).contains(&exp) {
        return None;
    }
    let t = (i128::from(acc.v0 as i64) << (2 * FSUM_BITS))
        + (i128::from(acc.v1) << FSUM_BITS)
        + i128::from(acc.aux);
    let val = (t as f64) * f64::from_bits(((exp + 1023) as u64) << 52);
    val.is_finite().then_some(val)
}

#[inline(always)]
fn f4_narrow_bits(d: f64) -> u32 {
    if !d.is_nan() {
        return (d as f32).to_bits();
    }
    let w = d.to_bits();
    let mut b = (((w >> 63) as u32) << 31) | 0x7f80_0000 | (((w >> 29) as u32) & 0x007f_ffff);
    if (b & 0x007f_ffff) == 0 {
        b |= 0x0040_0000;
    }
    b
}

enum ScalarAggFast {
    Datum(u64, bool),
    Int64Numeric(i64),
    Fallback,
}

fn try_scalar_agg_datum(a: &CSiftAggCall, acc: &CAggAcc) -> ScalarAggFast {
    let kind = a.kind;
    if agg_is_gen(kind) {
        return ScalarAggFast::Fallback;
    }
    match kind {
        SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT => {
            if agg_class_of_oid(a.arg.typid) == SAGG_C_F64 {
                let exact_float = sift_agg_exact_float.load(Ordering::Relaxed);
                let n = if exact_float {
                    acc.n
                } else {
                    ((acc.n as u64) & FSUM_COUNT_MASK) as i64
                };
                if n == 0 {
                    return ScalarAggFast::Datum(0, true);
                }
                let sum = if exact_float {
                    f64::from_bits(acc.v0)
                } else {
                    #[cfg(feature = "testing")]
                    let fm = crate::common::host_limit(c"float_sum_rows", SIFT_AGG_FSUM_MAX_ROWS);
                    #[cfg(not(feature = "testing"))]
                    let fm = SIFT_AGG_FSUM_MAX_ROWS;
                    if (n as u64) >= (fm as u64) {
                        return ScalarAggFast::Fallback;
                    }
                    let Some(s) = try_fsum_finite(acc) else {
                        return ScalarAggFast::Fallback;
                    };
                    s
                };
                let is_sum = kind == SAGG_SUM || kind == SAGG_SUM_DISTINCT;
                if is_sum && a.arg.typid == FLOAT4OID {
                    return ScalarAggFast::Fallback;
                }
                let val = if is_sum {
                    sum
                } else {
                    (sum + 0.0) / (n as f64)
                };
                return ScalarAggFast::Datum(val.to_bits(), false);
            }
            if (kind == SAGG_SUM || kind == SAGG_AVG)
                && a.arg.derive > 0
                && a.arg.typid == NUMERICOID
            {
                return ScalarAggFast::Fallback;
            }
            if acc.aux != 0 {
                return ScalarAggFast::Fallback;
            }
            if acc.n == 0 {
                return ScalarAggFast::Datum(0, true);
            }
            if kind == SAGG_AVG || kind == SAGG_AVG_DISTINCT {
                return ScalarAggFast::Fallback;
            }
            let lo = acc.v0;
            let hi = acc.v1;
            let fits_i64 = (hi == 0 && (lo as i64) >= 0) || (hi == -1 && (lo as i64) < 0);
            if fits_i64 {
                if a.restype == INT8OID {
                    return ScalarAggFast::Datum(lo, false);
                }
                if a.restype == NUMERICOID && a.arg.scale == 0 {
                    return ScalarAggFast::Int64Numeric(lo as i64);
                }
            }
            ScalarAggFast::Fallback
        }
        SAGG_MIN | SAGG_MAX => {
            if acc.aux != 0 && (kind != SAGG_MIN || acc.n == 0) {
                return ScalarAggFast::Fallback;
            }
            if acc.n == 0 {
                return ScalarAggFast::Datum(0, true);
            }
            match a.arg.typid {
                FLOAT8OID => ScalarAggFast::Datum(acc.v0, false),
                FLOAT4OID => {
                    ScalarAggFast::Datum(u64::from(f4_narrow_bits(f64::from_bits(acc.v0))), false)
                }
                NUMERICOID => {
                    if a.arg.scale == 0 {
                        ScalarAggFast::Int64Numeric(acc.v0 as i64)
                    } else {
                        ScalarAggFast::Fallback
                    }
                }
                typid => ScalarAggFast::Datum(int_datum_fast(typid, acc.v0 as i64), false),
            }
        }
        _ => ScalarAggFast::Fallback,
    }
}

unsafe fn finish_scalar_agg_datum(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
) -> Result<(u64, bool), SiftError> {
    unsafe {
        match try_scalar_agg_datum(&*a, &*acc) {
            ScalarAggFast::Datum(v, isnull) => Ok((v, isnull)),
            ScalarAggFast::Int64Numeric(x) => {
                c_try(|| (crate::abi::pg_sys::int64_to_numeric(x).addr() as u64, false))
            }
            ScalarAggFast::Fallback => {
                let (mut val, mut null_flag) = (0u64, 0u64);
                crate::guard::call_host(|eb| {
                    super::leaves::sift_pg_group_datum(
                        g.cast_mut().cast(),
                        a.cast_mut().cast(),
                        acc.cast_mut().cast(),
                        &mut val,
                        &mut null_flag,
                        eb,
                    )
                })?;
                Ok((val, null_flag != 0))
            }
        }
    }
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
            SAGG_COUNT_STAR | SAGG_COUNT | SAGG_COUNT_DISTINCT => acc_count(&*a, &*acc) as u64,
            SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT => {
                return finish_scalar_agg_datum(g, a, acc);
            }
            SAGG_GROUPING => {
                sift_rs_grouping_value((*g).spec.cast(), (*a).arg.attno, mask) as u32 as u64
            }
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
            _ => return finish_scalar_agg_datum(g, a, acc),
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut bht, mut s) = (ptr::null(), ptr::null());
        if !sift_rs_group_tlht_next_slot(set.cast(), &mut bht, &mut s) {
            *acc_out = ptr::null();
            return Ok(());
        }
        (sift_rs_group_key_datums(g, set, bht, &*s, values, isnull, AGG_KEYS_ALL))?;
        *acc_out = sift_ht_ext_ptr(bht, s).cast();
        Ok(())
    }
}
unsafe fn rec_state_rs(
    g: *mut CSiftAggGroup,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    key_nulls: u64,
    out: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if (*(*g).set).nk > 0 {
            (sift_rs_group_table_only(g, (*g).set))?;
        }
        group_rec_state(g, key, str_in, key_nulls).map(|state| *out = state)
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
            let st = crate::common::status(
                rec_state_rs(
                    g,
                    keys.add(r * spec.nkeys as usize),
                    ptr::null(),
                    *nulls.add(r),
                    &mut state,
                ),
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
            let st = crate::common::status(sift_rs_group_spill_if_over(g.cast()), err);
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
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = &*(*g).spec;
        let set = &*(*g).set;
        let (mut key, mut acc, mut nulls) = (ptr::null(), ptr::null(), 0u64);
        if !sift_rs_group_bulk_pop(g.cast(), &mut key, &mut nulls, &mut acc) {
            *got_out = false;
            return Ok(());
        }
        for i in 0..set.nk as usize {
            let k = set.kidx[i] as usize;
            let nul = ((nulls >> i) & 1) != 0;
            *isnull.add(k) = nul;
            if nul {
                *values.add(k) = 0;
            } else {
                (int_datum((*spec.key.add(k)).typid, *key.add(k)).map(|v| *values.add(k) = v))?;
            }
        }
        for j in 0..spec.naggs as usize {
            let dst = spec.nkeys as usize + j;
            (sift_rs_group_agg_datum(
                g,
                spec.agg.add(j),
                acc.add(j),
                set.mask,
                values.add(dst),
                isnull.add(dst),
            ))?;
        }
        *got_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_group_bulk_any(
    g: *const CSiftAggGroup,
    fn_cb: *mut c_void,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut accs = ptr::null();
        let n = sift_rs_group_bulk_view(g.cast(), ptr::null_mut(), ptr::null_mut(), &mut accs);
        let naggs = (*(*g).spec).naggs as usize;
        let mask = (*(*g).set).mask;
        for r in 0..n as usize {
            let mut hit = false;
            (crate::leaf::call_group_acc_fn(
                fn_cb,
                g.cast(),
                accs.add(r * naggs).cast(),
                mask,
                &mut hit,
            ))?;
            if hit {
                *found_out = true;
                return Ok(());
            }
        }
        *found_out = false;
        Ok(())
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
        let st = crate::common::status(rec_state_rs(g, key, str_in, key_nulls, &mut state), err);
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
                let st = super::leaves::sift_pg_dist_callback(
                    (&raw mut (*g).tx).cast(),
                    dst.cast(),
                    ai.str_ptr.cast_mut().cast(),
                    u64::from((*a).kind == SAGG_MIN),
                    u64::from(ai.len),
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
        let st = crate::common::status(sift_rs_group_spill_if_over(g.cast()), err);
        sift_r3_mcxt_switch(old);
        st
    }
}
pub unsafe fn sift_rs_group_key_datums(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    ht: *const CSiftSaltedHT,
    s: &CSiftAggSlot64,
    values: *mut u64,
    isnull: *mut bool,
    want: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { group_key_datums_rs(g, set, ht, s, values, isnull, want) }
}
pub unsafe fn sift_rs_group_agg_datum(
    g: *const CSiftAggGroup,
    a: *const CSiftAggCall,
    acc: *const CAggAcc,
    mask: u32,
    val_out: *mut u64,
    isnull_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { agg_datum(g, a, acc, mask).map(|v| (*val_out, *isnull_out) = v) }
}
pub unsafe fn sift_rs_group_raise_overflow(
    g: *const CSiftAggGroup,
    mask: u32,
    acc: *const CAggAcc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let spec = &*(*g).spec;
        for j in 0..spec.naggs as usize {
            let a = spec.agg.add(j);
            if group_call_may_overflow(a.cast()) {
                agg_datum(g, a, acc.add(j), mask)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_group_ht_any(
    g: *const CSiftAggGroup,
    mask: u32,
    ht: *const CSiftSaltedHT,
    fn_cb: *mut c_void,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_ht_any(g, mask, ht, fn_cb, found_out) }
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
