use crate::abi::misc::sift_agg_exact_float;
use crate::abi::pg_leaves::c_try;
use crate::abi::spec::{CSiftAggCall, SIFT_AGG_MAX_KEYS};
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::common::{acc_count, agg_class_of_oid, agg_is_ext, agg_is_gen, set_err};
use crate::consts::{
    AGG_KEYS_ALL, FLOAT4OID, FLOAT8OID, INT8OID, SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_F64,
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::group::cells::sift_rs_group_table_only;
use crate::group::ext::sift_rs_group_ext_final;
use crate::group::out::{
    CGroupKeyCol, group_call_may_overflow, sift_rs_group_decode_keys_direct, sift_rs_grouping_value,
};
use crate::group::rec::{
    CSiftAggAccIn, CSiftAggStrIn, group_bulk_free, group_rec_state, sift_rs_group_acc_of_in,
    sift_rs_group_bulk_alloc_slot, sift_rs_group_bulk_needs_flush, sift_rs_group_bulk_pop, sift_rs_group_bulk_view,
};
use crate::group::summary::sift_rs_group_tlht_next_slot;
use crate::host::sift_rs_group_merge_acc;
use crate::spill::group_ops::sift_rs_group_spill_if_over;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::acc::Acc;
use sift_abi::pg::NUMERICOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{
    FSUM_BITS, FSUM_COUNT_MASK, FSUM_FLAG_SHIFT, FSUM_HI_SHIFT, FSUM_NAN, FSUM_NINF, FSUM_PINF, FSUM_POS_ZERO,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub fn group_key_datums_rs(
    g: &CSiftAggGroup,
    set: &CAggSet,
    s: &CSiftAggSlot64,
    values: &mut [u64],
    isnull: &mut [bool],
    want: u32,
) -> Result<(), SiftError> {
    unsafe {
        let mut pg_cols: [CGroupKeyCol; SIFT_AGG_MAX_KEYS] = sift_pg_base::zero::FromZeros::new_zeroed();
        let npg = sift_rs_group_decode_keys_direct(
            g,
            set,
            s,
            want,
            values.as_mut_ptr(),
            isnull.as_mut_ptr(),
            pg_cols.as_mut_ptr(),
        );
        if npg > 0 {
            c_try(|| {
                for col in &pg_cols[..npg] {
                    let k = col.kidx as usize;
                    values[k] = if col.is_text {
                        sift_pg_base::pg::server::cstring_to_text_with_len(col.sptr.cast(), col.slen as i32).addr()
                            as u64
                    } else {
                        crate::abi::pg_sys::int64_to_numeric(col.ival).addr() as u64
                    };
                }
            })?;
        }
        super::resolve_genkeys_if_any(g, values, isnull, want)
    }
}
pub(super) fn text_datum(bytes: &[u8]) -> Result<u64, SiftError> {
    unsafe {
        c_try(|| {
            sift_pg_base::pg::server::cstring_to_text_with_len(bytes.as_ptr().cast(), bytes.len() as i32).addr() as u64
        })
    }
}
pub(super) fn int_datum(typid: u32, x: i64) -> Result<u64, SiftError> {
    if typid == NUMERICOID {
        return unsafe { c_try(|| crate::abi::pg_sys::int64_to_numeric(x) as usize as u64) };
    }
    Ok(sift_abi::datum::from_int(typid, x) as u64)
}
const SIFT_AGG_FSUM_MAX_ROWS: i64 = 137_438_953_472;

#[inline(always)]
fn try_fsum_finite(acc: &Acc) -> Option<f64> {
    let u = acc.n as u64;
    let flags = (u >> FSUM_FLAG_SHIFT) as u32;
    if (flags & (FSUM_NAN | FSUM_PINF | FSUM_NINF)) != 0 {
        return None;
    }
    let top = (((u >> FSUM_HI_SHIFT) & 0xff) as i32) - 1;
    if top < 0 {
        return Some(if (flags & FSUM_POS_ZERO) != 0 { 0.0 } else { -0.0 });
    }
    let exp = FSUM_BITS * (top - 2) - 1074;
    if !(-1022..=1023).contains(&exp) {
        return None;
    }
    let t = (i128::from(acc.v0 as i64) << (2 * FSUM_BITS)) + (i128::from(acc.v1) << FSUM_BITS) + i128::from(acc.aux);
    let val = (t as f64) * f64::from_bits(((exp + 1023) as u64) << 52);
    val.is_finite().then_some(val)
}

enum ScalarAggFast {
    Datum(u64, bool),
    Int64Numeric(i64),
    Fallback,
}

fn try_scalar_agg_datum(a: &CSiftAggCall, acc: &Acc) -> ScalarAggFast {
    let kind = a.kind;
    if agg_is_gen(kind) {
        return ScalarAggFast::Fallback;
    }
    match kind {
        SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT => {
            if agg_class_of_oid(a.arg.typid) == SAGG_C_F64 {
                let exact_float = sift_agg_exact_float.load(Ordering::Relaxed);
                let n = if exact_float { acc.n } else { ((acc.n as u64) & FSUM_COUNT_MASK) as i64 };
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
                let val = if is_sum { sum } else { (sum + 0.0) / (n as f64) };
                return ScalarAggFast::Datum(val.to_bits(), false);
            }
            if (kind == SAGG_SUM || kind == SAGG_AVG) && a.arg.derive > 0 && a.arg.typid == NUMERICOID {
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
                    ScalarAggFast::Datum(sift_pg_base::pg::float4::datum(f64::from_bits(acc.v0)) as u64, false)
                }
                NUMERICOID => {
                    if a.arg.scale == 0 {
                        ScalarAggFast::Int64Numeric(acc.v0 as i64)
                    } else {
                        ScalarAggFast::Fallback
                    }
                }
                typid => ScalarAggFast::Datum(sift_abi::datum::from_int(typid, acc.v0 as i64) as u64, false),
            }
        }
        _ => ScalarAggFast::Fallback,
    }
}

fn finish_scalar_agg_datum(g: &CSiftAggGroup, a: &CSiftAggCall, acc: &Acc) -> Result<(u64, bool), SiftError> {
    unsafe {
        match try_scalar_agg_datum(a, acc) {
            ScalarAggFast::Datum(v, isnull) => Ok((v, isnull)),
            ScalarAggFast::Int64Numeric(x) => c_try(|| (crate::abi::pg_sys::int64_to_numeric(x).addr() as u64, false)),
            ScalarAggFast::Fallback => {
                let (mut val, mut null_flag) = (0u64, 0u64);
                crate::guard::call_host(|eb| {
                    super::leaves::sift_pg_group_datum(
                        core::ptr::from_ref(g).cast(),
                        core::ptr::from_ref(a).cast(),
                        core::ptr::from_ref(acc).cast(),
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

pub fn agg_datum(g: &CSiftAggGroup, a: &CSiftAggCall, acc: &Acc, mask: u32) -> Result<(u64, bool), SiftError> {
    unsafe {
        let kind = a.kind;
        let datum = match kind {
            SAGG_COUNT_STAR | SAGG_COUNT | SAGG_COUNT_DISTINCT => acc_count(a, acc) as u64,
            SAGG_SUM | SAGG_AVG | SAGG_SUM_DISTINCT | SAGG_AVG_DISTINCT => {
                return finish_scalar_agg_datum(g, a, acc);
            }
            SAGG_GROUPING => sift_rs_grouping_value(&*g.spec, a.arg.attno, mask) as u32 as u64,
            SAGG_ARG_MAX | SAGG_ARG_MIN => {
                if acc.n == 0 || acc.aux != 0 {
                    return Ok((0, true));
                }
                int_datum(a.arg.typid, acc.v1)?
            }
            _ if agg_is_ext(kind, a.arg.typid) => {
                let (mut iv, mut fv, mut p, mut len) = (0i64, 0.0f64, ptr::null(), 0u32);
                match sift_rs_group_ext_final(a, acc, &mut iv, &mut fv, &mut p, &mut len) {
                    tag if tag < 0 => return Err(SiftError::range("value out of range: overflow")),
                    0 => return Ok((0, true)),
                    1 => iv as u64,
                    2 => fv.to_bits(),
                    3 => u64::from(iv != 0),
                    _ => text_datum(opt_slice(p.cast(), len as usize))?,
                }
            }
            _ => return finish_scalar_agg_datum(g, a, acc),
        };
        Ok((datum, false))
    }
}
pub fn sift_rs_group_tlht_next<'a>(
    g: &CSiftAggGroup,
    set: &'a mut CAggSet,
    values: &mut [u64],
    isnull: &mut [bool],
) -> Result<Option<&'a [Acc]>, SiftError> {
    unsafe {
        let (mut bht, mut slot) = (ptr::null(), ptr::null());
        if !sift_rs_group_tlht_next_slot(set, &mut bht, &mut slot) {
            return Ok(None);
        }
        group_key_datums_rs(g, set, &*slot, values, isnull, AGG_KEYS_ALL)?;
        let states: *const Acc = (*bht).state_ptr(slot).cast();
        Ok(Some(opt_slice(states, (&*g.spec).calls.len())))
    }
}
pub fn sift_rs_group_bulk_settle(g: &mut CSiftAggGroup, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        if !sift_rs_group_bulk_needs_flush(g) {
            return SiftStatus::Ok;
        }
        let spec = &*g.spec;
        let (mut keys, mut nulls, mut accs) = (ptr::null(), ptr::null(), ptr::null());
        let n = sift_rs_group_bulk_view(g, &mut keys, &mut nulls, &mut accs);
        let result = (|| {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.cx);
            let (naggs, nkeys, nu) = (spec.calls.len(), spec.keys.len(), n as usize);
            let (nulls_s, keys_s, accs_s, offs) = (
                opt_slice(nulls, nu),
                opt_slice(keys, nu * nkeys),
                opt_slice(accs, nu * naggs),
                opt_slice(g.off, naggs),
            );
            for r in 0..nu {
                if (*g.set_ptr(0)).nk > 0 {
                    sift_rs_group_table_only(g, crate::spill::group::SetIndex::at(0))?;
                }
                let state = group_rec_state(g, keys_s[r * nkeys..].as_ptr(), ptr::null(), nulls_s[r])?;
                let st_s = opt_slice_mut(state, g.stride as usize);
                for (j, call) in spec.calls.iter().enumerate() {
                    super::sift_r3_cells_merge_acc(
                        g,
                        call,
                        &mut *st_s[offs[j] as usize..].as_mut_ptr().cast(),
                        &accs_s[r * naggs + j],
                    )?;
                }
                sift_rs_group_spill_if_over(g)?;
            }
            Ok(())
        })();
        group_bulk_free(g);
        crate::common::status(result, err)
    }
}
pub fn sift_rs_group_bulk_next(
    g: &mut CSiftAggGroup,
    values: &mut [usize],
    isnull: &mut [bool],
) -> Result<bool, SiftError> {
    unsafe {
        let spec = &*g.spec;
        let set = &*g.set_ptr(0);
        let (mut key, mut acc, mut nulls) = (ptr::null(), ptr::null(), 0u64);
        if !sift_rs_group_bulk_pop(g, &mut key, &mut nulls, &mut acc) {
            return Ok(false);
        }
        let (key_s, acc_s) = (opt_slice(key, spec.keys.len()), opt_slice(acc, spec.calls.len()));
        for i in 0..set.nk as usize {
            let k = set.kidx[i] as usize;
            let nul = ((nulls >> i) & 1) != 0;
            isnull[k] = nul;
            values[k] = if nul { 0 } else { int_datum(spec.keys[k].typid, key_s[k])? as usize };
        }
        for (j, call) in spec.calls.iter().enumerate() {
            let dst = spec.keys.len() + j;
            let (v, null) = agg_datum(g, call, &acc_s[j], set.mask)?;
            (values[dst], isnull[dst]) = (v as usize, null);
        }
        Ok(true)
    }
}
pub fn sift_rs_group_bulk_any(g: &CSiftAggGroup, callback: super::GroupAccFn) -> Result<bool, SiftError> {
    unsafe {
        let mut accs = ptr::null();
        let n = sift_rs_group_bulk_view(g, ptr::null_mut(), ptr::null_mut(), &mut accs);
        let naggs = (&*g.spec).calls.len();
        let mask = (*g.set_ptr(0)).mask;
        let accs_s = opt_slice(accs, (n as usize) * naggs);
        for chunk in accs_s.chunks_exact(naggs) {
            if super::direct::try_pg(|| callback(core::ptr::from_ref(g).cast(), mask, chunk.as_ptr()))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
pub fn sift_rs_group_fold_rec(
    g: &mut CSiftAggGroup,
    key: &[i64],
    str_in: Option<&[CSiftAggStrIn]>,
    key_nulls: u64,
    acc: &[CSiftAggAccIn],
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if g.frozen {
            set_err(err, SiftStatus::ErrInvariant, "a record of states reached a frozen table");
            return SiftStatus::ErrInvariant;
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(g.cx);
        g.dist_done = true;
        let spec = &*g.spec;
        let bulk_slot = sift_rs_group_bulk_alloc_slot(g, key.as_ptr(), key_nulls);
        if !bulk_slot.is_null() {
            let slots = opt_slice_mut(bulk_slot, spec.calls.len());
            for (j, (call, dst)) in spec.calls.iter().zip(slots.iter_mut()).enumerate() {
                let mut inp = Acc { n: 0, v0: 0, v1: 0, aux: 0 };
                sift_rs_group_acc_of_in(call, &acc[j], &mut inp);
                let st = sift_pg_base::guard::run_ffi(err, || sift_rs_group_merge_acc(g, call, dst, &inp));
                if !st.is_ok() {
                    return st;
                }
            }
            return SiftStatus::Ok;
        }
        if (*g.set_ptr(0)).nk > 0 {
            if let Err(e) = sift_rs_group_table_only(g, crate::spill::group::SetIndex::at(0)) {
                return crate::guard::write_error(err, &e);
            }
        }
        let state = match group_rec_state(g, key.as_ptr(), str_in.map_or(ptr::null(), <[_]>::as_ptr), key_nulls) {
            Ok(state) => state,
            Err(e) => return crate::guard::write_error(err, &e),
        };
        let (st_s, offs) = (opt_slice_mut(state, g.stride as usize), opt_slice(g.off, spec.calls.len()));
        for (j, a) in spec.calls.iter().enumerate() {
            let mut inp = Acc { n: 0, v0: 0, v1: 0, aux: 0 };
            sift_rs_group_acc_of_in(a, &acc[j], &mut inp);
            let dst = st_s[offs[j] as usize..].as_mut_ptr();
            let ai = &acc[j];
            if !ai.str_ptr.is_null() {
                let st = super::leaves::sift_pg_dist_callback(
                    (&raw mut g.tx).cast(),
                    dst.cast(),
                    ai.str_ptr.cast(),
                    u64::from((*a).kind == SAGG_MIN),
                    u64::from(ai.len),
                    err,
                );
                if !st.is_ok() {
                    return st;
                }
            } else {
                let st = sift_pg_base::guard::run_ffi(err, || sift_rs_group_merge_acc(g, &*a, &mut *dst.cast(), &inp));
                if !st.is_ok() {
                    return st;
                }
            }
        }
        crate::common::status(sift_rs_group_spill_if_over(g), err)
    }
}
pub fn sift_rs_group_raise_overflow(g: &CSiftAggGroup, mask: u32, acc: &[Acc]) -> Result<(), SiftError> {
    unsafe {
        for (a, state) in (&*g.spec).calls.iter().zip(acc) {
            if group_call_may_overflow(core::ptr::from_ref(a).cast()) {
                agg_datum(g, a, state, mask)?;
            }
        }
        Ok(())
    }
}
pub(crate) fn native_group_ht_any(
    g: &CSiftAggGroup,
    mask: u32,
    ht: &CSiftSaltedHT,
    callback: super::GroupAccFn,
) -> Result<bool, SiftError> {
    unsafe {
        for slot in ht.groups() {
            let acc = ht.state_ptr(slot);
            if super::direct::try_pg(|| callback(core::ptr::from_ref(g).cast(), mask, acc.cast()))? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
