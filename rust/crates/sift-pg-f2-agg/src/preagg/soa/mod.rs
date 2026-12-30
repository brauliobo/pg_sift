pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_soa_build_read_spec_masks, sift_f2e_pg_soa_finish_batch,
    sift_f2e_pg_soa_fold_prepare,
};
pub(crate) mod fold;
use crate::consts::{PQ_AND, PQ_OR, PQ_PRED};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN,
    SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS,
    pag_date_month,
};
use crate::preagg::scope::CSiftKeyDict;
use crate::preagg::time::CSiftPreaggQual;
use crate::source::totals::CAggAcc;
use crate::two::star_read::{CSiftPreaggDimBound, CSiftPreaggReadSpec};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
pub use fold::*;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL,
    SIFT_COL_CMP_LE, SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL,
};
use sift_abi::format::{SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG};
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec};
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;
use sift_vec::VEC_WORDS;
/// C-ABI mirror of `SiftPreaggSoaGran` (`src/col/f2/journal.h`).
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
use crate::preagg::core::host::sift_host_check_interrupts;
use crate::preagg::elem::is_dict_dim;
#[inline]
const fn pag_dim_unsigned(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32 || kind == SIFT_PDIM_NULLFLAG
}
use crate::preagg::dist::{trunc_is_date, trunc_stride};
use crate::preagg::elem::ts_finite;
use crate::preagg::elem_month::calendar_date_timestamp as calendar_date_ts;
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
    let spr = unsafe { &mut *spec };
    let du = d as usize;
    if require_nonnull {
        spr.bound_mask |= 1u16 << du;
        spr.dim_bound[du].require_nonnull = true;
    }
    tighten_bound(&mut spr.dim_bound[du], uns, set_lo, lo, set_hi, hi);
}
unsafe fn dict_lookup_code(d: &CSiftGranuleDict, s: *const c_char, slen: u32) -> Option<u32> {
    unsafe {
        if d.n == 0 || d.off.is_null() || d.bytes.is_null() {
            return None;
        }
        let needle = if slen == 0 {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(s.cast::<u8>(), slen as usize)
        };
        for i in 0..d.n as usize {
            let off = *d.off.add(i);
            let end = *d.off.add(i + 1);
            let len = end - off;
            if len == slen {
                if slen == 0 {
                    return Some(i as u32);
                }
                let cand = sift_pg_base::guard::opt_slice(
                    d.bytes.add(off as usize).cast::<u8>(),
                    slen as usize,
                );
                if cand == needle {
                    return Some(i as u32);
                }
            }
        }
        None
    }
}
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
    let (cdr, pr, spr) = unsafe { (&*cd, &*p, &mut *spec) };
    let kind = cdr.dim_kind[du];
    let uns = pag_dim_unsigned(kind);
    let b = &mut spr.dim_bound[du];
    if pr.op == SIFT_COL_CMP_ISNULL {
        spr.bound_mask |= 1u16 << du;
        if kind == SIFT_PDIM_NULLFLAG {
            tighten_bound(b, true, true, 0, true, 0);
        } else {
            b.require_null = true;
        }
        return;
    }
    if pr.op == SIFT_COL_CMP_NOTNULL {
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
            SIFT_COL_CMP_EQ if pr.nvals >= 1 => {
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, v, true, v);
            }
            SIFT_COL_CMP_GE if pr.nvals >= 1 => {
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, v, false, 0);
            }
            SIFT_COL_CMP_GT if pr.nvals >= 1 => {
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if v < i64::MAX {
                    tighten_bound(b, false, true, v + 1, false, 0);
                } else {
                    tighten_bound(b, false, true, 1, true, 0);
                }
            }
            SIFT_COL_CMP_LE if pr.nvals >= 1 => {
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, false, 0, true, v);
            }
            SIFT_COL_CMP_LT if pr.nvals >= 1 => {
                let v = unsafe { (*pr.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if v > i64::MIN {
                    tighten_bound(b, false, false, 0, true, v - 1);
                } else {
                    tighten_bound(b, false, true, 1, true, 0);
                }
            }
            SIFT_COL_CMP_IN => {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if pr.nvals <= 0 || pr.vals.is_null() {
                    tighten_bound(b, false, true, 1, true, 0);
                } else {
                    let vals =
                        unsafe { sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize) };
                    let mut lo = unsafe { vals[0].v.i };
                    let mut hi = lo;
                    for v in &vals[1..] {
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
        if pr.op == SIFT_COL_CMP_EQ && pr.nvals >= 1 {
            if let Some(ts) = calendar_date_ts(unsafe { (*pr.vals).v.i }) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, ts, true, ts);
            }
        } else if (pr.op == SIFT_COL_CMP_GE || pr.op == SIFT_COL_CMP_GT) && pr.nvals >= 1 {
            let day = unsafe { (*pr.vals).v.i } + i64::from(pr.op == SIFT_COL_CMP_GT);
            if let Some(ts) = calendar_date_ts(day) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, ts, false, 0);
            }
        } else if (pr.op == SIFT_COL_CMP_LE || pr.op == SIFT_COL_CMP_LT) && pr.nvals >= 1 {
            let day = unsafe { (*pr.vals).v.i } - i64::from(pr.op == SIFT_COL_CMP_LT);
            if let Some(ts) = calendar_date_ts(day) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, false, 0, true, ts);
            }
        } else if pr.op == SIFT_COL_CMP_IN {
            spr.bound_mask |= 1u16 << du;
            b.require_nonnull = true;
            if pr.nvals <= 0 || pr.vals.is_null() {
                tighten_bound(b, false, true, 1, true, 0);
            } else {
                let vals = unsafe { sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize) };
                let mut lo = i64::MAX;
                let mut hi = i64::MIN;
                let mut any = false;
                for v in vals {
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
                SIFT_COL_CMP_EQ
                    | SIFT_COL_CMP_GE
                    | SIFT_COL_CMP_GT
                    | SIFT_COL_CMP_LE
                    | SIFT_COL_CMP_LT
            )
        {
            let vi = unsafe { (*pr.vals).v.i };
            if (SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&vi) {
                let m = i64::from(pag_date_month(vi as i32));
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if pr.op == SIFT_COL_CMP_EQ {
                    tighten_bound(b, false, true, m, true, m);
                } else if pr.op == SIFT_COL_CMP_GE || pr.op == SIFT_COL_CMP_GT {
                    tighten_bound(b, false, true, m, false, 0);
                } else {
                    tighten_bound(b, false, false, 0, true, m);
                }
            }
        }
        return;
    }
    if kind == SIFT_PDIM_DICT32 && !dicts.is_null() {
        let dict = unsafe { &(*dicts.add(du)).d };
        if dict.n > 0 {
            if pr.op == SIFT_COL_CMP_EQ && pr.nvals >= 1 {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                let v0 = unsafe { &*pr.vals };
                if let Some(code) = unsafe { dict_lookup_code(dict, v0.v.s, v0.len) } {
                    tighten_bound(b, uns, true, i64::from(code), true, i64::from(code));
                } else {
                    tighten_bound(b, uns, true, 1, true, 0);
                }
            } else if pr.op == SIFT_COL_CMP_IN {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                let mut lo = u32::MAX;
                let mut hi = 0u32;
                let mut any = false;
                if pr.nvals > 0 && !pr.vals.is_null() {
                    let vals =
                        unsafe { sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize) };
                    for vj in vals {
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
#[derive(Default)]
pub(crate) struct SoaReadSpecScratch {
    spans: Vec<(Vec<i64>, Vec<i64>)>,
}

fn coalesce_spans(spans: &mut Vec<(i64, i64)>, uns: bool) {
    if spans.len() <= 1 {
        return;
    }
    if uns {
        spans.sort_unstable_by_key(|&(lo, hi)| (lo as u64, hi as u64));
    } else {
        spans.sort_unstable();
    }
    let mut w = 0usize;
    for i in 1..spans.len() {
        let (lo, hi) = spans[i];
        let (_, prev_hi) = spans[w];
        let overlaps = if uns {
            (lo as u64) <= (prev_hi as u64).saturating_add(1)
        } else {
            lo <= prev_hi.saturating_add(1)
        };
        if overlaps {
            let new_hi = if uns {
                (prev_hi as u64).max(hi as u64) as i64
            } else {
                prev_hi.max(hi)
            };
            spans[w].1 = new_hi;
        } else {
            w += 1;
            spans[w] = (lo, hi);
        }
    }
    spans.truncate(w + 1);
}

unsafe fn apply_qual_bounds(
    cd: *const CSiftPreaggCubeDesc,
    dict: *const CSiftKeyDict,
    qual_dim: *const c_int,
    q: *const CSiftPreaggQual,
    spec: &mut CSiftPreaggReadSpec,
    scratch: &mut SoaReadSpecScratch,
) {
    unsafe {
        if q.is_null() {
            return;
        }
        let qr = &*q;
        if qr.kind == PQ_PRED {
            let d = *qual_dim.add(qr.leaf_id as usize);
            if d >= 0 {
                sift_agg_preagg_apply_pred_bound(cd, dict, d, &qr.pred, spec);
            }
        } else if qr.kind == PQ_AND {
            for i in 0..qr.nkids.max(0) as usize {
                apply_qual_bounds(cd, dict, qual_dim, qr.kids.add(i), spec, scratch);
            }
        } else if qr.kind == PQ_OR && qr.nkids >= 2 {
            let nkids = qr.nkids as usize;
            let mut kid_specs: Vec<CSiftPreaggReadSpec> = Vec::with_capacity(nkids);
            let mut common_mask = u16::MAX;
            for i in 0..nkids {
                let mut ks: CSiftPreaggReadSpec = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut kscratch = SoaReadSpecScratch::default();
                apply_qual_bounds(cd, dict, qual_dim, qr.kids.add(i), &mut ks, &mut kscratch);
                common_mask &= ks.bound_mask;
                kid_specs.push(ks);
            }
            if common_mask == 0 {
                return;
            }
            let cdr = &*cd;
            let ndims = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
            for d in 0..ndims {
                if (common_mask & (1u16 << d)) == 0 {
                    continue;
                }
                let uns = pag_dim_unsigned(cdr.dim_kind[d]);
                let mut spans: Vec<(i64, i64)> = Vec::with_capacity(nkids);
                let mut all_bounded = true;
                let mut all_nonnull = true;
                for ks in &kid_specs {
                    let kb = &ks.dim_bound[d];
                    if !kb.has_lo || !kb.has_hi || kb.require_null {
                        all_bounded = false;
                        break;
                    }
                    all_nonnull &= kb.require_nonnull;
                    let empty = if uns {
                        (kb.lo as u64) > (kb.hi as u64)
                    } else {
                        kb.lo > kb.hi
                    };
                    if !empty {
                        spans.push((kb.lo, kb.hi));
                    }
                }
                if !all_bounded {
                    continue;
                }
                spec.bound_mask |= 1u16 << d;
                let b = &mut spec.dim_bound[d];
                if all_nonnull {
                    b.require_nonnull = true;
                }
                if spans.is_empty() {
                    tighten_bound(b, uns, true, 1, true, 0);
                    continue;
                }
                coalesce_spans(&mut spans, uns);
                let outer_lo = spans[0].0;
                let outer_hi = spans[spans.len() - 1].1;
                tighten_bound(b, uns, true, outer_lo, true, outer_hi);
                if spans.len() >= 2 && spans.len() <= usize::from(u16::MAX) && b.nspans == 0 {
                    let lo_v: Vec<i64> = spans.iter().map(|&(lo, _)| lo).collect();
                    let hi_v: Vec<i64> = spans.iter().map(|&(_, hi)| hi).collect();
                    b.nspans = spans.len() as u16;
                    b.span_lo = lo_v.as_ptr();
                    b.span_hi = hi_v.as_ptr();
                    scratch.spans.push((lo_v, hi_v));
                }
            }
        }
    }
}
pub(crate) unsafe fn sift_agg_preagg_build_read_spec(
    pa: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    allow_soa_only: bool,
    spec: *mut CSiftPreaggReadSpec,
    scratch: &mut SoaReadSpecScratch,
) {
    unsafe {
        if pa.is_null() || pb.is_null() || o.is_null() || spec.is_null() {
            return;
        }
        sift_pg_base::guard::opt_slice_mut(spec.cast::<u8>(), size_of::<CSiftPreaggReadSpec>())
            .fill(0);
        let mut cd = ptr::null();
        let mut dict = ptr::null();
        let mut pred_dim = ptr::null();
        let mut quals = ptr::null();
        let mut nquals = 0i32;
        let mut qual_dim = ptr::null();
        sift_f2e_pg_soa_build_read_spec_masks(
            pa,
            pb,
            &*o,
            allow_soa_only,
            spec,
            &mut cd,
            &mut dict,
            &mut pred_dim,
            &mut quals,
            &mut nquals,
            &mut qual_dim,
        );
        let or = &*o;
        for (k, &d) in sift_pg_base::guard::opt_slice(pred_dim, or.npreds.max(0) as usize)
            .iter()
            .enumerate()
        {
            let dec = if or.decided.is_null() {
                false
            } else {
                *or.decided.add(k)
            };
            if d >= 0 && !dec {
                (*spec).dim_mask |= 1u16 << (d as u32);
                sift_agg_preagg_apply_pred_bound(cd, dict, d, or.preds.add(k), spec);
            }
        }
        for k in 0..nquals.max(0) as usize {
            apply_qual_bounds(cd, dict, qual_dim, quals.add(k), &mut *spec, scratch);
        }
    }
}
