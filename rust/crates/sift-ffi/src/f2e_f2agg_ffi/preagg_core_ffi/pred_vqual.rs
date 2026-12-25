//! OR-of-ANDs vqual compilation, implication proof, and zone/month verdicts (`preagg_pred.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::col::{SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLT_TEXT};
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};
use sift_abi::pg::{DATEOID, TIMESTAMPOID, TIMESTAMPTZOID};
use sift_f2_agg::map_preagg::contract_emit::{SAGG_C_TEXT, agg_class_for_oid};
use sift_f2_agg::preagg_pred::{
    SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_PREAGG_VQUAL_MAX_SPANS, VqSpan, Z_ALL,
    Z_MAYBE, Z_NONE, vq_eval_zone, vq_intersect_spans, vq_interval_verdict, vq_merge_spans,
    vq_ranges_implied, vq_span_apply_op,
};

use super::host::{
    has_err, offer_leaf_of, pg_alloc_cur, pg_list_append_ptr, pg_list_len, pg_list_member_ptr,
    pg_list_nth, pg_list_nth_oid, pg_node_view, pg_rel_info, run_pg_ret, sift_pag_month_first_day,
    sift_pg_pp_expr_leaf, sift_pg_pp_rel_op,
};
use super::pred::{PQ_AND, PQ_OR, PQ_PRED, col_has_path, compile_qual_inner, in_list_qual};
use super::sift_agg_preagg_row_dim;
use crate::agg2_planner_ffi::star_abi::CSiftStarDim;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftZone, ZoneVerdict};
use crate::f2e_f2agg_ffi::host_free_ptr;
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_elem_bind_init;
use crate::f2e_f2agg_ffi::preagg_dist::{
    CSiftPreaggDictPred, CSiftPreaggElemBind, CSiftPreaggVqual, sift_agg_preagg_read_zones,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::preagg_time::CSiftPreaggQual;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

unsafe fn vq_arm_span(
    arm: *const CSiftPreaggQual,
    attno: &mut c_int,
    vartype: &mut u32,
) -> Option<VqSpan> {
    // SAFETY: `arm` is valid.
    unsafe {
        let ar = &*arm;
        let (kids, n) = if ar.kind == PQ_AND {
            (ar.kids.cast_const(), ar.nkids.max(0) as usize)
        } else {
            (arm, 1)
        };
        let mut span = VqSpan {
            lo: i64::MIN,
            hi: i64::MAX,
        };
        for i in 0..n {
            let p = &*kids.add(i);
            if p.kind != PQ_PRED || p.attno <= 0 {
                return None;
            }
            if !matches!(p.r#type, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID) {
                return None;
            }
            if *attno == 0 {
                *attno = p.attno;
                *vartype = p.r#type;
            } else if *attno != p.attno || *vartype != p.r#type {
                return None;
            }
            if p.pred.nvals != 1 || p.pred.vals.is_null() {
                return None;
            }
            let v0 = &*p.pred.vals;
            if v0.isnull || v0.overflow {
                return None;
            }
            let k = v0.v.i;
            if p.r#type == DATEOID {
                if !(SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&k) {
                    return None;
                }
            } else if k == i64::MIN || k == i64::MAX {
                return None;
            }
            if !vq_span_apply_op(&mut span, p.pred.op, k) {
                return None;
            }
        }
        Some(span)
    }
}

unsafe fn vq_find_leaf(
    o: *const CSiftF2GranOffer,
    attno: c_int,
    col_out: Option<&mut c_int>,
) -> c_int {
    if let Some(co) = col_out.as_deref() {
        let _ = co;
    }
    // SAFETY: `o` is valid.
    unsafe {
        let or = &*o;
        let mut idx_att = attno;
        let ri = pg_rel_info(or.rel, false, ptr::null_mut());
        if ri.is_index {
            let found = sift_pg_pp_rel_op(
                7,
                0,
                or.rel,
                attno,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
            ) as isize as c_int;
            if found < 0 {
                return -1;
            }
            idx_att = found;
        }
        let ncols = (*or.schema).ncols.max(0) as usize;
        let cols = (*or.schema).cols.cast::<SiftColDef>();
        for c in 0..ncols {
            let d = &*cols.add(c);
            if c_int::from(d.attno) == idx_att
                && d.parent < 0
                && d.lane == 0
                && d.kind == SIFT_COLK_SCALAR
                && !col_has_path(d)
                && sift_agg_preagg_row_dim(d)
            {
                if let Some(co) = col_out {
                    *co = c as c_int;
                }
                return offer_leaf_of(or, c as c_int);
            }
        }
        -1
    }
}

unsafe fn vq_compile_span_clause(
    clause: *const c_void,
    vq: &mut CSiftPreaggVqual,
    span_clauses: &mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `vq` is writable; `clause` is valid.
    unsafe {
        let mut pq: CSiftPreaggQual = core::mem::zeroed();
        let mut nleaves = 0;
        if !compile_qual_inner(clause, &mut pq, &mut nleaves, err) || has_err(err) {
            return false;
        }
        let (arms, narms) = if pq.kind == PQ_OR {
            (pq.kids.cast_const(), pq.nkids.max(0) as usize)
        } else {
            (ptr::from_ref(&pq), 1)
        };
        if narms > SIFT_PREAGG_VQUAL_MAX_SPANS {
            return false;
        }
        let mut sp = [VqSpan { lo: 0, hi: 0 }; SIFT_PREAGG_VQUAL_MAX_SPANS];
        let mut nsp = 0usize;
        for i in 0..narms {
            let Some(s) = vq_arm_span(arms.add(i), &mut vq.attno, &mut vq.vartype) else {
                return false;
            };
            if s.lo <= s.hi && nsp < SIFT_PREAGG_VQUAL_MAX_SPANS {
                sp[nsp] = s;
                nsp += 1;
            }
        }
        let nsp = vq_merge_spans(&mut sp[..nsp]);
        let prev = *span_clauses;
        *span_clauses += 1;
        if prev == 0 {
            vq.nspans = nsp as c_int;
            for i in 0..nsp {
                vq.lo[i] = sp[i].lo;
                vq.hi[i] = sp[i].hi;
            }
            return true;
        }
        let mut out_lo = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
        let mut out_hi = [0i64; SIFT_PREAGG_VQUAL_MAX_SPANS];
        let Some(ni) = vq_intersect_spans(
            &vq.lo[..(vq.nspans.max(0) as usize)],
            &vq.hi[..(vq.nspans.max(0) as usize)],
            &sp[..nsp],
            &mut out_lo,
            &mut out_hi,
        ) else {
            return false;
        };
        vq.nspans = ni as c_int;
        for i in 0..ni {
            vq.lo[i] = out_lo[i];
            vq.hi[i] = out_hi[i];
        }
        true
    }
}

pub(crate) unsafe fn vqual_compile_inner(
    spec: *const CSiftAggSpec,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *mut CSiftPreaggVqual {
    // SAFETY: `spec` and `o` are valid.
    unsafe {
        let sr = &*spec;
        let vq_len = pg_list_len(sr.vqual);
        if sr.vqual_prune_n != vq_len {
            return ptr::null_mut();
        }
        let vq = pg_alloc_cur(size_of::<CSiftPreaggVqual>(), true).cast::<CSiftPreaggVqual>();
        if vq.is_null() {
            return ptr::null_mut();
        }
        if sr.vqual.is_null() {
            (*vq).always_true = true;
            return vq;
        }
        let mut absent = -1;
        if sr.naggs == 0 && vq_len == 1 {
            sift_pg_pp_expr_leaf(7, 0, 0, 0, 0, pg_list_nth(sr.vqual, 0), &mut absent, err);
            if has_err(err) {
                return ptr::null_mut();
            }
        }
        if absent >= 0 {
            let lf = offer_leaf_of(&*o, absent);
            (*vq).leaf = lf;
            (*vq).key_absent = true;
            return if lf >= 0 { vq } else { ptr::null_mut() };
        }
        let mut span_clauses = 0;
        for i in 0..vq_len {
            let clause = pg_list_nth(sr.vqual, i);
            let nv = pg_node_view(clause, false);
            if nv.kind == 2 && !nv.flag {
                let mut pq: CSiftPreaggQual = core::mem::zeroed();
                let mut col = -1;
                if (*vq).nexcl as usize >= SIFT_PREAGG_VQUAL_MAX_SPANS
                    || !in_list_qual(&nv, &mut pq, err)
                    || has_err(err)
                    || pq.attno <= 0
                    || vq_find_leaf(o, pq.attno, Some(&mut col)) < 0
                    || col < 0
                {
                    return ptr::null_mut();
                }
                let d = &*(*(*o).schema).cols.cast::<SiftColDef>().add(col as usize);
                if if agg_class_for_oid(pq.r#type) == SAGG_C_TEXT {
                    d.col_type != SIFT_COLT_TEXT
                } else {
                    d.store != SIFT_COLS_INT
                } {
                    return ptr::null_mut();
                }
                pq.pred.col = col;
                let idx = (*vq).nexcl as usize;
                (*vq).excl[idx] = pq.pred;
                (*vq).nexcl += 1;
                continue;
            }
            let mut dp = CSiftPreaggDictPred {
                expr: ptr::null_mut(),
                attno: 0,
                vartype: 0,
                typmod: 0,
                collid: 0,
                col: -1,
            };
            if sift_pg_pp_expr_leaf(6, 0, 0, 0, 0, clause, ptr::addr_of_mut!(dp).cast(), err) {
                if has_err(err) {
                    return ptr::null_mut();
                }
                dp.expr = clause;
                let mut col = -1;
                if (*vq).ndpred as usize >= SIFT_PREAGG_VQUAL_MAX_SPANS
                    || vq_find_leaf(o, c_int::from(dp.attno), Some(&mut col)) < 0
                    || col < 0
                {
                    return ptr::null_mut();
                }
                let d = &*(*(*o).schema).cols.cast::<SiftColDef>().add(col as usize);
                if d.col_type != SIFT_COLT_TEXT {
                    return ptr::null_mut();
                }
                dp.col = col;
                let idx = (*vq).ndpred as usize;
                (*vq).dpred[idx] = dp;
                (*vq).ndpred += 1;
                continue;
            }
            if has_err(err) || !vq_compile_span_clause(clause, &mut *vq, &mut span_clauses, err) {
                return ptr::null_mut();
            }
        }
        if span_clauses == 0 {
            (*vq).always_true = true;
            return vq;
        }
        if (*vq).attno <= 0 {
            return ptr::null_mut();
        }
        let lf = vq_find_leaf(o, (*vq).attno, None);
        (*vq).leaf = lf;
        if lf < 0 { ptr::null_mut() } else { vq }
    }
}

/// Direct C-ABI export of `sift_agg_preagg_vqual_compile` (`src/col/f2/agg/preagg_pred.c`).
///
/// # Safety
/// Pointers match `sift_agg_preagg_vqual_compile`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_vqual_compile(
    spec: *const CSiftAggSpec,
    o: *const CSiftF2GranOffer,
) -> *mut CSiftPreaggVqual {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |eb| {
            vqual_compile_inner(spec, o, eb)
        })
    }
}

pub(crate) unsafe fn sift_agg_preagg_vqual_implied(
    vq: *const CSiftPreaggVqual,
    dim: *const c_void,
    range_leaf: c_int,
) -> bool {
    if vq.is_null() {
        return false;
    }
    // SAFETY: `vq` and `dim` are valid.
    unsafe {
        let vqr = &*vq;
        if vqr.always_true {
            return true;
        }
        if vqr.key_absent || vqr.leaf != range_leaf || dim.is_null() {
            return false;
        }
        let d = &*dim.cast::<CSiftStarDim>();
        let nr = d.nrng as usize;
        let nsp = vqr.nspans.max(0) as usize;
        let rng_lo = crate::guard::opt_slice(d.rng_lo, nr);
        let rng_hi = crate::guard::opt_slice(d.rng_hi, nr);
        vq_ranges_implied(
            &vqr.lo[..nsp],
            &vqr.hi[..nsp],
            rng_lo,
            rng_hi,
            d.shape.lo_inc,
            d.shape.hi_inc,
        )
    }
}

/// Direct C-ABI export of `sift_agg_preagg_map_vqual_bind` (`src/col/f2/agg/preagg_pred.c`).
///
/// # Safety
/// Pointers match `sift_agg_preagg_map_vqual_bind`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_map_vqual_bind(
    eb: *mut CSiftPreaggElemBind,
    spec: *const CSiftAggSpec,
    o: *const CSiftF2GranOffer,
    rdim: *const c_void,
    range_leaf: c_int,
    npred: c_int,
    vqual_exact: *const c_void,
    pcx: *mut c_void,
) -> bool {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |err| {
            let sr = &*spec;
            if sr.vqual.is_null() {
                return sift_agg_preagg_elem_bind_init(eb, spec.cast(), o, rdim, range_leaf, npred);
            }
            let len = pg_list_len(sr.vqual);
            if sr.vqual_prune_n != len {
                return false;
            }
            let mut absent: *mut c_void = ptr::null_mut();
            let mut ranges: *mut c_void = ptr::null_mut();
            let mut skipped = false;
            for i in 0..len {
                let clause = pg_list_nth(sr.vqual, i);
                let mut logical = -1;
                if sr.naggs == 0 {
                    sift_pg_pp_expr_leaf(7, 0, 0, 0, 0, clause, &mut logical, err);
                    if has_err(err) {
                        return false;
                    }
                }
                if pg_list_member_ptr(vqual_exact, clause) {
                    skipped = true;
                } else if logical < 0 {
                    ranges = pg_list_append_ptr(ranges, clause, err);
                    if has_err(err) {
                        return false;
                    }
                } else {
                    let leaf = offer_leaf_of(&*o, logical);
                    if leaf < 0 {
                        return false;
                    }
                    let zones = sift_agg_preagg_read_zones(o, pcx.cast(), leaf);
                    absent = pg_list_append_ptr(absent, zones.cast_mut().cast(), err);
                    if has_err(err) {
                        return false;
                    }
                }
            }
            if !skipped && absent.is_null() {
                return sift_agg_preagg_elem_bind_init(eb, spec.cast(), o, rdim, range_leaf, npred);
            }
            let rspec = pg_alloc_cur(size_of::<CSiftAggSpec>(), false).cast::<CSiftAggSpec>();
            *rspec = *sr;
            (*rspec).vqual = ranges;
            (*rspec).vqual_prune_n = pg_list_len(ranges);
            let ok = sift_agg_preagg_elem_bind_init(eb, rspec.cast(), o, rdim, range_leaf, npred);
            host_free_ptr(rspec.cast());
            if ok && !absent.is_null() && !(*eb).vq.is_null() {
                (*(*eb).vq).absent_zones = absent;
            }
            ok
        })
    }
}

/// Direct C-ABI export of `sift_agg_preagg_vqual_absence` (`src/col/f2/agg/preagg_pred.c`).
///
/// # Safety
/// `vq` and `o` must be valid pointers.
#[inline]
const fn u32_to_zv(v: u32) -> ZoneVerdict {
    match v {
        Z_NONE => ZoneVerdict::ZNone,
        Z_ALL => ZoneVerdict::ZAll,
        _ => ZoneVerdict::ZMaybe,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_vqual_absence(
    vq: *const CSiftPreaggVqual,
    o: *const CSiftF2GranOffer,
) -> ZoneVerdict {
    // SAFETY: `vq` and `o` are valid.
    unsafe {
        let vqr = &*vq;
        let or = &*o;
        if or.gd.is_null() {
            return if !vqr.absent_zones.is_null() {
                ZoneVerdict::ZMaybe
            } else {
                ZoneVerdict::ZAll
            };
        }
        let mut verdict = ZoneVerdict::ZAll;
        let n = pg_list_len(vqr.absent_zones);
        for i in 0..n {
            let zones = pg_list_nth(vqr.absent_zones, i).cast::<SiftZone>();
            let (has, flags) = if !zones.is_null() {
                (true, (*zones.add(or.g as usize)).flags)
            } else {
                (false, 0)
            };
            let zv = u32_to_zv(
                if !has || (flags & sift_abi::format::SIFT_ZONE_KEY_EXACT) == 0 {
                    Z_MAYBE
                } else if (flags & sift_abi::format::SIFT_ZONE_KEY_ALL_ABSENT) != 0 {
                    Z_ALL
                } else if (flags & sift_abi::format::SIFT_ZONE_KEY_ALL_PRESENT) != 0 {
                    Z_NONE
                } else {
                    Z_MAYBE
                },
            );
            if zv == ZoneVerdict::ZNone {
                return ZoneVerdict::ZNone;
            }
            if zv == ZoneVerdict::ZMaybe {
                verdict = ZoneVerdict::ZMaybe;
            }
        }
        verdict
    }
}

pub(crate) unsafe fn sift_agg_preagg_vqual_zone(
    vq: *const CSiftPreaggVqual,
    z: *const SiftZone,
    _nrows: u16,
    exc: bool,
) -> ZoneVerdict {
    if vq.is_null() {
        return ZoneVerdict::ZMaybe;
    }
    // SAFETY: `vq` is non-null; `z` is null-checked.
    unsafe {
        let vqr = &*vq;
        let nsp = vqr.nspans.max(0) as usize;
        let (has, flags, zmin, zmax, nnull, has_int) = if !z.is_null() {
            let zr = &*z;
            (
                true,
                zr.flags,
                zr.min_bits as i64,
                zr.max_bits as i64,
                zr.nnull,
                (zr.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0,
            )
        } else {
            (false, 0, 0, 0, 0, false)
        };
        u32_to_zv(vq_eval_zone(
            vqr.always_true,
            vqr.key_absent,
            &vqr.lo[..nsp],
            &vqr.hi[..nsp],
            has,
            exc,
            flags,
            zmin,
            zmax,
            nnull,
            has_int,
        ))
    }
}

pub(crate) unsafe fn sift_agg_preagg_vqual_month(vq: *const c_void, month_id: i32) -> ZoneVerdict {
    if vq.is_null() {
        return ZoneVerdict::ZMaybe;
    }
    // SAFETY: `vq` is a valid `CSiftPreaggVqual`.
    unsafe {
        let vqr = &*vq.cast::<CSiftPreaggVqual>();
        if vqr.always_true {
            return ZoneVerdict::ZAll;
        }
        if vqr.vartype != DATEOID {
            return ZoneVerdict::ZMaybe;
        }
        let lo = i64::from(sift_pag_month_first_day(month_id));
        let hi = i64::from(sift_pag_month_first_day(month_id + 1)) - 1;
        let nsp = vqr.nspans.max(0) as usize;
        u32_to_zv(vq_interval_verdict(
            &vqr.lo[..nsp],
            &vqr.hi[..nsp],
            lo,
            hi,
            true,
        ))
    }
}

/// Silence unused import warning for `pg_list_nth_oid` if only used by sibling modules.
pub(crate) fn _use_list_oid(l: *const c_void, i: c_int) -> u32 {
    // SAFETY: forwards to `pg_list_nth_oid`.
    unsafe { pg_list_nth_oid(l, i) }
}
