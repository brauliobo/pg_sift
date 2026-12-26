//! Direct Rust cutover for `src/col/f2/agg/map_preagg_dim.c`
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::map_preagg::{fold_cover, kmap}`.

pub(crate) mod init;
pub(crate) mod jexpr;
pub(crate) use init::*;
pub use jexpr::sift_rs_map_dim_open_rcol_expr;

use core::ffi::c_int;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::map_preagg::fold_cover::{
    dim_add_req_leaf, ldim_hash_probe, select_best_int_in_pred,
};
use sift_f2_agg::map_preagg::kmap::{i64_zone_slice, in_zone_bounds};
use sift_f2_agg::preagg::core_bind::{SIFT_COLT_INT2, SIFT_COLT_INT8};
use sift_f2_agg::preagg_pred::SIFT_COLOP_IN;
use sift_vec::VEC_LEN;

use crate::agg2_planner_ffi::star_abi::CSiftStarDim;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::map_abi::{
    CMapBind, CMapDimBind, CMapDimCtx, CMapPreagg, CMapReqBind, CMapStoredPartCache, MAP_REQ_CAP,
};
use crate::f2e_f2agg_ffi::map_fold_ffi::sift_agg_map_cell_passes;
use crate::f2e_f2agg_ffi::preagg_cells::CSiftPreaggMeasure;
use crate::f2e_f2agg_ffi::preagg_dist::bind::{
    sift_agg_preagg_cal_value, sift_agg_preagg_find_cal_dim,
};
use crate::f2e_f2agg_ffi::preagg_dist::{
    sift_agg_preagg_find_dim_kind, sift_agg_preagg_zone_const_col_ok,
};
use crate::f2e_f2agg_ffi::preagg_elem::dicts::{
    sift_agg_preagg_find_dim, sift_agg_preagg_find_meas,
};
use crate::f2e_f2agg_ffi::preagg_elem::range::sift_agg_preagg_cell_range_matches;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGran;
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::f2e_f2agg_ffi::preagg_soa::sift_agg_preagg_tighten_bound;
use crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_tail_ffi::sift_agg_rdim_shift_interval;
use crate::r3_aex_ffi::unnest_leaf_ffi::{sift_agg_month_unit_stride, sift_agg_shift_date};
use crate::r3_f2as_ffi::{err_failed, finish_out};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
use sift_abi::pg::DATEOID;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::agg::consts::SIFT_DATEBIN_MONTH;

#[inline]
const fn pag_bins_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if cd.bin_meas != 0 { 24 } else { 0 }
}

#[inline]
const fn pag_enum_size(cd: &CSiftPreaggCubeDesc) -> usize {
    let a = if (cd.flags & (1 << 4)) != 0 { 48 } else { 0 };
    let b = if (cd.flags & (1 << 5)) != 0 { 16 } else { 0 };
    a + b
}

#[inline]
const fn pag_fact_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if (cd.flags & (1 << 3)) != 0 {
        8 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd) + pag_enum_size(cd)
    } else {
        0
    }
}

#[inline]
const fn pag_cell_ndist(cd: &CSiftPreaggCubeDesc) -> usize {
    (cd.ndistinct as usize) * if cd.bin_meas != 0 { 6 } else { 1 }
}

#[inline]
const fn pag_cell_size(cd: &CSiftPreaggCubeDesc) -> usize {
    144 + (cd.nmeasures as usize) * 48
        + pag_bins_size(cd)
        + pag_fact_size(cd)
        + pag_cell_ndist(cd) * 8
        + (cd.nsketches as usize) * 8
}

#[inline]
const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (sift_f2_part::SIFT_ZONE_NONE | sift_f2_part::SIFT_ZONE_FLOAT)) == 0
}

unsafe fn ldim_lookup_impl(d: &CSiftStarDim, key: i64) -> u32 {
    if d.nrows == 0 {
        return 0;
    }
    if d.dense {
        // SAFETY: `d` is a valid dense `SiftStarDim`.
        return unsafe { crate::f2e_f2agg_ffi::star_dense_row(d, key) };
    }
    let ht_cap = d.ht_cap as usize;
    let nkeys = d.shape.nkeys.max(0) as usize;
    // SAFETY: `d.head` covers `ht_cap`, and `d.null[k]` / `d.col[k]` cover `d.nrows`.
    let head = unsafe { opt_slice(d.head, ht_cap) };
    ldim_hash_probe(nkeys, ht_cap, head, key, |r0, k, kval| {
        // SAFETY: `r0 < d.nrows` and `k < nkeys`.
        unsafe {
            let is_null = *d.null[k].add(r0 as usize) != 0;
            !is_null && *d.col[k].add(r0 as usize) == kval as u64
        }
    })
}

/// Pure Rust equivalent of `sift_agg_map_bind_notnull`.
///
/// # Safety
/// Pointers must be valid.
pub(crate) unsafe fn sift_agg_map_bind_notnull(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CMapBind,
) -> bool {
    if m.is_null() || o.is_null() || cd.is_null() || pb.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &*m;
        let pbr = &mut *pb;
        pbr.nn_dim = -1;
        pbr.nn_meas = -1;
        if mr.nn_col >= 0 {
            let raw = (*(*mr.spec).ext).elem.col_leaf[mr.nn_col as usize];
            let leaf = (*o).offer_leaf(raw);
            pbr.nn_dim = sift_agg_preagg_find_dim(cd, leaf);
            pbr.nn_meas = sift_agg_preagg_find_meas(cd, leaf);
            return pbr.nn_dim >= 0 || pbr.nn_meas >= 0;
        }
        true
    }
}

/// Pure Rust equivalent of `sift_agg_map_cell_notnull`.
///
/// # Safety
/// Pointers must be valid.
pub(crate) unsafe fn sift_agg_map_cell_notnull(
    pb: *const CMapBind,
    _cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) -> bool {
    if pb.is_null() || grp.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let pbr = &*pb;
        if pbr.nn_dim >= 0 {
            return (((*grp).dim_null_mask >> (pbr.nn_dim as u32)) & 1) == 0;
        }
        if pbr.nn_meas < 0 {
            return true;
        }
        let pm = grp
            .cast::<u8>()
            .add(144 + (pbr.nn_meas as usize) * 48)
            .cast::<CSiftPreaggMeasure>();
        (*pm).count_nonnull != 0
    }
}

/// Pure Rust equivalent of `sift_agg_map_budget_note_reject`.
///
/// # Safety
/// `ce` may be null or a valid `MapStoredPartCache *`.
pub(crate) unsafe fn sift_agg_map_budget_note_reject(
    ce: *mut CMapStoredPartCache,
    part_nbytes: u64,
    wlen: u64,
    work: f64,
    bound_mask: u16,
    all_blocks: bool,
    has_dist: bool,
) {
    if ce.is_null() || wlen == 0 || work <= 0.0 {
        return;
    }
    // SAFETY: `ce` checked non-null.
    unsafe {
        let c = &mut *ce;
        c.has_budget_rej = true;
        c.rej_part_nbytes = part_nbytes;
        c.rej_wlen = wlen;
        c.rej_work = work;
        c.rej_bound_mask = bound_mask;
        c.rej_all_blocks = all_blocks;
        c.rej_has_dist = has_dist;
    }
}

/// Pure Rust equivalent of `sift_agg_map_in_zone_bounds`.
///
/// # Safety
/// `p`, `z`, `lo_out`, `hi_out` must be valid.
pub(crate) unsafe fn sift_agg_map_in_zone_bounds(
    p: *const SiftColPred,
    z: *const SiftZone,
    lo_out: *mut i64,
    hi_out: *mut i64,
) -> bool {
    let mut ok = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if p.is_null() || z.is_null() {
            return Ok(());
        }
        // SAFETY: `p` and `z` checked non-null; `p.vals` covers `p.nvals`.
        unsafe {
            let pr = &*p;
            if pr.op != SIFT_COLOP_IN {
                return Ok(());
            }
            let nv = pr.nvals.max(0) as usize;
            let vals: Vec<i64> = opt_slice(pr.vals, nv).iter().map(|v| v.v.i).collect();
            let (lo, hi) = in_zone_bounds(&vals, (*z).min_bits as i64, (*z).max_bits as i64);
            if !lo_out.is_null() {
                *lo_out = lo;
            }
            if !hi_out.is_null() {
                *hi_out = hi;
            }
            ok = true;
        }
        Ok(())
    });
    ok
}

/// Pure Rust equivalent of `sift_agg_map_mem_exact_keys`.
///
/// # Safety
/// `m` and `n_out` must be valid.
pub(crate) unsafe fn sift_agg_map_mem_exact_keys(
    m: *const CMapPreagg,
    n_out: *mut u32,
) -> *const i64 {
    if m.is_null() {
        if !n_out.is_null() {
            // SAFETY: `n_out` checked non-null.
            unsafe { *n_out = 0 };
        }
        return ptr::null();
    }
    // SAFETY: `m` checked non-null.
    unsafe {
        let mr = &*m;
        if mr.dim_ctx.ldim >= 0 {
            let ldim = (*(*mr.u).pipe).dim[mr.dim_ctx.ldim as usize].cast::<CSiftStarDim>();
            if !ldim.is_null() && !(*ldim).exact.is_null() && (*ldim).nexact > 0 {
                if !n_out.is_null() {
                    *n_out = (*ldim).nexact;
                }
                return (*ldim).exact;
            }
        }
        if !mr.dim_ctx.mem_in_vals.is_null() && mr.dim_ctx.mem_in_nvals > 0 {
            if !n_out.is_null() {
                *n_out = mr.dim_ctx.mem_in_nvals;
            }
            return mr.dim_ctx.mem_in_vals;
        }
        if !n_out.is_null() {
            *n_out = 0;
        }
        ptr::null()
    }
}

/// Pure Rust equivalent of `sift_agg_map_i64_zone_slice`.
///
/// # Safety
/// `vals` covers `nvals`; out pointers are writable when non-null.
pub(crate) unsafe fn sift_agg_map_i64_zone_slice(
    vals: *const i64,
    nvals: u32,
    zlo: i64,
    zhi: i64,
    first_out: *mut u32,
    count_out: *mut u32,
) -> bool {
    // SAFETY: `vals` covers `nvals`.
    let (first, cnt) = i64_zone_slice(unsafe { opt_slice(vals, nvals as usize) }, zlo, zhi);
    // SAFETY: out pointers checked non-null.
    unsafe {
        if !first_out.is_null() {
            *first_out = first;
        }
        if !count_out.is_null() {
            *count_out = cnt;
        }
    }
    cnt > 0
}

/// Pure Rust equivalent of `sift_agg_map_apply_exact_spans`.
///
/// # Safety
/// `spec`, `vals` (`nvals`), and optional `z` must be valid.
pub(crate) unsafe fn sift_agg_map_apply_exact_spans(
    spec: *mut CSiftPreaggReadSpec,
    d: c_int,
    vals: *const i64,
    nvals: u32,
    z: *const SiftZone,
) {
    if spec.is_null() || vals.is_null() || nvals == 0 {
        return;
    }
    let mut first = 0u32;
    let mut cnt = nvals;
    // SAFETY: `z`, `vals`, `spec` match caller's bounds.
    unsafe {
        if !z.is_null()
            && !sift_agg_map_i64_zone_slice(
                vals,
                nvals,
                (*z).min_bits as i64,
                (*z).max_bits as i64,
                &mut first,
                &mut cnt,
            )
        {
            sift_agg_preagg_tighten_bound(spec, d, false, true, true, 1, true, 0);
            return;
        }
        let lo = *vals.add(first as usize);
        let hi = *vals.add((first + cnt - 1) as usize);
        sift_agg_preagg_tighten_bound(spec, d, false, true, true, lo, true, hi);
        let db = &mut (*spec).dim_bound[d as usize];
        if cnt > 1 && (cnt as usize) <= VEC_LEN && db.nspans == 0 {
            db.nspans = cnt as u16;
            db.span_lo = vals.add(first as usize);
            db.span_hi = vals.add(first as usize);
        }
    }
}

/// Pure Rust equivalent of `sift_agg_map_dim_part_init`.
///
/// # Safety
/// `m` and `db` must be valid.
pub(crate) unsafe fn sift_agg_map_dim_part_init(m: *const CMapPreagg, db: *mut CMapDimBind) {
    if m.is_null() || db.is_null() {
        return;
    }
    // SAFETY: allocates in CurrentMemoryContext via `host_alloc_in` (no longjmp).
    unsafe {
        let n = (*m).dim_ctx.nreq.max(1) as usize;
        (*db).req_zones =
            host_alloc_in(ptr::null_mut::<HostMemCtx>(), n * 8, 8, true).cast::<*const SiftZone>();
        (*db).req_zones_done =
            host_alloc_in(ptr::null_mut::<HostMemCtx>(), n, 1, true).cast::<bool>();
    }
}

/// Adds `raw_leaf` to `dc.req[]`, deduplicating.
///
/// # Safety
/// `dc` must be a valid mutable `CMapDimCtx`.
pub(crate) unsafe fn map_add_req_leaf_rs(
    dc: *mut CMapDimCtx,
    raw_leaf: c_int,
    is_str: bool,
    month_inv: bool,
) -> c_int {
    if dc.is_null() {
        return -1;
    }
    // SAFETY: `dc` checked non-null.
    unsafe {
        let dcr = &mut *dc;
        let mut rls = [0i32; MAP_REQ_CAP];
        let mut strs = [false; MAP_REQ_CAP];
        let mut minvs = [false; MAP_REQ_CAP];
        let mut n = dcr.nreq.max(0) as usize;
        for i in 0..n.min(MAP_REQ_CAP) {
            rls[i] = dcr.req[i].raw_leaf;
            strs[i] = dcr.req[i].is_str;
            minvs[i] = dcr.req[i].month_inv;
        }
        let idx = dim_add_req_leaf(
            &mut rls, &mut strs, &mut minvs, &mut n, raw_leaf, is_str, month_inv,
        );
        if idx >= 0 {
            dcr.nreq = n as c_int;
            for i in 0..n.min(MAP_REQ_CAP) {
                dcr.req[i].raw_leaf = rls[i];
                dcr.req[i].is_str = strs[i];
                dcr.req[i].month_inv = minvs[i];
            }
        }
        idx
    }
}

/// Selects the most selective integer `IN` predicate for `map_dim_init_rs`.
///
/// # Safety
/// `m` and `schema_cols` (covering `ncols`) must be valid.
pub(crate) unsafe fn map_select_in_pred_rs(
    m: *mut CMapPreagg,
    schema_cols: *const SiftColDef,
    ncols: c_int,
) -> c_int {
    let mut picked: c_int = -1;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if m.is_null() || schema_cols.is_null() || ncols <= 0 {
            return Ok(());
        }
        // SAFETY: `m`, `schema_cols`, and `m.u.ps.pred` are valid.
        unsafe {
            let mr = &mut *m;
            let npred = (*mr.u).ps.npred.max(0) as usize;
            let preds = opt_slice((*mr.u).ps.pred, npred);
            let cols = opt_slice(schema_cols, ncols as usize);
            let mut elig = vec![false; npred];
            let mut leaves = vec![-1i32; npred];
            let mut nvals = vec![0i32; npred];
            let mut mins = vec![0i64; npred];
            let mut maxs = vec![0i64; npred];
            for (k, p) in preds.iter().enumerate() {
                if p.op == SIFT_COLOP_IN
                    && p.nvals >= 2
                    && p.col >= 0
                    && (p.col as usize) < cols.len()
                    && cols[p.col as usize].store == SIFT_COLS_INT
                    && cols[p.col as usize].col_type >= SIFT_COLT_INT2
                    && cols[p.col as usize].col_type <= SIFT_COLT_INT8
                {
                    let vs = opt_slice(p.vals, p.nvals as usize);
                    let mut lo = vs[0].v.i;
                    let mut hi = lo;
                    for v in &vs[1..] {
                        let iv = v.v.i;
                        lo = lo.min(iv);
                        hi = hi.max(iv);
                    }
                    elig[k] = true;
                    leaves[k] = p.col;
                    nvals[k] = p.nvals;
                    mins[k] = lo;
                    maxs[k] = hi;
                }
            }
            if let Some(best) = select_best_int_in_pred(&elig, &leaves, &nvals, &mins, &maxs) {
                mr.dim_ctx.has_mem_filter = true;
                mr.dim_ctx.mem_leaf = best.leaf;
                mr.dim_ctx.mem_in_pred = best.pred_idx;
                mr.dim_ctx.mem_has_bounds = true;
                mr.dim_ctx.mem_min = best.min_val;
                mr.dim_ctx.mem_max = best.max_val;
                mr.dim_ctx.mem_nkeys = best.nkeys;
                picked = best.pred_idx;
            }
        }
        Ok(())
    });
    picked
}

/// Pure Rust equivalent of `sift_agg_map_dim_bind_cube`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_agg_map_dim_bind_cube(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    db: *mut CMapDimBind,
    bound_mask: *mut u32,
    score_io: *mut c_int,
) -> bool {
    if m.is_null() || o.is_null() || cd.is_null() || db.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let dc = &(*m).dim_ctx;
        let or = &*o;
        let dbr = &mut *db;
        for i in 0..(dc.nreq.max(0) as usize) {
            let raw = dc.req[i].raw_leaf;
            let phys = or.offer_leaf(raw);
            let want = if dc.req[i].is_str {
                u32::from(SIFT_PDIM_DICT32)
            } else {
                u32::from(SIFT_PDIM_INT64)
            };
            let mut d = sift_agg_preagg_find_dim_kind(cd, phys, want);
            let mut is_month = false;
            let col_ty = if raw >= 0 {
                (*(*or.schema).cols.cast::<SiftColDef>().add(raw as usize)).col_type
            } else {
                0
            };
            if d < 0 && !dc.req[i].is_str && raw >= 0 {
                let day_kind = crate::f2e_f2agg_ffi::preagg_day_dim_for_col(col_ty);
                if day_kind != 0 {
                    d = sift_agg_preagg_find_dim_kind(cd, phys, day_kind);
                }
            }
            if d < 0 && dc.req[i].month_inv {
                d = sift_agg_preagg_find_cal_dim(o, cd, raw, phys, SIFT_DATEBIN_MONTH, 0, true);
                is_month = d >= 0
                    && raw >= 0
                    && crate::f2e_f2agg_ffi::preagg_is_month_dim_for_col(
                        (*cd).dim_kind[d as usize],
                        col_ty,
                    );
            }
            dbr.req[i] = CMapReqBind {
                dim: d,
                phys_leaf: phys,
                is_month,
            };
            if d >= 0 {
                if !bound_mask.is_null() {
                    *bound_mask |= 1u32 << (d as u32);
                }
            } else if !dc.req[i].is_str && sift_agg_preagg_zone_const_col_ok(o, raw, phys) {
                if !score_io.is_null() {
                    *score_io += 50;
                }
            } else {
                return false;
            }
        }
        true
    }
}

/// Rust implementation of `sift_agg_map_dim_gran_ok`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_dim_gran_ok_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    pruned: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let _ = crate::ffi_guard!(err, {
        if m.is_null() || o.is_null() {
            return Ok(());
        }
        // SAFETY: pointers checked non-null.
        unsafe {
            let mr = &mut *m;
            let or = &*o;
            let nreq = mr.dim_ctx.nreq.max(0) as usize;
            let exc = mr.pb.pbind.exc;
            let nexc = mr.pb.pbind.nexc;
            for i in 0..nreq {
                mr.req_const_null[i] = false;
                mr.req_const_val[i] = 0;
                if mr.pb.db.req[i].dim >= 0 {
                    continue;
                }
                if or.gd.is_null() {
                    return Ok(());
                }
                let phys = mr.pb.db.req[i].phys_leaf;
                if !*mr.pb.db.req_zones_done.add(i) {
                    let zs = crate::f2e_f2agg_ffi::preagg_dist::sift_agg_preagg_read_zones(
                        o,
                        (mr.bcx).cast(),
                        phys,
                    );
                    if err_failed(err) {
                        return Ok(());
                    }
                    *mr.pb.db.req_zones.add(i) = zs;
                    *mr.pb.db.req_zones_done.add(i) = true;
                }
                let zp = *mr.pb.db.req_zones.add(i);
                if zp.is_null() || sift_f2_exc_has(exc.cast(), nexc, or.g, phys) {
                    return Ok(());
                }
                let z = &*zp.add(or.g as usize);
                let gd_nrows = u32::from((*or.gd).nrows);
                if z.nnull == gd_nrows {
                    if i as c_int == mr.dim_ctx.ldim_req {
                        if !pruned.is_null() {
                            *pruned = true;
                        }
                        ok = true;
                        return Ok(());
                    }
                    mr.req_const_null[i] = true;
                } else if z.nnull == 0
                    && zone_has_int_range(z)
                    && (z.min_bits as i64) == (z.max_bits as i64)
                {
                    mr.req_const_val[i] = z.min_bits as i64;
                } else {
                    return Ok(());
                }
            }
            if mr.dim_ctx.ldim >= 0 && mr.pb.db.req[mr.dim_ctx.ldim_req as usize].dim < 0 {
                let dim = &*(*(*mr.u).pipe).dim[mr.dim_ctx.ldim as usize].cast::<CSiftStarDim>();
                if ldim_lookup_impl(dim, mr.req_const_val[mr.dim_ctx.ldim_req as usize]) == 0 {
                    if !pruned.is_null() {
                        *pruned = true;
                    }
                    ok = true;
                    return Ok(());
                }
            }
            ok = true;
        }
        Ok(())
    });
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, ok) }
}

/// Direct C-ABI export of `sift_agg_map_month_start_of_cell` (called by `f2as_qual_hooks.c`).
///
/// # Safety
/// All pointers match `sift_agg_map_month_start_of_cell`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_map_month_start_of_cell(
    m: *const CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    d0_out: *mut i32,
    ok_out: *mut bool,
) -> bool {
    if m.is_null() || cd.is_null() || grp.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &*m;
        if !ok_out.is_null() {
            *ok_out = true;
        }
        if mr.has_const_month {
            if !d0_out.is_null() {
                *d0_out = mr.const_month as i32;
            }
            return true;
        }
        let mkd = mr.pb.eb.month_key_dim;
        if mkd >= 0 && (((*grp).dim_null_mask >> (mkd as u32)) & 1) != 0 {
            return false;
        }
        let stride = sift_agg_month_unit_stride(mr.dim_ctx.month_unit);
        let mut val = 0i64;
        let ok = sift_agg_preagg_cal_value(cd, grp, mkd, stride, DATEOID, true, false, &mut val);
        if !ok_out.is_null() {
            *ok_out = ok;
        }
        if ok && !d0_out.is_null() {
            *d0_out = val as i32;
        }
        ok
    }
}

/// Pure Rust equivalent of `sift_agg_map_cell_month_matches`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_agg_map_cell_month_matches(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    cmatch: *mut u32,
) -> bool {
    if m.is_null() || cd.is_null() || grp.is_null() || cmatch.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &mut *m;
        let rmd = mr.pb.eb.range_month_dim;
        if rmd >= 0 && (((*grp).dim_null_mask >> (rmd as u32)) & 1) != 0 {
            return false;
        }
        let rdim = (*(*mr.u).pipe).dim[mr.range_dim as usize];
        let rpay = if mr.has_count_rows {
            mr.dist_rpay.as_ptr()
        } else {
            mr.rpay.as_ptr()
        };
        sift_agg_preagg_cell_range_matches(
            rdim,
            cd,
            grp,
            rmd,
            mr.has_count_rows,
            rpay,
            (*mr.spec).nkeys,
            mr.match_rows,
            cmatch,
        ) && *cmatch > 0
    }
}

/// Pure Rust equivalent of `sift_agg_map_dim_verify_shift`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_dim_verify_shift_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    nmatch: u32,
) -> bool {
    if m.is_null() || cd.is_null() || gran.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &mut *m;
        if !mr.dim_ctx.month_shifted {
            return true;
        }
        let csize = pag_cell_size(&*cd);
        let check_shift = |mp: &CMapPreagg, d0: i32, prow: u32| -> bool {
            let mut iv = [0u8; 16];
            if mp.dim_ctx.month_iv_pay >= 0 {
                let rdim = (*(*mp.u).pipe).dim[mp.range_dim as usize];
                if !sift_agg_rdim_shift_interval(
                    rdim.cast(),
                    mp.dim_ctx.month_iv_pay,
                    prow,
                    iv.as_mut_ptr().cast(),
                ) {
                    return true;
                }
            } else {
                iv = mp.dim_ctx.month_const_iv;
            }
            let mut out = 0i32;
            sift_agg_shift_date(d0, iv.as_ptr().cast(), &mut out)
        };
        for c in 0..(*gran).ncells {
            let grp = (*gran)
                .cells
                .add((c as usize) * csize)
                .cast::<CSiftPreaggGroupHdr>();
            if (*grp).row_count == 0 || !sift_agg_map_cell_passes(m, o, cd, grp) {
                continue;
            }
            if mr.dim_ctx.ldim >= 0 && sift_agg_map_dim_ldim_first(m, grp) == 0 {
                continue;
            }
            let mut d0 = 0i32;
            let mut mok = true;
            if !sift_agg_map_month_start_of_cell(m, cd, grp, &mut d0, &mut mok) {
                if !mok {
                    return false;
                }
                continue;
            }
            let mut cmatch = if mr.range_dim >= 0 && !mr.use_month_cells {
                nmatch
            } else {
                1
            };
            if mr.use_month_cells && !sift_agg_map_cell_month_matches(m, cd, grp, &mut cmatch) {
                continue;
            }
            if mr.range_dim < 0 {
                if !check_shift(mr, d0, 0) {
                    return false;
                }
                continue;
            }
            for p in 0..cmatch {
                if !check_shift(mr, d0, *mr.match_rows.add(p as usize)) {
                    return false;
                }
            }
        }
        true
    }
}

/// Pure Rust equivalent of `sift_agg_map_dim_ldim_first`.
///
/// # Safety
/// `m` and `grp` must be valid.
pub(crate) unsafe fn sift_agg_map_dim_ldim_first(
    m: *const CMapPreagg,
    grp: *const CSiftPreaggGroupHdr,
) -> u32 {
    if m.is_null() || grp.is_null() {
        return 0;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let mr = &*m;
        let lreq = mr.dim_ctx.ldim_req as usize;
        let rb = &mr.pb.db.req[lreq];
        let dim = &*(*(*mr.u).pipe).dim[mr.dim_ctx.ldim as usize].cast::<CSiftStarDim>();
        if rb.dim < 0 {
            return if mr.req_const_null[lreq] {
                0
            } else {
                ldim_lookup_impl(dim, mr.req_const_val[lreq])
            };
        }
        if (((*grp).dim_null_mask >> (rb.dim as u32)) & 1) != 0 {
            return 0;
        }
        ldim_lookup_impl(dim, (*grp).keys[rb.dim as usize])
    }
}

/// Pure Rust equivalent of `sift_agg_map_dim_ldim_next`.
///
/// # Safety
/// `m` must be valid and `dr >= 1`.
pub(crate) unsafe fn sift_agg_map_dim_ldim_next(m: *const CMapPreagg, dr: u32) -> u32 {
    if m.is_null() || dr == 0 {
        return 0;
    }
    // SAFETY: `m` checked non-null and `dr >= 1`.
    unsafe {
        let dim = &*(*(*(*m).u).pipe).dim[(*m).dim_ctx.ldim as usize].cast::<CSiftStarDim>();
        if dim.dense {
            0
        } else {
            *dim.next.add((dr - 1) as usize)
        }
    }
}

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::sift_pg_map_list_nth;
