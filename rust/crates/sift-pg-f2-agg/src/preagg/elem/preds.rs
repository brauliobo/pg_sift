use core::ffi::{c_int, c_void};
use core::{ptr, slice};

use sift_abi::HostMemCtx;

use crate::common::{host_alloc_in, host_free_ptr};
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PAG_MONTH_DAY_MAX,
    SIFT_PAG_MONTH_DAY_MIN, SIFT_PDIM_DATE_DAY, SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DICT32,
    SIFT_PDIM_INT64, SIFT_PDIM_MONTH, SIFT_PREAGG_MAX_DIMS, pag_floor_div,
};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::source::pred::{
    CSiftPredSet, pred_in_i64_inner, sift_f2_collation_undecided, str_pred_in_inner,
};
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, ZoneVerdict, sift_f2_zone_verdict,
};

use super::*;
use sift_abi::SiftErrBuf;

#[inline]
pub(super) const fn trunc_boundary_aligned(kind: u8, op: u32, mut b: i64) -> bool {
    let is_date = kind == SIFT_PDIM_MONTH || trunc_is_date(kind);
    let tk = if kind == SIFT_PDIM_MONTH {
        SIFT_PDIM_DATE_MONTH
    } else {
        kind
    };
    if is_date {
        if b == (i32::MIN as i64) || b == (i32::MAX as i64) {
            return false;
        }
    } else if b == i64::MIN || b == i64::MAX {
        return false;
    }
    if op == SIFT_COL_CMP_LE || op == SIFT_COL_CMP_GT {
        if is_date {
            if b == (i32::MAX as i64) - 1 {
                return false;
            }
        } else if b == i64::MAX - 1 {
            return false;
        }
        b += 1;
    } else if op != SIFT_COL_CMP_LT && op != SIFT_COL_CMP_GE {
        return false;
    }
    preagg_trunc_aligned(tk, b)
}

#[inline]
unsafe fn valid_row_dim_pred<'a>(
    d: *const SiftColDef,
    p: *const SiftColPred,
) -> Option<(&'a SiftColDef, &'a SiftColPred)> {
    if d.is_null() || p.is_null() {
        return None;
    }
    // SAFETY: `d` and `p` are non-null and valid per caller contract.
    unsafe {
        if !sift_agg_preagg_row_dim(d) {
            return None;
        }
        let dr = &*d;
        if dr.lane != 0 || dr.lanes > 1 {
            return None;
        }
        Some((dr, &*p))
    }
}

/// Returns whether predicate `p` on leaf `d` can be evaluated on a cube dimension of `kind`
/// (`sift_agg_preagg_pred_on_dim`).
///
/// # Safety
/// `d` and `p` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_pred_on_dim(
    d: *const SiftColDef,
    p: *const SiftColPred,
    kind: u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let kind = kind as u8;
        let Some((dr, pr)) = valid_row_dim_pred(d, p) else {
            return false;
        };
        if kind == SIFT_PDIM_IMAGE32 || kind == SIFT_PDIM_NULLFLAG {
            return pr.op == SIFT_COL_CMP_ISNULL || pr.op == SIFT_COL_CMP_NOTNULL;
        }
        if kind != SIFT_PDIM_DICT32 && dr.store != SIFT_COLS_INT {
            return false;
        }
        if kind == SIFT_PDIM_DICT32 && (dr.store != SIFT_COLS_STR || dr.col_type != SIFT_COLT_TEXT)
        {
            return false;
        }
        if kind == SIFT_PDIM_MONTH || trunc_stride(kind) != 0 {
            let is_date = kind == SIFT_PDIM_MONTH || trunc_is_date(kind);
            if def_has_kinds(dr) {
                return false;
            }
            let type_ok = if is_date {
                dr.col_type == SIFT_COLT_DATE
            } else {
                dr.col_type == SIFT_COLT_TIMESTAMP || dr.col_type == SIFT_COLT_TIMESTAMPTZ
            };
            if !type_ok {
                return false;
            }
            if pr.op == SIFT_COL_CMP_ISNULL || pr.op == SIFT_COL_CMP_NOTNULL {
                return true;
            }
            if kind == SIFT_PDIM_DATE_DAY
                && matches!(
                    pr.op,
                    SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN
                )
            {
                if pr.nvals > 0 && !pr.vals.is_null() {
                    let vals = slice::from_raw_parts(pr.vals, pr.nvals as usize);
                    if vals.iter().any(|v| v.isnull || v.overflow) {
                        return false;
                    }
                }
                return true;
            }
            if pr.nvals != 1 || pr.vals.is_null() {
                return false;
            }
            let v0 = &*pr.vals;
            return !v0.isnull && !v0.overflow && trunc_boundary_aligned(kind, pr.op, v0.v.i);
        }

        if pr.nvals > 0 && !pr.vals.is_null() {
            let vals = slice::from_raw_parts(pr.vals, pr.nvals as usize);
            if vals.iter().any(|v| v.isnull || v.overflow) {
                return false;
            }
        }
        match pr.op {
            SIFT_COL_CMP_ISNULL | SIFT_COL_CMP_NOTNULL => true,
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_IN | SIFT_COL_CMP_NOTIN => {
                if kind == SIFT_PDIM_INT64 {
                    true
                } else {
                    !sift_f2_collation_undecided(p)
                }
            }
            SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE => {
                kind == SIFT_PDIM_INT64
            }
            SIFT_COL_CMP_PREFIX
            | SIFT_COL_CMP_CONTAINS
            | SIFT_COL_CMP_NOTCONTAINS
            | SIFT_COL_CMP_SUFFIX => kind == SIFT_PDIM_DICT32 && pr.nvals == 1,
            _ => false,
        }
    }
}

#[inline(always)]
unsafe fn int_dim_pred(ps: *mut CSiftPredSet, p: *const SiftColPred, x: i64) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let pr = &*p;
        match pr.op {
            SIFT_COL_CMP_EQ => x == (*pr.vals).v.i,
            SIFT_COL_CMP_NE => x != (*pr.vals).v.i,
            SIFT_COL_CMP_LT => x < (*pr.vals).v.i,
            SIFT_COL_CMP_LE => x <= (*pr.vals).v.i,
            SIFT_COL_CMP_GT => x > (*pr.vals).v.i,
            SIFT_COL_CMP_GE => x >= (*pr.vals).v.i,
            _ => {
                let found = pred_in_i64_inner(ps, p, x);
                found == (pr.op == SIFT_COL_CMP_IN)
            }
        }
    }
}

/// Fast inline helper for `sift_agg_preagg_dim_passes` so internal callers inline cleanly.
///
/// # Safety
/// `cd`, `grp`, and `p` must be valid; `dicts` and `ps` must be valid when required.
#[inline(always)]
pub(crate) unsafe fn dim_passes_inner(
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
    d: c_int,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if cd.is_null() || grp.is_null() || p.is_null() || d < 0 {
            return false;
        }
        let dim = d as usize;
        let (cdr, gr, pr) = (&*cd, &*grp, &*p);
        let kind = cdr.dim_kind[dim];
        let is_null = if kind == SIFT_PDIM_NULLFLAG {
            gr.keys[dim] == 0
        } else {
            ((gr.dim_null_mask >> dim) & 1) != 0
        };
        if pr.op == SIFT_COL_CMP_ISNULL || pr.op == SIFT_COL_CMP_NOTNULL {
            return is_null == (pr.op == SIFT_COL_CMP_ISNULL);
        }
        if kind == SIFT_PDIM_NULLFLAG {
            return false;
        }
        if is_null {
            return pr.op == SIFT_COL_CMP_NOTIN && pr.nvals == 0;
        }
        if kind == SIFT_PDIM_INT64 || (trunc_stride(kind) != 0 && !trunc_is_date(kind)) {
            return int_dim_pred(ps, p, gr.keys[dim]);
        }
        if trunc_is_date(kind) {
            let key = gr.keys[dim];
            let day = if !ts_finite(key) {
                if key < 0 {
                    i64::from(i32::MIN)
                } else {
                    i64::from(i32::MAX)
                }
            } else {
                pag_floor_div(key, SIFT_DATEBIN_DAY)
            };
            return int_dim_pred(ps, p, day);
        }
        if kind == SIFT_PDIM_MONTH {
            let m = sift_agg_preagg_cell_month(cd, grp, d);
            return sift_agg_preagg_month_pred_verdict(p, m) == ZoneVerdict::ZAll;
        }
        if kind == SIFT_PDIM_DICT32 && !dicts.is_null() {
            let dict = &(*dicts.add(dim)).d;
            let Some((sptr, slen)) = crate::common::dict_lookup_str(dict, gr.keys[dim]) else {
                return false;
            };
            return str_pred_in_inner(ps, p, sptr, slen);
        }
        false
    }
}

/// Evaluates predicate `p` on cube dimension `d` of cell `grp` (`sift_agg_preagg_dim_passes`).
///
/// # Safety
/// `cd`, `grp`, and `p` must be valid; `dicts` and `ps` must be valid when required.
pub(crate) unsafe fn sift_agg_preagg_dim_passes(
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
    d: c_int,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
) -> bool {
    // SAFETY: forwards to `dim_passes_inner`.
    unsafe { dim_passes_inner(cd, dicts, grp, d, p, ps) }
}

unsafe fn pred_dim_exc_ok(
    o: *const CSiftF2GranOffer,
    d: &SiftColDef,
    phys: c_int,
    kind: u8,
    hdr: &mut *const c_void,
    rec: &mut *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let or = &*o;
        if or.gd.is_null() || (d.flags & SIFT_COLD_ASTEXT) == 0 || kind != SIFT_PDIM_DICT32 {
            return false;
        }
        if !def_has_kinds(d) {
            return false;
        }

        sift_f2e_pg_gran_hdr_chunk_no_overflow(
            o,
            phys,
            hdr,
            rec,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn classify_pred(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    p: *const SiftColPred,
    k: usize,
    ps: *mut CSiftPredSet,
    pdim: c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: &mut CSiftPreaggPredBind,
    hdr: &mut *const c_void,
    rec: &mut *mut c_void,
) -> u8 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (or, pr) = (&*o, &*p);
        let phys = or.offer_leaf(pr.col);

        if sift_f2e_pg_bms_is_member(k as c_int, pb.implied) {
            return SIFT_PPRED_IMPLIED;
        }

        let mut exc = false;
        if phys >= 0 {
            if !or.gd.is_null() {
                exc = sift_f2_exc_has(pb.exc.cast(), pb.nexc, or.g, phys);
            } else {
                let ng = crate::abi_readers::desc_ngranules(or.desc.cast());
                for g in 0..ng {
                    if sift_f2_exc_has(pb.exc.cast(), pb.nexc, g, phys) {
                        exc = true;
                        break;
                    }
                }
            }
        }

        if *pb.pred_nf_dim.add(k) >= 0 && !exc {
            return SIFT_PPRED_CELL;
        }
        if pdim >= 0 {
            let d = (*or.schema).cols.add(pr.col as usize);
            let exc_ok = if !exc {
                true
            } else if !cd.is_null() {
                pred_dim_exc_ok(o, &*d, phys, (*cd).dim_kind[pdim as usize], hdr, rec)
            } else {
                false
            };
            if exc_ok {
                let on_dim = if cd.is_null() {
                    true
                } else {
                    sift_agg_preagg_pred_on_dim(d, p, u32::from((*cd).dim_kind[pdim as usize]))
                };
                if on_dim {
                    return SIFT_PPRED_CELL;
                }
            }
        }
        if or.gd.is_null() {
            return SIFT_PPRED_UNRESOLVED;
        }
        if !or.preds.is_null() && or.preds.add(k) == p && (k as c_int) < or.npreds {
            if !or.decided.is_null() {
                if *or.decided.add(k) {
                    return SIFT_PPRED_ZONE;
                }
            }
            if !or.zones.is_null() {
                let zexc = if or.exceptions.is_null() {
                    exc
                } else {
                    *or.exceptions.add(k)
                };
                let z = *or.zones.add(k);
                if !z.is_null() {
                    let nrows = crate::abi_readers::gd_nrows(or.gd.cast());
                    let d = (*or.schema).cols.add(pr.col as usize);
                    if sift_f2_zone_verdict(d, p, z, nrows, zexc, ps.cast()) == ZoneVerdict::ZAll {
                        return SIFT_PPRED_ZONE;
                    }
                }
                return SIFT_PPRED_UNRESOLVED;
            }
        }
        if !*pb.pred_zones_done.add(k) {
            let zs = crate::preagg::dist::sift_agg_preagg_read_zones(o, pcx, phys);

            *pb.pred_zones.add(k) = zs;
            *pb.pred_zones_done.add(k) = true;
        }
        let zs = *pb.pred_zones.add(k);
        if !zs.is_null() {
            let nrows = crate::abi_readers::gd_nrows(or.gd.cast());
            let (d, zg) = (
                (*or.schema).cols.add(pr.col as usize),
                zs.add(or.g as usize),
            );
            if sift_f2_zone_verdict(d, p, zg, nrows, exc, ps.cast()) == ZoneVerdict::ZAll {
                return SIFT_PPRED_ZONE;
            }
        }
        SIFT_PPRED_UNRESOLVED
    }
}

/// Checks whether `p` is a date bound eligible for partial-month splitting on a month dimension
/// (`sift_agg_preagg_pred_partial_month_dim`).
///
/// # Safety
/// `d` and `p` must be valid pointers.
pub unsafe extern "C" fn sift_agg_preagg_pred_partial_month_dim(
    d: *const SiftColDef,
    p: *const SiftColPred,
    kind: u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let kind = kind as u8;
        let Some((dr, pr)) = valid_row_dim_pred(d, p) else {
            return false;
        };
        if dr.store != SIFT_COLS_INT || dr.col_type != SIFT_COLT_DATE || !is_month_dim(kind) {
            return false;
        }
        if def_has_kinds(dr) {
            return false;
        }
        if !matches!(
            pr.op,
            SIFT_COL_CMP_LT | SIFT_COL_CMP_LE | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE
        ) || pr.nvals != 1
            || pr.vals.is_null()
        {
            return false;
        }
        let v0 = &*pr.vals;
        if v0.isnull || v0.overflow {
            return false;
        }
        let vi = v0.v.i;
        (SIFT_PAG_MONTH_DAY_MIN..=SIFT_PAG_MONTH_DAY_MAX).contains(&vi)
    }
}

unsafe fn find_partial_month_dim(
    o: &CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const SiftColPred,
    pb: &CSiftPreaggPredBind,
) -> c_int {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if cd.is_null() || p.is_null() {
            return -1;
        }
        let pr = &*p;
        let phys = o.offer_leaf(pr.col);
        if phys < 0 {
            return -1;
        }
        if !o.gd.is_null() {
            if sift_f2_exc_has(pb.exc.cast(), pb.nexc, o.g, phys) {
                return -1;
            }
        } else {
            let ng = crate::abi_readers::desc_ngranules(o.desc.cast());
            for g in 0..ng {
                if sift_f2_exc_has(pb.exc.cast(), pb.nexc, g, phys) {
                    return -1;
                }
            }
        }
        let (cdr, def) = (&*cd, (*o.schema).cols.add(pr.col as usize));
        for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
            if c_int::from(cdr.dim_leaf[d]) == phys {
                if sift_agg_preagg_pred_partial_month_dim(def, p, u32::from(cdr.dim_kind[d])) {
                    return d as c_int;
                }
            }
        }
        -1
    }
}

/// Classifies all predicates of an offered granule or whole part (`sift_agg_preagg_preds_pass_or_partial`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_preds_pass_or_partial`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_preds_pass_or_partial(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    preds: *const SiftColPred,
    npred: c_int,
    psets: *mut CSiftPredSet,
    pred_dim: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CSiftPreaggPredBind,
    allow_partial: bool,
    month_dim_out: *mut c_int,
    date_leaf_out: *mut c_int,
) -> u32 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        sift_pg_base::guard::write_opt(month_dim_out, -1);
        sift_pg_base::guard::write_opt(date_leaf_out, -1);
        if o.is_null() || pb.is_null() {
            return SIFT_PPASS_NONE;
        }
        let or = &*o;
        if npred == 0 || or.rows_pass {
            return SIFT_PPASS_FULL;
        }
        let pbr = &mut *pb;
        if pbr.pred_class.is_null() {
            pbr.pred_class = host_alloc_in(pcx, npred.max(1) as usize, 1, true).cast::<u8>();
            if pbr.pred_class.is_null() {
                return SIFT_PPASS_NONE;
            }
        }

        let mut hdr = ptr::null();
        let mut rec = ptr::null_mut();
        let mut res = SIFT_PPASS_FULL;
        let mut mdim = -1i32;
        let mut dleaf = -1i32;

        for k in 0..npred.max(0) as usize {
            let pk = preds.add(k);
            let psk = if psets.is_null() {
                ptr::null_mut()
            } else {
                psets.add(k)
            };
            let pdim = if pred_dim.is_null() {
                -1
            } else {
                *pred_dim.add(k)
            };
            let cls = classify_pred(o, pcx, pk, k, psk, pdim, cd, pbr, &mut hdr, &mut rec);
            *pbr.pred_class.add(k) = cls;
            if cls == SIFT_PPRED_UNRESOLVED {
                let d = if allow_partial {
                    find_partial_month_dim(or, cd, pk, pbr)
                } else {
                    -1
                };
                let pcol = (*pk).col;
                if d < 0 || (dleaf >= 0 && dleaf != pcol) {
                    res = SIFT_PPASS_NONE;
                    break;
                }
                mdim = d;
                dleaf = pcol;
                res = SIFT_PPASS_PARTIAL_MONTH;
            }
        }
        if !rec.is_null() {
            host_free_ptr(rec);
        }
        if res == SIFT_PPASS_PARTIAL_MONTH {
            sift_pg_base::guard::write_opt(month_dim_out, mdim);
            sift_pg_base::guard::write_opt(date_leaf_out, dleaf);
        }
        res
    }
}

/// Checks whether every predicate passes directly (`sift_agg_preagg_preds_pass_dims`).
///
/// # Safety
/// Delegates to `sift_agg_preagg_preds_pass_or_partial`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_preds_pass_dims(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    preds: *const SiftColPred,
    npred: c_int,
    psets: *mut CSiftPredSet,
    pred_dim: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CSiftPreaggPredBind,
) -> bool {
    // SAFETY: delegates to `sift_agg_preagg_preds_pass_or_partial`.
    unsafe {
        sift_agg_preagg_preds_pass_or_partial(
            o,
            pcx,
            preds,
            npred,
            psets,
            pred_dim,
            cd,
            pb,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
        ) == SIFT_PPASS_FULL
    }
}

/// Checks whether any unresolved predicate can never be zone-proven `Z_ALL` in any granule of the part
/// (`sift_agg_preagg_preds_unusable_in_part_ex`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_preds_unusable_in_part_ex`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_preds_unusable_in_part_ex(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    preds: *const SiftColPred,
    npred: c_int,
    psets: *mut CSiftPredSet,
    pred_dim: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CSiftPreaggPredBind,
    allow_partial: bool,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if o.is_null() || pb.is_null() || npred == 0 {
            return false;
        }
        let (or, pbr) = (&*o, &mut *pb);
        if or.gd.is_null() || !or.phys.is_null() || or.rows_pass || pbr.pred_class.is_null() {
            return false;
        }

        let mut dir: *const c_void = ptr::null();
        let mut hdr: *const c_void = ptr::null();
        let mut rec = ptr::null_mut();
        let mut unusable = false;
        let ng = crate::abi_readers::desc_ngranules(or.desc.cast());

        for k in 0..npred.max(0) as usize {
            let p = preds.add(k);
            let pcol = (*p).col;
            let phys = or.offer_leaf(pcol);
            let psk = if psets.is_null() {
                ptr::null_mut()
            } else {
                psets.add(k)
            };
            let zones_done = if pbr.pred_zones_done.is_null() {
                false
            } else {
                *pbr.pred_zones_done.add(k)
            };
            let cls = if zones_done {
                *pbr.pred_class.add(k)
            } else {
                let pdim = if pred_dim.is_null() {
                    -1
                } else {
                    *pred_dim.add(k)
                };
                classify_pred(o, pcx, p, k, psk, pdim, cd, pbr, &mut hdr, &mut rec)
            };
            if cls != SIFT_PPRED_UNRESOLVED {
                continue;
            }
            if allow_partial {
                if find_partial_month_dim(or, cd, p, pbr) >= 0 {
                    continue;
                }
            }
            if !pbr.pred_zones.is_null() && !pbr.pred_zones_done.is_null() {
                let (cur_z, cur_done) = (*pbr.pred_zones.add(k), *pbr.pred_zones_done.add(k));
                if cur_z.is_null() && !cur_done {
                    let zs = crate::preagg::dist::sift_agg_preagg_read_zones(o, pcx, phys);

                    *pbr.pred_zones.add(k) = zs;
                    *pbr.pred_zones_done.add(k) = true;
                }
            }
            let kz = if pbr.pred_zones.is_null() {
                ptr::null()
            } else {
                *pbr.pred_zones.add(k)
            };
            if kz.is_null() {
                unusable = true;
                break;
            }
            let mut any_all = false;
            let mut any_maybe = false;
            let def = (*or.schema).cols.add(pcol as usize);
            for g in 0..ng {
                let nrows = sift_f2e_pg_part_gran_nrows(
                    or.rel,
                    or.part.cast(),
                    &mut dir,
                    g,
                    SiftErrBuf::uninit_header().as_mut_ptr(),
                );
                let exc = if phys >= 0 {
                    sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, g, phys)
                } else {
                    false
                };
                let zg = kz.add(g as usize);
                let v = sift_f2_zone_verdict(def, p, zg, nrows, exc, psk.cast());
                if v == ZoneVerdict::ZAll {
                    any_all = true;
                    break;
                }
                if v == ZoneVerdict::ZMaybe {
                    any_maybe = true;
                }
            }
            if !any_all && any_maybe {
                unusable = true;
                break;
            }
        }
        if !rec.is_null() {
            host_free_ptr(rec);
        }
        unusable
    }
}

/// Wrapper for `sift_agg_preagg_preds_unusable_in_part_ex(..., allow_partial = false)`
/// (`sift_agg_preagg_preds_unusable_in_part`).
///
/// # Safety
/// Delegates to `sift_agg_preagg_preds_unusable_in_part_ex`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_preds_unusable_in_part(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    preds: *const SiftColPred,
    npred: c_int,
    psets: *mut CSiftPredSet,
    pred_dim: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CSiftPreaggPredBind,
) -> bool {
    // SAFETY: delegates to `sift_agg_preagg_preds_unusable_in_part_ex`.
    unsafe {
        sift_agg_preagg_preds_unusable_in_part_ex(
            o, pcx, preds, npred, psets, pred_dim, cd, pb, false,
        )
    }
}

pub(crate) struct CellRanges {
    bounds: [(usize, i64, u64); SIFT_PREAGG_MAX_DIMS],
    count: usize,
    mask: u16,
    pub(crate) remaining: c_int,
}

impl CellRanges {
    pub(crate) unsafe fn bind(
        cd: &CSiftPreaggCubeDesc,
        preds: *const SiftColPred,
        dims: &[c_int],
    ) -> Option<Self> {
        let mut ranges = Self {
            bounds: [(0, 0, 0); SIFT_PREAGG_MAX_DIMS],
            count: 0,
            mask: 0,
            remaining: 0,
        };
        let mut bounds = [(i64::MIN, i64::MAX); SIFT_PREAGG_MAX_DIMS];
        for (k, &d) in dims.iter().enumerate().rev() {
            if d < 0 {
                continue;
            }
            let dim = d as usize;
            // SAFETY: each bound dimension corresponds to a validated predicate.
            let pred = unsafe { &*preds.add(k) };
            let kind = cd.dim_kind[dim];
            if !(kind == SIFT_PDIM_INT64 || (trunc_stride(kind) != 0 && !trunc_is_date(kind)))
                || !matches!(
                    pred.op,
                    SIFT_COL_CMP_EQ
                        | SIFT_COL_CMP_LE
                        | SIFT_COL_CMP_GE
                        | SIFT_COL_CMP_GT
                        | SIFT_COL_CMP_LT
                )
            {
                ranges.remaining = (k + 1) as c_int;
                break;
            }
            // SAFETY: scalar comparisons have one non-null integer constant.
            let v = unsafe { (*pred.vals).v.i };
            let (lo, hi) = &mut bounds[dim];
            match pred.op {
                SIFT_COL_CMP_EQ => {
                    *lo = (*lo).max(v);
                    *hi = (*hi).min(v);
                }
                SIFT_COL_CMP_LE => *hi = (*hi).min(v),
                SIFT_COL_CMP_GE => *lo = (*lo).max(v),
                SIFT_COL_CMP_GT if v < i64::MAX => *lo = (*lo).max(v + 1),
                SIFT_COL_CMP_LT if v > i64::MIN => *hi = (*hi).min(v - 1),
                _ => (*lo, *hi) = (1, 0),
            }
            ranges.mask |= 1 << dim;
        }
        let mut mask = ranges.mask;
        while mask != 0 {
            let dim = mask.trailing_zeros() as usize;
            let (lo, hi) = bounds[dim];
            if lo > hi {
                return None;
            }
            ranges.bounds[ranges.count] = (dim, lo, hi.wrapping_sub(lo) as u64);
            ranges.count += 1;
            mask &= mask - 1;
        }
        Some(ranges)
    }

    #[inline]
    pub(crate) fn passes(&self, group: &CSiftPreaggGroupHdr) -> bool {
        self.mask & group.dim_null_mask == 0
            && self.bounds[..self.count]
                .iter()
                .all(|&(d, lo, width)| group.keys[d].wrapping_sub(lo) as u64 <= width)
    }
}

/// Fast inline helper for `sift_agg_preagg_cell_preds_pass`.
///
/// # Safety
/// `o`, `preds`, `cd`, `dicts`, `grp`, `pred_dim` must be valid; `psets` may be null.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cell_preds_pass_inner(
    o: *const CSiftF2GranOffer,
    preds: *const SiftColPred,
    npred: c_int,
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
    pred_dim: *const c_int,
    psets: *mut CSiftPredSet,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !o.is_null() {
            if (*o).rows_pass {
                return true;
            }
        }
        for (k, &d) in sift_pg_base::guard::opt_slice(pred_dim, npred.max(0) as usize)
            .iter()
            .enumerate()
        {
            if d >= 0 {
                let ps = if psets.is_null() {
                    ptr::null_mut()
                } else {
                    psets.add(k)
                };
                if !dim_passes_inner(cd, dicts, grp, d, preds.add(k), ps) {
                    return false;
                }
            }
        }
        true
    }
}
