use super::mapped_elem_passes;
use super::{
    SIFT_PAG_DIST_LIST_MAX, SIFT_PAG_DIST_PACKED_MAX, SIFT_PAG_NBINS, SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK,
    SIFT_PSCOPE_NONE, batch_reset_impl, dist_read_one_rs, dist_values_buf_rs, emit_cells_impl, fold_cell_one_impl,
    sift_agg_map_cell_notnull, sift_agg_map_dim_kdim_first, sift_agg_map_dim_kdim_next, sift_agg_map_dim_ldim_first,
    sift_agg_map_dim_ldim_next, sift_agg_scope_spec_scalable, sift_pg_map_chunk_cx,
};
use crate::map::abi::{CMapCellPlan, CMapPreagg, zone_const};
use crate::preagg::cells::view::{PreaggCells, StoredCell};
use crate::preagg::dist::verify::CellFilter;
use crate::preagg::elem::dicts::put_dict_vals;
use crate::preagg::elem_month::{SIFT_PDIM_DICT32, SIFT_PREAGG_MAX_DIMS};
use sift_pg_agg_plan::plan::scope::scan_weights::exact_float_guc;
use sift_pg_base::pg::gateway::repalloc_checked;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_f2_storage::storage::preagg::v2_read::section::distinct_values_batch;

use crate::preagg::scope::{CSiftKeyDict, sift_agg_preagg_scope_cell_mult};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::bound_agg::{BoundAgg, DistSource, group_aggs};
use sift_f2_agg::map_preagg::fold_cover::{map_bin_direct_counts, map_bin_mask_sum};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_vec::VEC_LEN;
pub(crate) fn map_build_cell_plan_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    pl: &mut CMapCellPlan,
) -> Result<bool, SiftError> {
    unsafe {
        let cdr = cells.cube();
        let spec = mr.run.spec();
        let u = mr.run;
        let has_weights = !spec.scope_weights.is_null();
        let has_ldim = mr.dim_ctx.ldim >= 0;
        let has_kdim = mr.dim_ctx.kdim >= 0;
        let nalloc = u64::from(cells.len().max(1));
        let base_bytes = nalloc * 4 * (1 + u64::from(has_kdim) + u64::from(has_weights) + u64::from(has_ldim))
            + if mr.use_month_cells { u64::from(cells.len() + 1) * 4 } else { 0 };
        pl.reserved = 0;
        if !u.reserve(base_bytes) {
            return Ok(false);
        }
        pl.reserved = base_bytes;
        pl.cells = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), base_bytes as usize, 4, false)?.cast();

        pl.ncells = 0;
        let nalloc_u = nalloc as usize;
        let buf = opt_slice_mut(pl.cells, (base_bytes as usize) / core::mem::size_of::<u32>());
        let mut off = nalloc_u;
        let mut column = |enabled: bool| {
            if !enabled {
                return ptr::null_mut();
            }
            let start = buf[off..].as_mut_ptr();
            off += nalloc_u;
            start
        };
        let kdim_first = column(has_kdim);
        pl.mult = column(has_weights);
        pl.ldim_first = column(has_ldim);
        pl.moff = if mr.use_month_cells { buf[off..].as_mut_ptr() } else { ptr::null_mut() };
        pl.mrows = ptr::null_mut();
        let scalable = !has_weights || sift_agg_scope_spec_scalable(spec, exact_float_guc()?);
        let (mut mcap, mut mlen) = (0u32, 0u32);
        let dims = if o.rows_pass() { &[] } else { opt_slice(mr.pb.eb.pred_dim, u.preds().len()) };
        let Some(ranges) = crate::preagg::elem::CellRanges::bind(cdr, u.preds(), dims) else {
            if !pl.moff.is_null() {
                *pl.moff = 0;
            }
            return Ok(true);
        };
        let key_eq_exact = mr.pb.key_eq_exact;
        let key_eq_dim = mr.pb.key_dim as usize;
        let key_eq_code = i64::from(mr.pb.key_eq_code);
        let nn_dim = mr.pb.nn_dim;
        let nn_meas = mr.pb.nn_meas;
        let has_scope = mr.pb.scope.mode != SIFT_PSCOPE_NONE && !mr.pb.scope.weights.is_null();
        let scope_dim = mr.pb.scope.scope_dim;
        let scope_can_cache = has_scope
            && scope_dim >= 0
            && (scope_dim as usize) < SIFT_PREAGG_MAX_DIMS
            && cdr.dim_kind[scope_dim as usize] != SIFT_PDIM_DICT32;
        let elem_fast_only = !mr.pb.is_per_fact
            && mr.pb.pbind.nf_dim < 0
            && mr.pb.eb.nfdims <= 0
            && ranges.remaining <= 0
            && mr.pb.eb.vq.is_null();
        let key_dim = mr.pb.key_dim;
        let ldim_dim = if has_ldim { mr.pb.db.req[mr.dim_ctx.ldim_req as usize].dim } else { -1 };
        let ldim_const_row = if has_ldim && ldim_dim < 0 {
            let dr = crate::map::dim::ldim_first_of_const(mr);
            if dr == 0 {
                if !pl.moff.is_null() {
                    *pl.moff = 0;
                }
                return Ok(true);
            }
            dr
        } else {
            0
        };
        let use_month_cells = mr.use_month_cells;
        let rmd = mr.pb.eb.range_month_dim;
        let kdim_attr_dim =
            if has_kdim && mr.dim_ctx.kdim_attr_key >= 0 { mr.pb.db.req[mr.dim_ctx.kdim_req as usize].dim } else { -1 };
        let mut scope_cached = false;
        let mut last_scope_key = 0i64;
        let mut last_scope_w = 0u32;
        let mut ldim_cached = false;
        let mut last_ldim_key = 0i64;
        let mut last_ldim_row = 0u32;
        let mut last_month: Option<(i64, Option<u32>)> = None;
        let mut kdim_cache: [(i64, i64, u32); 256] = [(0, 0, u32::MAX); 256];
        let cells_sl = opt_slice_mut(pl.cells, nalloc_u);
        let mult_sl = opt_slice_mut(pl.mult, if has_weights { nalloc_u } else { 0 });
        let ldim_sl = opt_slice_mut(pl.ldim_first, if has_ldim { nalloc_u } else { 0 });
        let kdim_sl = opt_slice_mut(kdim_first, if has_kdim { nalloc_u } else { 0 });
        let moff_sl = opt_slice_mut(pl.moff, if use_month_cells { cells.len() as usize + 1 } else { 0 });
        let mut kept = 0usize;
        for (c, cell) in (0..).zip(cells.iter()) {
            if cell.row_count == 0
                || (key_eq_exact
                    && (((cell.dim_null_mask >> key_eq_dim) & 1) != 0 || cell.keys[key_eq_dim] != key_eq_code))
                || !ranges.passes(&cell)
            {
                continue;
            }
            if !mapped_elem_passes(mr, cell)? {
                continue;
            }
            if nn_dim >= 0 {
                if cell.is_null(nn_dim) {
                    continue;
                }
            } else if nn_meas >= 0 && !sift_agg_map_cell_notnull(&mr.pb, cell) {
                continue;
            }
            let w = if !has_scope {
                1u32
            } else if scope_can_cache {
                let sd = scope_dim as usize;
                if ((cell.dim_null_mask >> sd) & 1) != 0 {
                    continue;
                }
                let sk = cell.keys[sd];
                if scope_cached && sk == last_scope_key {
                    last_scope_w
                } else {
                    let nw = sift_agg_preagg_scope_cell_mult(
                        Some(&mr.pb.scope),
                        Some(cdr),
                        Some(&mr.pb.dict),
                        Some(cell.header()),
                    );
                    scope_cached = true;
                    last_scope_key = sk;
                    last_scope_w = nw;
                    nw
                }
            } else {
                sift_agg_preagg_scope_cell_mult(Some(&mr.pb.scope), Some(cdr), Some(&mr.pb.dict), Some(cell.header()))
            };
            if w == 0 {
                continue;
            }
            if elem_fast_only {
                if key_dim >= 0 && cell.is_null(key_dim) {
                    continue;
                }
            } else if !CellFilter::mapped(mr, &mr.run.preds()[..ranges.remaining as usize]).passes(o, cell)? {
                continue;
            }
            if w > 1 && !scalable {
                return Ok(false);
            }
            let dr = if !has_ldim {
                0u32
            } else if ldim_dim < 0 {
                ldim_const_row
            } else {
                let ld = ldim_dim as usize;
                if ((cell.dim_null_mask >> ld) & 1) != 0 {
                    continue;
                }
                let lk = cell.keys[ld];
                let r = if ldim_cached && lk == last_ldim_key {
                    last_ldim_row
                } else {
                    let nr = sift_agg_map_dim_ldim_first(mr, cell);
                    ldim_cached = true;
                    last_ldim_key = lk;
                    last_ldim_row = nr;
                    nr
                };
                if r == 0 {
                    continue;
                }
                r
            };
            if use_month_cells {
                if rmd < 0 || cell.is_null(rmd) {
                    continue;
                }
                let mk = cell.keys[rmd as usize];
                if last_month.is_none_or(|(key, _)| key != mk) {
                    last_month = Some((mk, crate::map::dim::cell_periods(mr, cell)));
                }
                let Some(cmatch) = last_month.and_then(|(_, periods)| periods) else {
                    continue;
                };
                if mlen + cmatch > mcap {
                    let ncap = (mcap * 2).max(mlen + cmatch).max(64);
                    if !u.reserve(u64::from(ncap - mcap) * 4) {
                        return Ok(false);
                    }
                    pl.reserved += u64::from(ncap - mcap) * 4;
                    mcap = ncap;
                    pl.mrows = if pl.mrows.is_null() {
                        palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), (mcap as usize) * 4, 4, false)?
                    } else {
                        repalloc_checked(pl.mrows.cast(), (mcap as usize) * 4)?
                    }
                    .cast::<u32>();
                }
                moff_sl[kept] = mlen;
                opt_slice_mut(pl.mrows, (mlen + cmatch) as usize)[mlen as usize..]
                    .copy_from_slice(mr.match_rows.first(cmatch));
                mlen += cmatch;
            }
            let idx = kept;
            if has_weights {
                mult_sl[idx] = w;
            }
            if has_ldim {
                ldim_sl[idx] = dr;
            }
            if has_kdim {
                let kr = if key_dim < 0 || cell.is_null(key_dim) {
                    0u32
                } else if kdim_attr_dim >= 0 && cell.is_null(kdim_attr_dim) {
                    0u32
                } else {
                    let kv = cell.keys[key_dim as usize];
                    let av = if kdim_attr_dim >= 0 { cell.keys[kdim_attr_dim as usize] } else { 0 };
                    let slot = ((kv as u64) ^ (av as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)) as usize & 255;
                    let entry = kdim_cache[slot];
                    if entry.2 != u32::MAX && entry.0 == kv && entry.1 == av {
                        entry.2
                    } else {
                        let r = sift_agg_map_dim_kdim_first(mr, cell);
                        kdim_cache[slot] = (kv, av, r);
                        r
                    }
                };
                kdim_sl[idx] = kr;
            }
            cells_sl[idx] = c;
            kept += 1;
        }
        pl.ncells = kept as u32;
        if use_month_cells {
            moff_sl[kept] = mlen;
        }
        Ok(true)
    }
}
#[derive(Clone, Copy)]
pub(super) struct CellRows {
    pub(super) ldim: u32,
    pub(super) kdim: u32,
    pub(super) periods: u32,
}
pub(super) fn cell_rows(mr: &mut CMapPreagg<'_>, pl: &CMapCellPlan, ncells: u32, ci: usize) -> CellRows {
    unsafe {
        let ldim = if pl.ldim_first.is_null() { 0 } else { opt_slice(pl.ldim_first, ci + 1)[ci] };
        let kdim =
            if mr.dim_ctx.kdim < 0 { 0 } else { opt_slice(pl.cells, ncells as usize + ci + 1)[ncells as usize + ci] };
        let periods = if pl.moff.is_null() {
            1
        } else {
            let moff = opt_slice(pl.moff, ci + 2);
            let start = moff[ci];
            let count = moff[ci + 1] - start;
            let src = &opt_slice(pl.mrows, (start + count) as usize)[start as usize..];
            mr.match_rows.slots()[..count as usize].copy_from_slice(src);
            count
        };
        CellRows { ldim, kdim, periods }
    }
}
pub(super) fn for_each_cell_row(
    mr: &mut CMapPreagg<'_>,
    rows: CellRows,
    mut f: impl FnMut(&mut CMapPreagg<'_>) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    let mut dr = rows.ldim;
    loop {
        let mut kr = rows.kdim;
        mr.dim_ctx.ldim_row = dr;
        loop {
            mr.dim_ctx.kdim_row = kr;
            for p in 0..rows.periods {
                mr.has_period_row = mr.use_month_cells;
                if mr.use_month_cells {
                    mr.period_row = mr.match_rows.row(p);
                }
                if !f(mr)? {
                    return Ok(false);
                }
            }
            kr = if kr != 0 { sift_agg_map_dim_kdim_next(mr, kr) } else { 0 };
            if kr == 0 {
                break;
            }
        }
        dr = if dr != 0 { sift_agg_map_dim_ldim_next(mr, dr) } else { 0 };
        if dr == 0 {
            break;
        }
    }
    Ok(true)
}
/// The distinct counts from one aggregate on that read the same values, now listed in `dist_aggs`.
pub(super) struct DistGroup {
    pub(super) agg: BoundAgg,
    pub(super) zval: i64,
    pub(super) ndist: usize,
    pub(super) cap: u32,
    pub(super) dict: *const CSiftKeyDict,
}
pub(super) fn next_dist_group(
    mr: &mut CMapPreagg<'_>,
    or: &GranuleOffer<'_>,
    aggs: &[BoundAgg],
    j: usize,
) -> Result<Option<DistGroup>, SiftError> {
    unsafe {
        let seen = opt_slice_mut(mr.dist_seen, aggs.len());
        let agg = aggs[j];
        if agg.dist == DistSource::None || seen[j] {
            return Ok(None);
        }
        let mut zval = 0i64;
        if matches!(agg.dist, DistSource::ZoneConst(_)) {
            let zones = opt_slice(mr.pb.dist_zones, aggs.len());
            let z = crate::two::core::abi::zone_at(zones[j], or.g())
                .ok_or_else(|| sift_host::SiftError::invariant("missing bound distinct zone"))?;
            let Some(value) = zone_const(z, or.granule_rows()) else {
                return Ok(None);
            };
            zval = value;
        }
        mr.dv = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
            r#type: agg.vtype,
            ..mr.dv.parts()
        })?;
        let group = opt_slice_mut(mr.dist_aggs, aggs.len());
        let ndist = group_aggs(j, seen, group, |k| aggs[k].same_values(&agg));
        let mut cap = 0u32;
        if let DistSource::List(d) = agg.dist {
            cap = if agg.is_text() {
                mr.pb.ddict[d as usize].d.n.max(SIFT_PAG_DIST_LIST_MAX as u32)
            } else {
                SIFT_PAG_DIST_PACKED_MAX
            };
            let m_cx = sift_pg_map_chunk_cx(ptr::from_mut(mr).cast());
            mr.dvals.grow(McxtRef::from_raw(m_cx), &mut mr.dvals_cap, cap)?;
        }
        let dict = match agg.dist {
            DistSource::Dim(d) if agg.is_text() => ptr::addr_of!(mr.pb.dict[d as usize]),
            DistSource::List(d) if agg.is_text() => ptr::addr_of!(mr.pb.ddict[d as usize]),
            _ => ptr::null(),
        };
        Ok(Some(DistGroup { agg, zval, ndist, cap, dict }))
    }
}
/// The one value that a cell gives to a distinct count, or `None` when it is NULL.
pub(super) fn cell_value(cell: StoredCell<'_>, dist: DistSource, zval: i64) -> Option<i64> {
    dist.dim().map_or(Some(zval), |d| (!cell.is_null(d)).then(|| cell.keys[d as usize]))
}
pub(super) fn cell_nn_meas_zero(cell: StoredCell<'_>, nn_meas: i32) -> bool {
    nn_meas >= 0 && cell.measure(nn_meas).count_nonnull == 0
}
pub(super) fn cell_passes_bin_mask(cell: StoredCell<'_>, where_bin_mask: u8, bm: u8) -> bool {
    map_bin_direct_counts(&cell.bins(), cell.row_count, where_bin_mask)
        .is_some_and(|(counts, _)| map_bin_mask_sum(&counts, bm) > 0)
}
#[allow(clippy::too_many_arguments)]
fn push_dist_bin(
    mr: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    dict: Option<&CSiftKeyDict>,
    values: &[i64],
    bin: c_int,
    ndist: c_int,
    rows: CellRows,
    mut n: u32,
) -> Result<u32, SiftError> {
    for_each_cell_row(mr, rows, |mr| {
        let mut rest = values;
        while !rest.is_empty() {
            let (vals, tail) = rest.split_at(rest.len().min(VEC_LEN - n as usize));
            let end = n + vals.len() as u32;
            for r in n..end {
                crate::map_helpers::map_cell_dims_rs(mr, cell, r)?;
            }
            if bin >= 0 {
                crate::map_helpers::map_bin_value_range(mr, cell.cube(), bin, n as usize..end as usize)?;
            }
            put_dict_vals(&mr.dv, dict, vals, n as usize)?;
            (n, rest) = (end, tail);
            if (n as usize) == VEC_LEN {
                emit_cells_impl(mr, ndist, n)?;
                batch_reset_impl(mr);
                n = 0;
            }
        }
        Ok(true)
    })?;
    Ok(n)
}
pub(crate) fn sift_rs_map_fold_dist_cells(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    pl: &CMapCellPlan,
) -> Result<(), SiftError> {
    unsafe {
        let (cdr, gr) = (cells.cube(), cells.gran());
        if pl.ncells == 0 {
            return Ok(());
        }
        if super::dist_direct::try_fold_dist_cells_direct_rs(mr, o, cells, pl)? {
            return Ok(());
        }
        let bound = mr.pb.aggs;
        let aggs = bound.as_slice();
        let nc = pl.ncells as usize;
        let pl_cells = opt_slice(pl.cells, nc);
        let nb = if cdr.bin_meas != 0 { SIFT_PAG_NBINS + 1 } else { 1 };
        let where_bm = mr.pb.where_bin_mask;
        let bcol_id = mr.pb.bcol;
        opt_slice_mut(mr.dist_seen, aggs.len()).fill(false);
        let (mut refs, mut bufs) = (Vec::new(), Vec::new());
        for j in 0..aggs.len() {
            let Some(DistGroup { agg, zval, ndist, cap, dict }) = next_dist_group(mr, o, aggs, j)? else {
                continue;
            };
            if mr.pb.bin_direct {
                let group: Vec<i32> = opt_slice(mr.dist_aggs, ndist).to_vec();
                let dist_aggs = mr.dist_aggs;
                let choose = |reads: &dyn Fn(&BoundAgg) -> bool| {
                    let chosen = group.iter().filter(|&&k| reads(&aggs[k as usize]));
                    opt_slice_mut(dist_aggs, aggs.len()).iter_mut().zip(chosen).map(|(to, &k)| *to = k).count()
                };
                let DistSource::List(d) = agg.dist else {
                    let mut handled = 0u64;
                    for &k in &group {
                        let bm = aggs[k as usize].bin_mask & 0x3F;
                        if bm == 0 || ((handled >> bm) & 1) != 0 {
                            continue;
                        }
                        handled |= 1u64 << bm;
                        let sub_ndist = choose(&|agg| agg.bin_mask & 0x3F == bm);
                        batch_reset_impl(mr);
                        let mut n = 0u32;
                        for ci in 0..nc {
                            let cell = cells.get(pl_cells[ci]);
                            let Some(value) = cell_value(cell, agg.dist, zval) else {
                                continue;
                            };
                            if cell_passes_bin_mask(cell, where_bm, bm) {
                                let cm = cell_rows(mr, pl, gr.ncells, ci);
                                n = push_dist_bin(mr, cell, dict.as_ref(), &[value], -1, sub_ndist as i32, cm, n)?;
                            }
                        }
                        if n > 0 {
                            emit_cells_impl(mr, sub_ndist as i32, n)?;
                        }
                    }
                    continue;
                };
                for b in 0..nb {
                    let sub_ndist = choose(&|agg| agg.reads_bin(b));
                    if sub_ndist == 0 {
                        continue;
                    }
                    batch_reset_impl(mr);
                    let mut n = 0u32;
                    refs.clear();
                    bufs.resize(nc, &[] as &[u8]);
                    let slot = d as usize * nb + b;
                    refs.extend(pl_cells[..nc].iter().map(|&i| cells.get(i).dist(slot)));
                    distinct_values_batch(gr, &refs, &mut bufs)?;
                    for ci in 0..nc {
                        let cell = cells.get(pl_cells[ci]);
                        if (refs[ci].mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                            continue;
                        }
                        let cm = cell_rows(mr, pl, gr.ncells, ci);
                        let nv = dist_values_buf_rs(
                            &*refs[ci],
                            bufs[ci].first(),
                            sift_pg_base::guard::opt_slice_mut(mr.dvals.0, cap as usize),
                        )?;
                        n = push_dist_bin(
                            mr,
                            cell,
                            dict.as_ref(),
                            opt_slice(mr.dvals.0, nv as usize),
                            -1,
                            sub_ndist as i32,
                            cm,
                            n,
                        )?;
                    }
                    if n > 0 {
                        emit_cells_impl(mr, sub_ndist as i32, n)?;
                    }
                }
                continue;
            }
            batch_reset_impl(mr);
            let mut n = 0u32;
            for ci in 0..nc {
                let cell = cells.get(pl_cells[ci]);
                let cm = cell_rows(mr, pl, gr.ncells, ci);
                if cell_nn_meas_zero(cell, agg.nn_meas) {
                    continue;
                }
                let DistSource::List(d) = agg.dist else {
                    let Some(value) = cell_value(cell, agg.dist, zval) else {
                        continue;
                    };
                    if bcol_id < 0 {
                        n = push_dist_bin(mr, cell, dict.as_ref(), &[value], -1, ndist as i32, cm, n)?;
                    } else {
                        let bins = cell.bins();
                        let mut left = cell.row_count;
                        for b in 0..=SIFT_PAG_NBINS {
                            let cnt = if b < SIFT_PAG_NBINS { u64::from(bins[b]) } else { left };
                            if b < SIFT_PAG_NBINS {
                                left = left.wrapping_sub(cnt);
                            }
                            if cnt > 0 {
                                n = push_dist_bin(mr, cell, dict.as_ref(), &[value], b as i32, ndist as i32, cm, n)?;
                            }
                        }
                    }
                    continue;
                };
                for b in 0..nb {
                    let rref = cell.dist(d as usize * nb + b);
                    if (rref.mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                        continue;
                    }
                    let nv =
                        dist_read_one_rs(gr, &*rref, sift_pg_base::guard::opt_slice_mut(mr.dvals.0, cap as usize))?;
                    let bcol = if bcol_id >= 0 { b as i32 } else { -1 };
                    n = push_dist_bin(
                        mr,
                        cell,
                        dict.as_ref(),
                        opt_slice(mr.dvals.0, nv as usize),
                        bcol,
                        ndist as i32,
                        cm,
                        n,
                    )?;
                }
            }
            if n > 0 {
                emit_cells_impl(mr, ndist as i32, n)?;
            }
        }
        mr.has_period_row = false;
        Ok(())
    }
}
fn kmap_fold_cell_rs(
    mr: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    rows: CellRows,
    mut n: u32,
) -> Result<u32, SiftError> {
    if mr.dim_ctx.kdim < 0 {
        return fold_cell_one_impl(mr, cell, rows.periods, n);
    }
    let mut kr = rows.kdim;
    loop {
        mr.dim_ctx.kdim_row = kr;
        n = fold_cell_one_impl(mr, cell, rows.periods, n)?;
        kr = if kr != 0 { sift_agg_map_dim_kdim_next(mr, kr) } else { 0 };
        if kr == 0 {
            break;
        }
    }
    Ok(n)
}
pub(crate) fn map_fold_cells_rs(
    mr: &mut CMapPreagg<'_>,
    cells: PreaggCells<'_>,
    pl: &CMapCellPlan,
) -> Result<(), SiftError> {
    unsafe {
        if pl.ncells == 0 {
            return Ok(());
        }
        let nc = pl.ncells as usize;
        let pl_cells = opt_slice(pl.cells, nc);
        let pl_mult = opt_slice(pl.mult, if pl.mult.is_null() { 0 } else { nc });
        let has_ldim = mr.dim_ctx.ldim >= 0;
        let mut n = 0u32;
        batch_reset_impl(mr);
        for (ci, &cell_idx) in pl_cells.iter().enumerate() {
            let cell = cells.get(cell_idx);
            let rows = cell_rows(mr, pl, cells.len(), ci);
            mr.scope_mult = pl_mult.get(ci).copied().unwrap_or(1);
            if has_ldim {
                let mut dr = rows.ldim;
                while dr != 0 {
                    mr.dim_ctx.ldim_row = dr;
                    n = kmap_fold_cell_rs(mr, cell, rows, n)?;
                    dr = sift_agg_map_dim_ldim_next(mr, dr);
                }
            } else {
                n = kmap_fold_cell_rs(mr, cell, rows, n)?;
            }
        }
        mr.scope_mult = 1;
        if n > 0 {
            emit_cells_impl(mr, 0, n)?;
        }
        mr.has_period_row = false;
        Ok(())
    }
}
