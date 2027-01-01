use sift_pg_base::pg::mem::alloc_typed;
pub(crate) mod init;
pub(crate) mod jexpr;
use crate::consts::SIFT_DATEBIN_MONTH;
use crate::map::abi::{CMapBind, CMapDimBind, CMapDimCtx, CMapPreagg, CMapReqBind, CMapStoredPartCache, MAP_REQ_CAP};
use crate::map::cover::combine::zone_has_int_range;
use crate::map::fold::sift_agg_map_cell_passes;
use crate::preagg::cells::view::{PreaggCells, StoredCell};
use crate::preagg::dist::bind::{sift_agg_preagg_cal_value, sift_agg_preagg_find_cal_dim};
use crate::preagg::dist::{sift_agg_preagg_find_dim_kind, sift_agg_preagg_zone_const_col_ok};
use crate::preagg::elem::dicts::{sift_agg_preagg_find_dim, sift_agg_preagg_find_meas};
use crate::preagg::elem::range::cell_rows;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::soa::sift_agg_preagg_tighten_bound;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggReadSpec;

use core::ffi::c_int;
pub(crate) use init::*;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
use sift_abi::pg::DATEOID;
use sift_f2_agg::map_preagg::fold_cover::{dim_add_req_leaf, select_best_int_in_pred, star_probe};
use sift_f2_agg::map_preagg::kmap::{i64_zone_slice, in_zone_bounds};
use sift_f2_agg::preagg::core_bind::{SIFT_COLT_INT2, SIFT_COLT_INT8};
use sift_f2_agg::preagg_pred::SIFT_COL_CMP_IN;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_tail_ffi::sift_agg_rdim_shift_interval;
use sift_pg_agg_exec::compat::execution_kernels::unnest_leaf_ffi::{sift_agg_month_unit_stride, sift_agg_shift_date};
use sift_pg_agg_exec::unnest::leaf::CPgInterval;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::shared::CSiftAggPipe;
use sift_pg_f2_storage::storage::abi::base::CColDef;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_vec::VEC_LEN;
fn ldim_lookup_impl(dim: StarDimView<'_>, key: i64) -> u32 {
    if dim.nrows() == 0 {
        return 0;
    }
    if dim.as_raw().dense {
        return dim.dense_row(key);
    }
    let keys = 0..dim.nkeys();
    let hash = sift_f2_agg::map_preagg::kmap::star_mix64(key as u64);
    star_probe(dim.head(), keys.clone().map(|_| hash), |row| {
        keys.clone().all(|k| dim.nulls(k)[row] == 0 && dim.cols(k)[row] == key as u64)
    })
}
pub(crate) fn dim_has(dim: StarDimView<'_>, key: i64) -> bool {
    ldim_lookup_impl(dim, key) != 0
}
pub(crate) unsafe fn sift_agg_map_bind_notnull(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CMapBind,
) -> bool {
    unsafe {
        let pbr = &mut *pb;
        pbr.nn_dim = -1;
        pbr.nn_meas = -1;
        if mr.nn_col >= 0 {
            let raw = (*mr.run.spec().ext).elem.col_leaf[mr.nn_col as usize];
            let leaf = o.leaf(raw);
            pbr.nn_dim = sift_agg_preagg_find_dim(&*cd, leaf);
            pbr.nn_meas = sift_agg_preagg_find_meas(&*cd, leaf);
            return pbr.nn_dim >= 0 || pbr.nn_meas >= 0;
        }
        true
    }
}
pub(crate) fn sift_agg_map_cell_notnull(pb: &CMapBind, cell: StoredCell<'_>) -> bool {
    if pb.nn_dim >= 0 {
        !cell.is_null(pb.nn_dim)
    } else {
        pb.nn_meas < 0 || cell.measure(pb.nn_meas).count_nonnull != 0
    }
}
pub(crate) fn sift_agg_map_budget_note_reject(
    ce: Option<&mut CMapStoredPartCache>,
    part_nbytes: u64,
    wlen: u64,
    work: f64,
    bound_mask: u16,
    all_blocks: bool,
    has_dist: bool,
) {
    let Some(ce) = ce else {
        return;
    };
    if wlen == 0 || work <= 0.0 {
        return;
    }
    {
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
pub(crate) unsafe fn sift_agg_map_in_zone_bounds(p: &SiftColPred, z: &SiftZone) -> Option<(i64, i64)> {
    if p.op != SIFT_COL_CMP_IN {
        return None;
    }
    let vals: Vec<i64> = unsafe { opt_slice(p.vals, p.nvals.max(0) as usize).iter().map(|v| v.v.i).collect() };
    Some(in_zone_bounds(&vals, z.min_bits as i64, z.max_bits as i64))
}
pub(crate) unsafe fn exact_keys<'a>(pipe: &'a CSiftAggPipe, dc: &CMapDimCtx) -> Option<&'a [i64]> {
    unsafe {
        let ldim = (dc.ldim >= 0).then(|| pipe.dim[dc.ldim as usize].cast::<CSiftStarDim>().as_ref()).flatten();
        let joined = ldim.map_or(&[][..], |dim| opt_slice(dim.exact, dim.nexact as usize));
        let keys = if joined.is_empty() { opt_slice(dc.mem_in_vals, dc.mem_in_nvals as usize) } else { joined };
        (!keys.is_empty()).then_some(keys)
    }
}
pub(crate) unsafe fn sift_agg_map_apply_exact_spans(
    spec: &mut SiftPreaggReadSpec,
    d: c_int,
    keys: &[i64],
    z: Option<&SiftZone>,
) {
    let keys = match z.map(|z| i64_zone_slice(keys, z.min_bits as i64, z.max_bits as i64)) {
        Some((first, count)) => &keys[first as usize..][..count as usize],
        None => keys,
    };
    let (lo, hi) = keys.first().zip(keys.last()).map_or((1, 0), |(&lo, &hi)| (lo, hi));
    sift_agg_preagg_tighten_bound(spec, d, false, true, true, lo, true, hi);
    let db = &mut spec.dim_bound[d as usize];
    if keys.len() > 1 && keys.len() <= VEC_LEN && db.nspans == 0 {
        db.nspans = keys.len() as u16;
        db.span_lo = keys.as_ptr();
        db.span_hi = keys.as_ptr();
    }
}
pub(crate) fn sift_agg_map_dim_part_init(mr: &mut CMapPreagg<'_>) -> Result<(), SiftError> {
    let n = mr.dim_ctx.nreq.max(1) as usize;
    let db = &mut mr.pb.db;
    db.req_zones = alloc_typed(n, true)?;
    db.req_zones_done = alloc_typed(n, true)?;
    Ok(())
}
pub(crate) fn map_add_req_leaf_rs(dc: &mut CMapDimCtx, raw_leaf: c_int, is_str: bool, month_inv: bool) -> c_int {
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
    let idx = dim_add_req_leaf(&mut rls, &mut strs, &mut minvs, &mut n, raw_leaf, is_str, month_inv);
    if idx >= 0 {
        dcr.nreq = n as i32;
        for i in 0..n.min(MAP_REQ_CAP) {
            dcr.req[i].raw_leaf = rls[i];
            dcr.req[i].is_str = strs[i];
            dcr.req[i].month_inv = minvs[i];
        }
    }
    idx
}
pub(crate) unsafe fn map_select_in_pred_rs(mr: &mut CMapPreagg<'_>, cols: &[CColDef]) -> c_int {
    unsafe {
        let preds = mr.run.preds();
        let npred = preds.len();
        let mut elig = vec![false; npred];
        let mut leaves = vec![-1i32; npred];
        let mut nvals = vec![0i32; npred];
        let mut mins = vec![0i64; npred];
        let mut maxs = vec![0i64; npred];
        for (k, p) in preds.iter().enumerate() {
            if p.op == SIFT_COL_CMP_IN
                && p.nvals >= 2
                && p.col >= 0
                && (p.col as usize) < cols.len()
                && cols[p.col as usize].store == SIFT_COLS_INT
                && cols[p.col as usize].r#type >= SIFT_COLT_INT2
                && cols[p.col as usize].r#type <= SIFT_COLT_INT8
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
        let Some(best) = select_best_int_in_pred(&elig, &leaves, &nvals, &mins, &maxs) else {
            return -1;
        };
        mr.dim_ctx.has_mem_filter = true;
        mr.dim_ctx.mem_leaf = best.leaf;
        mr.dim_ctx.mem_in_pred = best.pred_idx;
        mr.dim_ctx.mem_has_bounds = true;
        mr.dim_ctx.mem_min = best.min_val;
        mr.dim_ctx.mem_max = best.max_val;
        mr.dim_ctx.mem_nkeys = best.nkeys;
        best.pred_idx
    }
}
pub(crate) unsafe fn sift_agg_map_dim_bind_cube(
    mr: &CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    db: *mut CMapDimBind,
    bound_mask: &mut u32,
    score_io: &mut c_int,
) -> bool {
    if db.is_null() {
        return false;
    }
    unsafe {
        let dc = &mr.dim_ctx;
        let dbr = &mut *db;
        for i in 0..(dc.nreq.max(0) as usize) {
            let raw = dc.req[i].raw_leaf;
            let phys = or.leaf(raw);
            let want = if dc.req[i].is_str { u32::from(SIFT_PDIM_DICT32) } else { u32::from(SIFT_PDIM_INT64) };
            let mut d = sift_agg_preagg_find_dim_kind(&*cd, phys, want);
            let mut is_month = false;
            let col_ty = if raw >= 0 { or.columns()[raw as usize].col_type } else { 0 };
            if d < 0 && !dc.req[i].is_str && raw >= 0 {
                let day_kind = crate::map_helpers::preagg_day_dim_for_col(col_ty);
                if day_kind != 0 {
                    d = sift_agg_preagg_find_dim_kind(&*cd, phys, day_kind);
                }
            }
            if d < 0 && dc.req[i].month_inv {
                d = sift_agg_preagg_find_cal_dim(or, cd, raw, phys, SIFT_DATEBIN_MONTH, 0, true);
                is_month = d >= 0 && raw >= 0 && crate::map_helpers::preagg_is_date_month_dim(cd.dim_kind[d as usize]);
            }
            dbr.req[i] = CMapReqBind { dim: d, phys_leaf: phys, is_month };
            if d >= 0 {
                *bound_mask |= 1u32 << (d as u32);
            } else if !dc.req[i].is_str && sift_agg_preagg_zone_const_col_ok(or, raw, phys) {
                *score_io += 50;
            } else {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn map_dim_gran_ok_rs(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    pruned: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let mut ok = false;

        {
            let nreq = mr.dim_ctx.nreq.max(0) as usize;
            let (exc, nexc) = (mr.pb.pbind.exc, mr.pb.pbind.nexc);
            let rz = sift_pg_base::guard::opt_slice_mut(mr.pb.db.req_zones, nreq);
            let rzd = sift_pg_base::guard::opt_slice_mut(mr.pb.db.req_zones_done, nreq);
            for i in 0..nreq {
                mr.req_const_null[i] = false;
                mr.req_const_val[i] = 0;
                if mr.pb.db.req[i].dim >= 0 {
                    continue;
                }
                let Some(gd) = or.gd() else {
                    return Ok(ok);
                };
                let phys = mr.pb.db.req[i].phys_leaf;
                if !rzd[i] {
                    let zs = crate::preagg::dist::sift_agg_preagg_read_zones(or, phys)?
                        .map_or(core::ptr::null(), <[_]>::as_ptr);
                    rz[i] = zs;
                    rzd[i] = true;
                }
                let zp = rz[i];
                if zp.is_null() || sift_f2_exc_has(exc.cast(), nexc, or.g(), phys) {
                    return Ok(ok);
                }
                let z = &*zp.add(or.g() as usize);
                let gd_nrows = u32::from(gd.nrows);
                if z.nnull == gd_nrows {
                    if i as i32 == mr.dim_ctx.ldim_req {
                        *pruned = true;
                        ok = true;
                        return Ok(ok);
                    }
                    mr.req_const_null[i] = true;
                } else if z.nnull == 0 && zone_has_int_range(z) && (z.min_bits as i64) == (z.max_bits as i64) {
                    mr.req_const_val[i] = z.min_bits as i64;
                } else {
                    return Ok(ok);
                }
            }
            if mr.dim_ctx.ldim >= 0 && mr.pb.db.req[mr.dim_ctx.ldim_req as usize].dim < 0 {
                let dim = mr.run.dim(mr.dim_ctx.ldim);
                if ldim_lookup_impl(dim, mr.req_const_val[mr.dim_ctx.ldim_req as usize]) == 0 {
                    *pruned = true;
                    ok = true;
                    return Ok(ok);
                }
            }
            ok = true;
        }

        Ok(ok)
    }
}
/// The first day of the cell's month, or `None` in the inner value when the month is NULL. `None` when its unit has none.
pub(crate) unsafe fn sift_agg_map_month_start_of_cell(
    mr: &CMapPreagg<'_>,
    cell: StoredCell<'_>,
) -> Option<Option<i32>> {
    if mr.has_const_month {
        return Some(Some(mr.const_month as i32));
    }
    let mkd = mr.pb.eb.month_key_dim;
    if mkd >= 0 && cell.is_null(mkd) {
        return Some(None);
    }
    let stride = sift_agg_month_unit_stride(mr.dim_ctx.month_unit);
    let mut day = 0i64;
    sift_agg_preagg_cal_value(cell.cube(), cell.header(), mkd, stride, DATEOID, true, false, &mut day)
        .then_some(Some(day as i32))
}
/// Puts the rows of the periods that cover the month or the day of a cell into `match_rows`; `None` when there are none.
pub(crate) fn cell_periods(mr: &mut CMapPreagg<'_>, cell: StoredCell<'_>) -> Option<u32> {
    let date = mr.pb.eb.range_month_dim;
    if date >= 0 && cell.is_null(date) {
        return None;
    }
    let distinct = mr.has_count_rows.then(|| &mr.dist_rpay[..mr.run.nkeys()]);
    let rows = cell_rows(mr.run.dim(mr.range_dim), cell.cube(), &cell, date, distinct, mr.match_rows.slots());
    rows.filter(|&n| n > 0)
}
/// The interval that moves the month of a cell: a constant, or a column of the range table's row. `None` is NULL.
pub(crate) unsafe fn month_shift(m: &CMapPreagg<'_>, row: u32) -> Option<CPgInterval> {
    if m.dim_ctx.month_iv_pay < 0 {
        return Some(m.dim_ctx.month_const_iv);
    }
    let mut iv = CPgInterval::default();
    unsafe {
        let dim = m.run.dim(m.range_dim).as_raw();
        sift_agg_rdim_shift_interval(dim, m.dim_ctx.month_iv_pay, row, &mut iv).then_some(iv)
    }
}
pub(crate) unsafe fn map_dim_verify_shift_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    nmatch: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if !mr.dim_ctx.month_shifted {
            return Ok(true);
        }
        let check_shift = |mp: &CMapPreagg<'_>, d0: i32, prow: u32| -> bool {
            let Some(iv) = month_shift(mp, prow) else {
                return true;
            };
            let mut out = 0i32;
            sift_agg_shift_date(d0, &iv, &mut out)
        };
        for cell in cells.iter() {
            if cell.row_count == 0 || !sift_agg_map_cell_passes(mr, o, cell)? {
                continue;
            }
            if mr.dim_ctx.ldim >= 0 && sift_agg_map_dim_ldim_first(mr, cell) == 0 {
                continue;
            }
            let Some(day) = sift_agg_map_month_start_of_cell(mr, cell) else {
                return Ok(false);
            };
            let Some(d0) = day else {
                continue;
            };
            let cmatch = if mr.use_month_cells { cell_periods(mr, cell) } else { Some(nmatch) };
            let Some(cmatch) = cmatch else {
                continue;
            };
            if mr.range_dim < 0 {
                if !check_shift(mr, d0, 0) {
                    return Ok(false);
                }
                continue;
            }
            for &prow in mr.match_rows.first(cmatch) {
                if !check_shift(mr, d0, prow) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
pub(crate) fn ldim_first_of_const(mr: &CMapPreagg<'_>) -> u32 {
    let req = mr.dim_ctx.ldim_req as usize;
    let dim = mr.run.dim(mr.dim_ctx.ldim);
    if mr.req_const_null[req] { 0 } else { ldim_lookup_impl(dim, mr.req_const_val[req]) }
}
pub(crate) fn sift_agg_map_dim_ldim_first(mr: &CMapPreagg<'_>, cell: StoredCell<'_>) -> u32 {
    let lreq = mr.dim_ctx.ldim_req as usize;
    let rb = &mr.pb.db.req[lreq];
    if rb.dim < 0 {
        return ldim_first_of_const(mr);
    }
    let dim = mr.run.dim(mr.dim_ctx.ldim);
    if cell.is_null(rb.dim) {
        return 0;
    }
    ldim_lookup_impl(dim, cell.keys[rb.dim as usize])
}
pub(crate) fn sift_agg_map_dim_ldim_next(mr: &CMapPreagg<'_>, dr: u32) -> u32 {
    mr.run.dim(mr.dim_ctx.ldim).next_row(dr)
}
pub(crate) use crate::leaf::ops::sift_pg_map_list_nth;
