//! C-ABI FFI cutover for `src/col/f2/agg/preagg_soa.c` (`col/f2/agg/preagg_internal.h`):
//! - `sift_agg_preagg_tighten_bound`
//! - `sift_agg_preagg_apply_pred_bound`
//! - `sift_agg_preagg_build_read_spec`
//! - `sift_agg_preagg_fold_soa`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_soa_build_read_spec_masks, sift_f2e_pg_soa_finish_batch,
    sift_f2e_pg_soa_fold_prepare,
};
pub(crate) mod fold;

pub use fold::*;

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;

use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PAG_MONTH_DAY_MAX,
    SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_YEAR, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS,
    SIFT_TS_END_VALID, SIFT_TS_MIN_VALID, pag_date_month,
};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::f2e_f2agg_ffi::preagg_time::CSiftPreaggQual;
use crate::f2e_f2agg_ffi::two_preagg_star_read::{CSiftPreaggDimBound, CSiftPreaggReadSpec};
use crate::flip5_agg_exec::CSiftGranuleDict;
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE,
    SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL,
};
use sift_abi::format::{SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG};

// SiftPreaggDimKind extras

// SiftColOp

// PreaggQualKind
use crate::f2::agg::consts::PQ_AND;
use crate::f2::agg::consts::PQ_PRED;

/// C-ABI mirror of `SiftPreaggSoaGran` (`src/col/f2/preagg/v2_soa.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggSoaGran {
    pub ncells: u32,
    pub row_count: *mut u64,
    pub dim_null_mask: *mut u16,
    pub grp_flags: *mut u8,
    pub dim_mask: u16,
    pub dim_i64: [*mut i64; SIFT_PREAGG_MAX_DIMS],
    pub dim_u32: [*mut u32; SIFT_PREAGG_MAX_DIMS],
    pub meas_mask: u16,
    pub meas: [*mut c_void; SIFT_PREAGG_MAX_MEAS],
}

/// Extracted view for `sift_agg_preagg_fold_soa`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSoaFoldView {
    pub cd: *const CSiftPreaggCubeDesc,
    pub naggs: c_int,
    pub nkeys: c_int,
    pub nquals: c_int,
    pub quals: *const CSiftPreaggQual,
    pub pred_dim: *const c_int,
    pub qual_dim: *const c_int,
    pub key_dim: *const c_int,
    pub key_scale: *const c_int,
    pub key_type: *const u32,
    pub dict: *const CSiftKeyDict,
    pub fold_acc: *mut CAggAcc,
    pub kb_data: *const *mut c_void,
    pub kb_vec: *mut CSiftVec,
    pub kb_vp: *mut *mut CSiftVec,
    pub kb_valid: *mut [u64; VEC_WORDS],
    pub kb_any_null: *mut bool,
    pub has_bin_out: *const bool,
}

#[inline]
unsafe fn sift_host_check_interrupts(err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus {
    (unsafe { crate::f2::agg::preagg::core::host::sift_host_check_interrupts(err.cast()) })
        as sift_abi::SiftStatus
}

#[inline]
const fn is_dict_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32
}

#[inline]
const fn pag_dim_unsigned(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32 || kind == SIFT_PDIM_NULLFLAG
}

#[inline]
const fn trunc_is_date(kind: u8) -> bool {
    kind >= SIFT_PDIM_DATE_DAY && kind <= SIFT_PDIM_DATE_YEAR
}

#[inline]
const fn trunc_stride(kind: u8) -> i64 {
    crate::f2e_f2agg_ffi::preagg_trunc_stride(kind)
}

#[inline]
const fn ts_finite(t: i64) -> bool {
    t != i64::MIN && t != i64::MAX
}

#[inline]
const fn calendar_date_ts(day: i64) -> Option<i64> {
    if day == (i32::MIN as i64) {
        Some(i64::MIN)
    } else if day == (i32::MAX as i64) {
        Some(i64::MAX)
    } else if day < SIFT_TS_MIN_VALID / SIFT_DATEBIN_DAY
        || day >= SIFT_TS_END_VALID / SIFT_DATEBIN_DAY
    {
        None
    } else {
        Some(day * SIFT_DATEBIN_DAY)
    }
}

#[inline]
fn tighten_bound(
    b: &mut CSiftPreaggDimBound,
    uns: bool,
    set_lo: bool,
    lo: i64,
    set_hi: bool,
    hi: i64,
) {
    if set_lo
        && (!b.has_lo
            || if uns {
                (lo as u64) > (b.lo as u64)
            } else {
                lo > b.lo
            })
    {
        b.lo = lo;
        b.has_lo = true;
    }
    if set_hi
        && (!b.has_hi
            || if uns {
                (hi as u64) < (b.hi as u64)
            } else {
                hi < b.hi
            })
    {
        b.hi = hi;
        b.has_hi = true;
    }
}

/// Tightens a single dimension's SoA read-spec bound (`sift_agg_preagg_tighten_bound`).
///
/// # Safety
/// `spec` must be valid and `0 <= d < SIFT_PREAGG_MAX_DIMS`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_agg_preagg_tighten_bound(
    spec: *mut CSiftPreaggReadSpec,
    d: c_int,
    uns: bool,
    require_nonnull: bool,
    set_lo: bool,
    lo: i64,
    set_hi: bool,
    hi: i64,
) {
    if spec.is_null() || d < 0 || (d as usize) >= SIFT_PREAGG_MAX_DIMS {
        return;
    }
    // SAFETY: `spec` is non-null.
    let spr = unsafe { &mut *spec };
    let du = d as usize;
    if require_nonnull {
        spr.bound_mask |= 1u16 << du;
        spr.dim_bound[du].require_nonnull = true;
    }
    tighten_bound(&mut spr.dim_bound[du], uns, set_lo, lo, set_hi, hi);
}

unsafe fn dict_lookup_code(d: &CSiftGranuleDict, s: *const c_char, slen: u32) -> Option<u32> {
    if d.n == 0 || d.off.is_null() || d.bytes.is_null() {
        return None;
    }
    let needle = if slen == 0 {
        &[][..]
    } else {
        // SAFETY: `s` is readable for `slen` bytes.
        unsafe { slice::from_raw_parts(s.cast::<u8>(), slen as usize) }
    };
    for i in 0..d.n as usize {
        // SAFETY: `i + 1 <= d.n`.
        let off = unsafe { *d.off.add(i) };
        // SAFETY: `i + 1 <= d.n`.
        let end = unsafe { *d.off.add(i + 1) };
        let len = end - off;
        if len == slen {
            if slen == 0 {
                return Some(i as u32);
            }
            // SAFETY: `d.bytes + off` is valid for `slen` bytes.
            let cand = unsafe {
                slice::from_raw_parts(d.bytes.add(off as usize).cast::<u8>(), slen as usize)
            };
            if cand == needle {
                return Some(i as u32);
            }
        }
    }
    None
}

/// Applies predicate `p` on cube dimension `d` to SoA block-pruning `spec`
/// (`sift_agg_preagg_apply_pred_bound`).
///
/// # Safety
/// `cd`, `p`, and `spec` must be valid; `dicts` may be null or cover `d`.
pub unsafe fn sift_agg_preagg_apply_pred_bound(
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    d: c_int,
    p: *const SiftColPred,
    spec: *mut CSiftPreaggReadSpec,
) {
    if cd.is_null()
        || p.is_null()
        || spec.is_null()
        || d < 0
        || (d as usize) >= SIFT_PREAGG_MAX_DIMS
    {
        return;
    }
    let du = d as usize;
    // SAFETY: pointers are valid.
    let cdr = unsafe { &*cd };
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    // SAFETY: `spec` is valid.
    let spr = unsafe { &mut *spec };
    let kind = cdr.dim_kind[du];
    let uns = pag_dim_unsigned(kind);
    let b = &mut spr.dim_bound[du];

    if pr.op == SIFT_COLOP_ISNULL {
        spr.bound_mask |= 1u16 << du;
        if kind == SIFT_PDIM_NULLFLAG {
            tighten_bound(b, true, true, 0, true, 0);
        } else {
            b.require_null = true;
        }
        return;
    }
    if pr.op == SIFT_COLOP_NOTNULL {
        spr.bound_mask |= 1u16 << du;
        if kind == SIFT_PDIM_NULLFLAG {
            tighten_bound(b, true, true, 1, true, 1);
        } else {
            b.require_nonnull = true;
        }
        return;
    }
    if kind == SIFT_PDIM_INT64 || (trunc_stride(kind) != 0 && !trunc_is_date(kind)) {
        match pr.op {
            SIFT_COLOP_EQ if pr.nvals >= 1 => {
                // SAFETY: `pr.vals[0]` holds integer constant.
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, v, true, v);
            }
            SIFT_COLOP_GE if pr.nvals >= 1 => {
                // SAFETY: `pr.vals[0]` holds integer constant.
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, v, false, 0);
            }
            SIFT_COLOP_GT if pr.nvals >= 1 => {
                // SAFETY: `pr.vals[0]` holds integer constant.
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if v < i64::MAX {
                    tighten_bound(b, false, true, v + 1, false, 0);
                } else {
                    tighten_bound(b, false, true, 1, true, 0);
                }
            }
            SIFT_COLOP_LE if pr.nvals >= 1 => {
                // SAFETY: `pr.vals[0]` holds integer constant.
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, false, 0, true, v);
            }
            SIFT_COLOP_LT if pr.nvals >= 1 => {
                // SAFETY: `pr.vals[0]` holds integer constant.
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if v > i64::MIN {
                    tighten_bound(b, false, false, 0, true, v - 1);
                } else {
                    tighten_bound(b, false, true, 1, true, 0);
                }
            }
            SIFT_COLOP_IN => {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if pr.nvals <= 0 || pr.vals.is_null() {
                    tighten_bound(b, false, true, 1, true, 0);
                } else {
                    // SAFETY: `pr.vals` holds `pr.nvals` entries.
                    let vals = unsafe { slice::from_raw_parts(pr.vals, pr.nvals as usize) };
                    // SAFETY: integer constants use union field `i`.
                    let mut lo = unsafe { vals[0].v.i };
                    let mut hi = lo;
                    for v in &vals[1..] {
                        // SAFETY: integer constant uses union field `i`.
                        let vi = unsafe { v.v.i };
                        lo = lo.min(vi);
                        hi = hi.max(vi);
                    }
                    tighten_bound(b, false, true, lo, true, hi);
                }
            }
            _ => {}
        }
        return;
    }

    if trunc_is_date(kind) {
        if pr.op == SIFT_COLOP_EQ && pr.nvals >= 1 {
            // SAFETY: `pr.vals[0]` holds date constant.
            if let Some(ts) = calendar_date_ts(unsafe { (*pr.vals).v.i }) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, ts, true, ts);
            }
        } else if (pr.op == SIFT_COLOP_GE || pr.op == SIFT_COLOP_GT) && pr.nvals >= 1 {
            // SAFETY: `pr.vals[0]` holds date constant.
            let day = unsafe { (*pr.vals).v.i } + i64::from(pr.op == SIFT_COLOP_GT);
            if let Some(ts) = calendar_date_ts(day) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, ts, false, 0);
            }
        } else if (pr.op == SIFT_COLOP_LE || pr.op == SIFT_COLOP_LT) && pr.nvals >= 1 {
            // SAFETY: `pr.vals[0]` holds date constant.
            let day = unsafe { (*pr.vals).v.i } - i64::from(pr.op == SIFT_COLOP_LT);
            if let Some(ts) = calendar_date_ts(day) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, false, 0, true, ts);
            }
        } else if pr.op == SIFT_COLOP_IN {
            spr.bound_mask |= 1u16 << du;
            b.require_nonnull = true;
            if pr.nvals <= 0 || pr.vals.is_null() {
                tighten_bound(b, false, true, 1, true, 0);
            } else {
                // SAFETY: `pr.vals` holds `pr.nvals` entries.
                let vals = unsafe { slice::from_raw_parts(pr.vals, pr.nvals as usize) };
                let mut lo = i64::MAX;
                let mut hi = i64::MIN;
                let mut any = false;
                for v in vals {
                    // SAFETY: date constant uses union field `i`.
                    if let Some(ts) = calendar_date_ts(unsafe { v.v.i }) {
                        if !any || ts < lo {
                            lo = ts;
                        }
                        if !any || ts > hi {
                            hi = ts;
                        }
                        any = true;
                    }
                }
                if any {
                    tighten_bound(b, false, true, lo, true, hi);
                } else {
                    tighten_bound(b, false, true, 1, true, 0);
                }
            }
        }
        return;
    }

    if kind == SIFT_PDIM_MONTH {
        if pr.nvals >= 1
            && matches!(
                pr.op,
                SIFT_COLOP_EQ | SIFT_COLOP_GE | SIFT_COLOP_GT | SIFT_COLOP_LE | SIFT_COLOP_LT
            )
        {
            // SAFETY: `pr.vals[0]` holds date constant.
            let vi = unsafe { (*pr.vals).v.i };
            if (SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&vi) {
                let m = i64::from(pag_date_month(vi as i32));
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if pr.op == SIFT_COLOP_EQ {
                    tighten_bound(b, false, true, m, true, m);
                } else if pr.op == SIFT_COLOP_GE || pr.op == SIFT_COLOP_GT {
                    tighten_bound(b, false, true, m, false, 0);
                } else {
                    tighten_bound(b, false, false, 0, true, m);
                }
            }
        }
        return;
    }

    if kind == SIFT_PDIM_DICT32 && !dicts.is_null() {
        // SAFETY: `du < cd.ndims` within `dicts`.
        let dict = unsafe { &(*dicts.add(du)).d };
        if dict.n > 0 {
            if pr.op == SIFT_COLOP_EQ && pr.nvals >= 1 {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                // SAFETY: `pr.vals[0]` holds string constant.
                let v0 = unsafe { &*pr.vals };
                // SAFETY: `v0.v.s` is valid for `v0.len` bytes.
                if let Some(code) = unsafe { dict_lookup_code(dict, v0.v.s, v0.len) } {
                    tighten_bound(b, uns, true, i64::from(code), true, i64::from(code));
                } else {
                    tighten_bound(b, uns, true, 1, true, 0);
                }
            } else if pr.op == SIFT_COLOP_IN {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                let mut lo = u32::MAX;
                let mut hi = 0u32;
                let mut any = false;
                if pr.nvals > 0 && !pr.vals.is_null() {
                    // SAFETY: `pr.vals` holds `pr.nvals` entries.
                    let vals = unsafe { slice::from_raw_parts(pr.vals, pr.nvals as usize) };
                    for vj in vals {
                        // SAFETY: `vj.v.s` is valid for `vj.len` bytes.
                        if let Some(code) = unsafe { dict_lookup_code(dict, vj.v.s, vj.len) } {
                            if !any || code < lo {
                                lo = code;
                            }
                            if !any || code > hi {
                                hi = code;
                            }
                            any = true;
                        }
                    }
                }
                if any {
                    tighten_bound(b, uns, true, i64::from(lo), true, i64::from(hi));
                } else {
                    tighten_bound(b, uns, true, 1, true, 0);
                }
            }
        }
    }
}

unsafe fn apply_qual_bounds(
    cd: *const CSiftPreaggCubeDesc,
    dict: *const CSiftKeyDict,
    qual_dim: *const c_int,
    q: *const CSiftPreaggQual,
    spec: *mut CSiftPreaggReadSpec,
) {
    if q.is_null() {
        return;
    }
    // SAFETY: `q` is non-null.
    let qr = unsafe { &*q };
    if qr.kind == PQ_PRED {
        // SAFETY: `qr.leaf_id` indexes `qual_dim`.
        let d = unsafe { *qual_dim.add(qr.leaf_id as usize) };
        if d >= 0 {
            // SAFETY: applies predicate bound.
            unsafe { sift_agg_preagg_apply_pred_bound(cd, dict, d, &qr.pred, spec) };
        }
    } else if qr.kind == PQ_AND {
        for i in 0..qr.nkids.max(0) as usize {
            // SAFETY: `i < qr.nkids`.
            unsafe { apply_qual_bounds(cd, dict, qual_dim, qr.kids.add(i), spec) };
        }
    }
}

/// Builds a projected SoA `SiftPreaggReadSpec` with dimension/measure masks and predicate bounds
/// (`sift_agg_preagg_build_read_spec`).
///
/// # Safety
/// `pa`, `pb`, `o`, and `spec` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_build_read_spec(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    allow_soa_only: bool,
    spec: *mut CSiftPreaggReadSpec,
) {
    if pa.is_null() || pb.is_null() || o.is_null() || spec.is_null() {
        return;
    }
    // SAFETY: zeroes `spec`.
    unsafe { ptr::write_bytes(spec, 0, 1) };
    let mut cd: *const CSiftPreaggCubeDesc = ptr::null();
    let mut dict: *const CSiftKeyDict = ptr::null();
    let mut pred_dim: *const c_int = ptr::null();
    let mut quals: *const CSiftPreaggQual = ptr::null();
    let mut nquals = 0i32;
    let mut qual_dim: *const c_int = ptr::null();
    // SAFETY: non-throwing C helper fills dim/meas/dist/sketch masks & extracts pointers.
    unsafe {
        sift_f2e_pg_soa_build_read_spec_masks(
            pa,
            pb,
            o,
            allow_soa_only,
            spec,
            &mut cd,
            &mut dict,
            &mut pred_dim,
            &mut quals,
            &mut nquals,
            &mut qual_dim,
        );
    }
    // SAFETY: `o` is valid.
    let or = unsafe { &*o };
    for k in 0..or.npreds.max(0) as usize {
        // SAFETY: `k < or.npreds`.
        let d = unsafe { *pred_dim.add(k) };
        let dec = if or.decided.is_null() {
            false
        } else {
            // SAFETY: `k < or.npreds` within `or.decided`.
            unsafe { *or.decided.add(k) }
        };
        if d >= 0 && !dec {
            // SAFETY: `spec` is valid.
            unsafe { (*spec).dim_mask |= 1u16 << (d as u32) };
            // SAFETY: `k < or.npreds`.
            unsafe { sift_agg_preagg_apply_pred_bound(cd, dict, d, or.preds.add(k), spec) };
        }
    }
    for k in 0..nquals.max(0) as usize {
        // SAFETY: `k < nquals`.
        unsafe { apply_qual_bounds(cd, dict, qual_dim, quals.add(k), spec) };
    }
}
