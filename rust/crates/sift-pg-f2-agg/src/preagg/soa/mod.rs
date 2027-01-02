use crate::preagg::core::views::QualRef;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::types::{SiftPreaggDimBound, SiftPreaggReadSpec};
pub(crate) mod fold;
use crate::consts::{ASRC_DIM, ASRC_DIM_DIST, ASRC_DIST, ASRC_HLL, ASRC_MEAS};
use crate::consts::{PQ_AND, PQ_OR, PQ_PRED};
use crate::preagg::core::abi::{CSiftAggPreagg, SIFT_PAG_WIRE_SOA};
use crate::preagg::elem_month::{
    CSiftPreaggCubeDesc, SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, pag_date_month,
};
use crate::preagg::scope::CSiftKeyDict;
use core::ffi::{c_int, c_void};

use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_LE,
    SIFT_COL_CMP_LT, SIFT_COL_CMP_NE, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL,
};
use sift_abi::format::{SIFT_PDIM_IMAGE32, SIFT_PDIM_NULLFLAG};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColPred;

/// C-ABI mirror of `SiftPreaggSoaGran` (`src/col/f2/journal.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggSoaGran {
    pub ncells: u32,
    row_count: *mut u64,
    dim_null_mask: *mut u16,
    grp_flags: *mut u8,
    pub dim_mask: u16,
    dim_i64: [*mut i64; SIFT_PREAGG_MAX_DIMS],
    dim_u32: [*mut u32; SIFT_PREAGG_MAX_DIMS],
    pub meas_mask: u16,
    meas: [*mut c_void; SIFT_PREAGG_MAX_MEAS],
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
fn tighten_bound(b: &mut SiftPreaggDimBound, uns: bool, set_lo: bool, lo: i64, set_hi: bool, hi: i64) {
    if set_lo && (!b.has_lo || if uns { (lo as u64) > (b.lo as u64) } else { lo > b.lo }) {
        b.lo = lo;
        b.has_lo = true;
    }
    if set_hi && (!b.has_hi || if uns { (hi as u64) < (b.hi as u64) } else { hi < b.hi }) {
        b.hi = hi;
        b.has_hi = true;
    }
}
pub fn sift_agg_preagg_tighten_bound(
    spr: &mut SiftPreaggReadSpec,
    d: c_int,
    uns: bool,
    require_nonnull: bool,
    set_lo: bool,
    lo: i64,
    set_hi: bool,
    hi: i64,
) {
    if d < 0 || (d as usize) >= SIFT_PREAGG_MAX_DIMS {
        return;
    }

    let du = d as usize;
    if require_nonnull {
        spr.bound_mask |= 1u16 << du;
        spr.dim_bound[du].require_nonnull = true;
    }
    tighten_bound(&mut spr.dim_bound[du], uns, set_lo, lo, set_hi, hi);
}
pub(crate) fn dict_lookup_code(kd: &CSiftKeyDict, needle: &[u8]) -> Option<u32> {
    let d = &kd.d;
    unsafe {
        if d.n == 0 || d.off.is_null() || d.bytes.is_null() {
            return None;
        }
        let slen = needle.len() as u32;
        for i in 0..d.n as usize {
            let off = *d.off.add(i);
            let end = *d.off.add(i + 1);
            let len = end - off;
            if len == slen {
                if slen == 0 {
                    return Some(i as u32);
                }
                let cand = sift_pg_base::guard::opt_slice(d.bytes.add(off as usize).cast::<u8>(), slen as usize);
                if cand == needle {
                    return Some(i as u32);
                }
            }
        }
        None
    }
}
pub fn sift_agg_preagg_apply_pred_bound(
    cd: &CSiftPreaggCubeDesc,
    dicts: &[CSiftKeyDict],
    d: c_int,
    p: &SiftColPred,
    spr: &mut SiftPreaggReadSpec,
) {
    if d < 0 || (d as usize) >= SIFT_PREAGG_MAX_DIMS {
        return;
    }
    let du = d as usize;

    let kind = cd.dim_kind[du];
    let uns = pag_dim_unsigned(kind);
    let b = &mut spr.dim_bound[du];
    if p.op == SIFT_COL_CMP_ISNULL {
        spr.bound_mask |= 1u16 << du;
        if kind == SIFT_PDIM_NULLFLAG {
            tighten_bound(b, true, true, 0, true, 0);
        } else {
            b.require_null = true;
        }
        return;
    }
    if p.op == SIFT_COL_CMP_NOTNULL {
        spr.bound_mask |= 1u16 << du;
        if kind == SIFT_PDIM_NULLFLAG {
            tighten_bound(b, true, true, 1, true, 1);
        } else {
            b.require_nonnull = true;
        }
        return;
    }
    if kind == SIFT_PDIM_INT64 || (trunc_stride(kind) != 0 && !trunc_is_date(kind)) {
        match p.op {
            SIFT_COL_CMP_EQ if p.nvals >= 1 => {
                let v = unsafe { (*p.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, v, true, v);
            }
            SIFT_COL_CMP_GE if p.nvals >= 1 => {
                let v = unsafe { (*p.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, v, false, 0);
            }
            SIFT_COL_CMP_GT if p.nvals >= 1 => {
                let v = unsafe { (*p.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if v < i64::MAX {
                    tighten_bound(b, false, true, v + 1, false, 0);
                } else {
                    tighten_bound(b, false, true, 1, true, 0);
                }
            }
            SIFT_COL_CMP_LE if p.nvals >= 1 => {
                let v = unsafe { (*p.vals).v.i };
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, false, 0, true, v);
            }
            SIFT_COL_CMP_LT if p.nvals >= 1 => {
                let v = unsafe { (*p.vals).v.i };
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
                if p.nvals <= 0 || p.vals.is_null() {
                    tighten_bound(b, false, true, 1, true, 0);
                } else {
                    let vals = unsafe { sift_pg_base::guard::opt_slice(p.vals, p.nvals as usize) };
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
        if p.op == SIFT_COL_CMP_EQ && p.nvals >= 1 {
            if let Some(ts) = calendar_date_ts(unsafe { (*p.vals).v.i }) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, ts, true, ts);
            }
        } else if (p.op == SIFT_COL_CMP_GE || p.op == SIFT_COL_CMP_GT) && p.nvals >= 1 {
            let day = unsafe { (*p.vals).v.i } + i64::from(p.op == SIFT_COL_CMP_GT);
            if let Some(ts) = calendar_date_ts(day) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, true, ts, false, 0);
            }
        } else if (p.op == SIFT_COL_CMP_LE || p.op == SIFT_COL_CMP_LT) && p.nvals >= 1 {
            let day = unsafe { (*p.vals).v.i } - i64::from(p.op == SIFT_COL_CMP_LT);
            if let Some(ts) = calendar_date_ts(day) {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                tighten_bound(b, false, false, 0, true, ts);
            }
        } else if p.op == SIFT_COL_CMP_IN {
            spr.bound_mask |= 1u16 << du;
            b.require_nonnull = true;
            if p.nvals <= 0 || p.vals.is_null() {
                tighten_bound(b, false, true, 1, true, 0);
            } else {
                let vals = unsafe { sift_pg_base::guard::opt_slice(p.vals, p.nvals as usize) };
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
        if p.nvals >= 1
            && matches!(p.op, SIFT_COL_CMP_EQ | SIFT_COL_CMP_GE | SIFT_COL_CMP_GT | SIFT_COL_CMP_LE | SIFT_COL_CMP_LT)
        {
            let vi = unsafe { (*p.vals).v.i };
            if (SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&vi) {
                let m = i64::from(pag_date_month(vi as i32));
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                if p.op == SIFT_COL_CMP_EQ {
                    tighten_bound(b, false, true, m, true, m);
                } else if p.op == SIFT_COL_CMP_GE || p.op == SIFT_COL_CMP_GT {
                    tighten_bound(b, false, true, m, false, 0);
                } else {
                    tighten_bound(b, false, false, 0, true, m);
                }
            }
        }
        return;
    }
    if kind == SIFT_PDIM_DICT32 {
        let dict = &dicts[du].d;
        if dict.n > 0 {
            if p.op == SIFT_COL_CMP_EQ && p.nvals >= 1 {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                let v0 = unsafe { &*p.vals };
                if let Some(code) = dict_lookup_code(&dicts[du], unsafe { opt_slice(v0.v.s.cast(), v0.len as usize) }) {
                    tighten_bound(b, uns, true, i64::from(code), true, i64::from(code));
                } else {
                    tighten_bound(b, uns, true, 1, true, 0);
                }
            } else if p.op == SIFT_COL_CMP_IN {
                spr.bound_mask |= 1u16 << du;
                b.require_nonnull = true;
                let mut lo = u32::MAX;
                let mut hi = 0u32;
                let mut any = false;
                if p.nvals > 0 && !p.vals.is_null() {
                    let vals = unsafe { sift_pg_base::guard::opt_slice(p.vals, p.nvals as usize) };
                    for vj in vals {
                        if let Some(code) =
                            dict_lookup_code(&dicts[du], unsafe { opt_slice(vj.v.s.cast(), vj.len as usize) })
                        {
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
        let overlaps =
            if uns { (lo as u64) <= (prev_hi as u64).saturating_add(1) } else { lo <= prev_hi.saturating_add(1) };
        if overlaps {
            let new_hi = if uns { (prev_hi as u64).max(hi as u64) as i64 } else { prev_hi.max(hi) };
            spans[w].1 = new_hi;
        } else {
            w += 1;
            spans[w] = (lo, hi);
        }
    }
    spans.truncate(w + 1);
}

fn apply_qual_bounds(
    cd: &CSiftPreaggCubeDesc,
    dict: &[CSiftKeyDict],
    qual_dim: &[c_int],
    qr: QualRef<'_>,
    spec: &mut SiftPreaggReadSpec,
    scratch: &mut SoaReadSpecScratch,
) {
    unsafe {
        if qr.kind == PQ_PRED {
            let d = qual_dim[qr.leaf_id as usize];
            if d >= 0 {
                sift_agg_preagg_apply_pred_bound(cd, dict, d, &qr.pred, spec);
            }
        } else if qr.kind == PQ_AND {
            for i in 0..qr.nkids.max(0) as usize {
                apply_qual_bounds(cd, dict, qual_dim, QualRef::new(&*qr.kids.add(i)), spec, scratch);
            }
        } else if qr.kind == PQ_OR && qr.nkids >= 2 {
            let nkids = qr.nkids as usize;
            let mut kid_specs: Vec<SiftPreaggReadSpec> = Vec::with_capacity(nkids);
            let mut common_mask = u16::MAX;
            for i in 0..nkids {
                let mut ks: SiftPreaggReadSpec = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut kscratch = SoaReadSpecScratch::default();
                apply_qual_bounds(cd, dict, qual_dim, QualRef::new(&*qr.kids.add(i)), &mut ks, &mut kscratch);
                common_mask &= ks.bound_mask;
                kid_specs.push(ks);
            }
            if common_mask == 0 {
                return;
            }
            let cdr = cd;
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
                    let empty = if uns { (kb.lo as u64) > (kb.hi as u64) } else { kb.lo > kb.hi };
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

pub(crate) fn sift_agg_preagg_build_read_spec(
    pa: &CSiftAggPreagg,
    o: &GranuleOffer<'_>,
    scratch: &mut SoaReadSpecScratch,
) -> SiftPreaggReadSpec {
    unsafe {
        let pb = &pa.pb;
        let plan = &*pa.spec;
        let pp = &*pb.pp;
        let cd = &pp.cube[pb.cube as usize];
        let mut sp: SiftPreaggReadSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let qual_dim = opt_slice(pb.qual_dim, pb.nqual_leaves as usize);
        let mut mark = |d: i32| {
            if d >= 0 {
                sp.dim_mask |= 1u16 << d
            }
        };
        for &d in pb.key_dim[..plan.keys.len()].iter().chain(qual_dim) {
            mark(d)
        }
        if !pa.fc.is_null() {
            for &d in opt_slice(pb.fcol_dim, plan.nfcols as usize) {
                mark(d)
            }
        }
        mark(pb.scope.scope_dim);
        mark(pb.map_dim);
        sp.need_bins = pb.map_dim >= 0;
        if let Some(ext) = plan.ext.as_ref() {
            for (dim, keys) in ext.dim[..ext.ndims as usize].iter().zip(&pb.star_key_dim) {
                for &d in &keys[..dim.nkeys as usize] {
                    mark(d)
                }
            }
        }
        for a in opt_slice(pb.agg, plan.calls.len()) {
            match a.src {
                ASRC_MEAS => sp.meas_mask |= 1u16 << a.idx,
                ASRC_DIM | ASRC_DIM_DIST => sp.dim_mask |= 1u16 << a.idx,
                ASRC_DIST => sp.dist_mask |= 1u64 << a.idx,
                ASRC_HLL => sp.sketch_mask |= 1u16 << a.idx,
                _ => {}
            }
        }
        sp.soa_only = pp.wire_layout == SIFT_PAG_WIRE_SOA
            && pb.map_dim < 0
            && plan.ext.is_null()
            && !pb.has_dist
            && plan.scope_weights.is_null()
            && pa.fc.is_null()
            && sp.sketch_mask == 0;
        for (k, &d) in opt_slice(pb.pred_dim, o.preds().len()).iter().enumerate() {
            if d >= 0 && !o.is_decided(k) {
                sp.dim_mask |= 1u16 << d;
                sift_agg_preagg_apply_pred_bound(cd, &pb.dict, d, &o.preds()[k], &mut sp);
            }
        }
        for q in pb.qualifiers() {
            apply_qual_bounds(cd, &pb.dict, qual_dim, QualRef::new(q), &mut sp, scratch)
        }
        sp
    }
}
