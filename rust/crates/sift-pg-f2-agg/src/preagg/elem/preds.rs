use super::*;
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
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, ZoneVerdict, sift_f2_zone_verdict,
};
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
pub(crate) unsafe fn sift_agg_preagg_pred_on_dim(
    d: *const SiftColDef,
    p: *const SiftColPred,
    kind: u32,
) -> bool {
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
                    let vals = sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize);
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
            let vals = sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize);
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
    unsafe {
        let pr = &*p;
        match pr.op {
            SIFT_COL_CMP_EQ | SIFT_COL_CMP_NE | SIFT_COL_CMP_LT | SIFT_COL_CMP_LE
            | SIFT_COL_CMP_GT | SIFT_COL_CMP_GE => {
                let val0 = &*pr.vals;
                let c = val0.v.i;
                match pr.op {
                    SIFT_COL_CMP_EQ => x == c,
                    SIFT_COL_CMP_NE => x != c,
                    SIFT_COL_CMP_LT => x < c,
                    SIFT_COL_CMP_LE => x <= c,
                    SIFT_COL_CMP_GT => x > c,
                    _ => x >= c,
                }
            }
            _ => {
                let found = pred_in_i64_inner(ps, p, x);
                found == (pr.op == SIFT_COL_CMP_IN)
            }
        }
    }
}
#[inline(always)]
pub(crate) unsafe fn dim_passes_inner(
    cd: *const CSiftPreaggCubeDesc,
    dicts: *const CSiftKeyDict,
    grp: *const CSiftPreaggGroupHdr,
    d: c_int,
    p: *const SiftColPred,
    ps: *mut CSiftPredSet,
) -> bool {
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
            let m = sift_agg_preagg_cell_month(&*cd, &*grp, d);
            return sift_agg_preagg_month_pred_verdict(p, m) == ZoneVerdict::ZAll;
        }
        if kind == SIFT_PDIM_DICT32 && !dicts.is_null() {
            let dict = &opt_slice(dicts, dim + 1)[dim].d;
            let Some((sptr, slen)) = crate::common::dict_lookup_str(dict, gr.keys[dim]) else {
                return false;
            };
            return str_pred_in_inner(ps, p, sptr, slen);
        }
        false
    }
}
pub(crate) use self::dim_passes_inner as sift_agg_preagg_dim_passes;
unsafe fn pred_dim_exc_ok(
    o: *const CSiftF2GranOffer,
    d: &SiftColDef,
    phys: c_int,
    kind: u8,
    hdr: &mut *const c_void,
    rec: &mut *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let or = &*o;
        if or.gd.is_null() || (d.flags & SIFT_COLD_ASTEXT) == 0 || kind != SIFT_PDIM_DICT32 {
            return Ok(false);
        }
        if !def_has_kinds(d) {
            return Ok(false);
        }
        sift_f2e_pg_gran_hdr_chunk_no_overflow(o, phys, hdr, rec)
    }
}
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
) -> Result<u8, SiftError> {
    unsafe {
        let (or, pr) = (&*o, &*p);
        let phys = or.offer_leaf(pr.col);
        if sift_f2e_pg_bms_is_member(k as i32, pb.implied) {
            return Ok(SIFT_PPRED_IMPLIED);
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
        if opt_slice(pb.pred_nf_dim, k + 1)[k] >= 0 && !exc {
            return Ok(SIFT_PPRED_CELL);
        }
        let schema = &*or.schema;
        if pdim >= 0 {
            let d = schema.cols.add(pr.col as usize);
            let cd_ref = cd.as_ref();
            let exc_ok = if !exc {
                true
            } else if let Some(cdr) = cd_ref {
                pred_dim_exc_ok(o, &*d, phys, cdr.dim_kind[pdim as usize], hdr, rec)?
            } else {
                false
            };
            if exc_ok {
                let on_dim = match cd_ref {
                    None => true,
                    Some(cdr) => {
                        sift_agg_preagg_pred_on_dim(d, p, u32::from(cdr.dim_kind[pdim as usize]))
                    }
                };
                if on_dim {
                    return Ok(SIFT_PPRED_CELL);
                }
            }
        }
        let offer = crate::views::OfferView::from_ref(or);
        let Some(gd) = offer.gd() else {
            return Ok(SIFT_PPRED_UNRESOLVED);
        };
        if !offer.preds().is_empty() && ptr::eq(or.preds.add(k), p) && k < offer.preds().len() {
            if offer.decided().get(k).copied().unwrap_or(false) {
                return Ok(SIFT_PPRED_ZONE);
            }
            if let Some(&z) = offer.zones().get(k) {
                let zexc = offer.exceptions().get(k).copied().unwrap_or(exc);
                if !z.is_null() {
                    let nrows = u32::from(gd.nrows);
                    let d = schema.cols.add(pr.col as usize);
                    if sift_f2_zone_verdict(d, p, z, nrows, zexc, ps.cast()) == ZoneVerdict::ZAll {
                        return Ok(SIFT_PPRED_ZONE);
                    }
                }
                return Ok(SIFT_PPRED_UNRESOLVED);
            }
        }
        let zones_done = opt_slice_mut(pb.pred_zones_done, k + 1);
        let pred_zones = opt_slice_mut(pb.pred_zones, k + 1);
        if !zones_done[k] {
            let zs = crate::preagg::dist::sift_agg_preagg_read_zones(o, pcx, phys);
            pred_zones[k] = zs;
            zones_done[k] = true;
        }
        let zs = pred_zones[k];
        if !zs.is_null() {
            let nrows = crate::abi_readers::gd_nrows(or.gd.cast());
            let (d, zg) = (schema.cols.add(pr.col as usize), zs.add(or.g as usize));
            if sift_f2_zone_verdict(d, p, zg, nrows, exc, ps.cast()) == ZoneVerdict::ZAll {
                return Ok(SIFT_PPRED_ZONE);
            }
        }
        Ok(SIFT_PPRED_UNRESOLVED)
    }
}
pub unsafe fn sift_agg_preagg_pred_partial_month_dim(
    d: *const SiftColDef,
    p: *const SiftColPred,
    kind: u32,
) -> bool {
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
        let (cdr, schema) = (&*cd, &*o.schema);
        let def = schema.cols.add(pr.col as usize);
        for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
            if c_int::from(cdr.dim_leaf[d]) == phys {
                if sift_agg_preagg_pred_partial_month_dim(def, p, u32::from(cdr.dim_kind[d])) {
                    return d as i32;
                }
            }
        }
        -1
    }
}
pub unsafe fn sift_agg_preagg_preds_pass_or_partial(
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
) -> Result<u32, SiftError> {
    unsafe {
        sift_pg_base::guard::write_opt(month_dim_out, -1);
        sift_pg_base::guard::write_opt(date_leaf_out, -1);
        if o.is_null() || pb.is_null() {
            return Ok(SIFT_PPASS_NONE);
        }
        let or = &*o;
        if npred == 0 || or.rows_pass {
            return Ok(SIFT_PPASS_FULL);
        }
        let pbr = &mut *pb;
        let np = npred.max(0) as usize;
        if pbr.pred_class.is_null() {
            pbr.pred_class = host_alloc_in(pcx, np.max(1), 1, true);
            if pbr.pred_class.is_null() {
                return Ok(SIFT_PPASS_NONE);
            }
        }
        let (mut hdr, mut rec) = (ptr::null(), ptr::null_mut());
        let mut res = SIFT_PPASS_FULL;
        let (mut mdim, mut dleaf) = (-1i32, -1i32);
        let pred_dim_sl = opt_slice(pred_dim, np);
        for k in 0..np {
            let pk = preds.add(k);
            let psk = if psets.is_null() {
                ptr::null_mut()
            } else {
                psets.add(k)
            };
            let pdim = pred_dim_sl.get(k).copied().unwrap_or(-1);
            let cls = classify_pred(o, pcx, pk, k, psk, pdim, cd, pbr, &mut hdr, &mut rec)?;
            opt_slice_mut(pbr.pred_class, np)[k] = cls;
            if cls == SIFT_PPRED_UNRESOLVED {
                let d = if allow_partial {
                    find_partial_month_dim(or, cd, pk, pbr)
                } else {
                    -1
                };
                let pk_ref = &*pk;
                let pcol = pk_ref.col;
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
        Ok(res)
    }
}
pub unsafe fn sift_agg_preagg_preds_pass_dims(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    preds: *const SiftColPred,
    npred: c_int,
    psets: *mut CSiftPredSet,
    pred_dim: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CSiftPreaggPredBind,
) -> Result<bool, SiftError> {
    unsafe {
        Ok(sift_agg_preagg_preds_pass_or_partial(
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
        )? == SIFT_PPASS_FULL)
    }
}
pub unsafe fn sift_agg_preagg_preds_unusable_in_part_ex(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    preds: *const SiftColPred,
    npred: c_int,
    psets: *mut CSiftPredSet,
    pred_dim: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CSiftPreaggPredBind,
    allow_partial: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if o.is_null() || pb.is_null() || npred == 0 {
            return Ok(false);
        }
        let (or, pbr) = (&*o, &mut *pb);
        if or.gd.is_null() || !or.phys.is_null() || or.rows_pass || pbr.pred_class.is_null() {
            return Ok(false);
        }
        let mut dir: *const c_void = ptr::null();
        let mut hdr: *const c_void = ptr::null();
        let (mut rec, mut unusable) = (ptr::null_mut(), false);
        let ng = crate::abi_readers::desc_ngranules(or.desc.cast());
        let np = npred.max(0) as usize;
        let pred_dim_sl = opt_slice(pred_dim, np);
        let schema = &*or.schema;
        for k in 0..np {
            let p = preds.add(k);
            let p_ref = &*p;
            let pcol = p_ref.col;
            let phys = or.offer_leaf(pcol);
            let psk = if psets.is_null() {
                ptr::null_mut()
            } else {
                psets.add(k)
            };
            let zones_done = opt_slice(pbr.pred_zones_done, np)
                .get(k)
                .copied()
                .unwrap_or(false);
            let cls = if zones_done {
                opt_slice(pbr.pred_class, np)[k]
            } else {
                let pdim = pred_dim_sl.get(k).copied().unwrap_or(-1);
                classify_pred(o, pcx, p, k, psk, pdim, cd, pbr, &mut hdr, &mut rec)?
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
                let cur_z = opt_slice(pbr.pred_zones, np)[k];
                let cur_done = opt_slice(pbr.pred_zones_done, np)[k];
                if cur_z.is_null() && !cur_done {
                    let zs = crate::preagg::dist::sift_agg_preagg_read_zones(o, pcx, phys);
                    opt_slice_mut(pbr.pred_zones, np)[k] = zs;
                    opt_slice_mut(pbr.pred_zones_done, np)[k] = true;
                }
            }
            let kz = opt_slice(pbr.pred_zones, np)
                .get(k)
                .copied()
                .unwrap_or(ptr::null());
            if kz.is_null() {
                unusable = true;
                break;
            }
            let (mut any_all, mut any_maybe) = (false, false);
            let def = schema.cols.add(pcol as usize);
            for g in 0..ng {
                let nrows = sift_f2e_pg_part_gran_nrows(or.rel, or.part.cast(), &mut dir, g);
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
        Ok(unusable)
    }
}
pub unsafe fn sift_agg_preagg_preds_unusable_in_part(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    preds: *const SiftColPred,
    npred: c_int,
    psets: *mut CSiftPredSet,
    pred_dim: *const c_int,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CSiftPreaggPredBind,
) -> Result<bool, SiftError> {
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
        let preds_sl = unsafe { opt_slice(preds, dims.len()) };
        for (k, &d) in dims.iter().enumerate().rev() {
            if d < 0 {
                continue;
            }
            let dim = d as usize;
            let pred = &preds_sl[k];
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
                ranges.remaining = (k + 1) as i32;
                break;
            }
            let val0 = unsafe { &*pred.vals };
            let v = unsafe { val0.v.i };
            let (mut lo, mut hi) = bounds[dim];
            match pred.op {
                SIFT_COL_CMP_EQ => {
                    lo = lo.max(v);
                    hi = hi.min(v);
                }
                SIFT_COL_CMP_LE => hi = hi.min(v),
                SIFT_COL_CMP_GE => lo = lo.max(v),
                SIFT_COL_CMP_GT if v < i64::MAX => lo = lo.max(v + 1),
                SIFT_COL_CMP_LT if v > i64::MIN => hi = hi.min(v - 1),
                _ => (lo, hi) = (1, 0),
            }
            bounds[dim] = (lo, hi);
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
#[inline(always)]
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
    unsafe {
        if let Some(or) = o.as_ref() {
            if or.rows_pass {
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
