use super::mapped_elem_passes;
use super::{
    DIST_SRC_DIM, DIST_SRC_LIST, DIST_SRC_NONE, DIST_SRC_ZONE_CONST, SAGG_C_I32, SIFT_PAG_DIST_LIST_MAX,
    SIFT_PAG_DIST_PACKED_MAX, SIFT_PAG_NBINS, SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK, SIFT_PSCOPE_NONE,
    SPILL_MEMORY_CLASS, SVEC_I32, SVEC_I64, SVEC_STRVIEW, batch_reset_impl, dist_read_one_rs, dist_values_buf_rs,
    emit_cells_impl, fold_cell_one_impl, sift_agg_map_cell_notnull, sift_agg_map_dim_kdim_first,
    sift_agg_map_dim_kdim_next, sift_agg_map_dim_ldim_first, sift_agg_map_dim_ldim_next, sift_agg_scope_spec_scalable,
    sift_pg_map_chunk_cx, sift_pg_map_dist_batch_read,
};
use crate::common::{err_failed, result_to_status};
use crate::map::abi::{CMapCellPlan, CMapPreagg, budget_try_reserve, zone_const};
use crate::preagg::cells::CSiftPreaggMeasure;
use crate::preagg::dist::verify::elem_cell_passes_inner;
use crate::preagg::elem::dicts::put_dict_vals;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PREAGG_MAX_DIMS};
use crate::preagg::live::{CLiveDistRef, CLiveGran};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr, sift_agg_preagg_scope_cell_mult};
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_f2_agg::map_preagg::fold_cover::{map_bin_direct_counts, map_bin_mask_sum, map_group_dist_aggs};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::gateway::repalloc_checked;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_vec::VEC_LEN;
pub(crate) unsafe fn map_build_cell_plan_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gr: &CLiveGran,
    pl: &mut CMapCellPlan,
) -> Result<bool, SiftError> {
    unsafe {
        let mr = &mut *m;
        let spec = &*mr.spec;
        let u = &*mr.u;
        let cdr = &*cd;
        let has_weights = !spec.scope_weights.is_null();
        let has_ldim = mr.dim_ctx.ldim >= 0;
        let has_kdim = mr.dim_ctx.kdim >= 0;
        let nalloc = u64::from(gr.ncells.max(1));
        let base_bytes = nalloc * 4 * (1 + u64::from(has_kdim) + u64::from(has_weights) + u64::from(has_ldim))
            + if mr.use_month_cells { u64::from(gr.ncells + 1) * 4 } else { 0 };
        pl.reserved = 0;
        if !budget_try_reserve(u.budget.cast(), SPILL_MEMORY_CLASS as usize, base_bytes) {
            return Ok(false);
        }
        pl.reserved = base_bytes;
        pl.cells = palloc_aligned_in_checked(ptr::null_mut::<HostMemCtx>(), base_bytes as usize, 4, false)?.cast();
        pl.ncells = 0;
        let nalloc_u = nalloc as usize;
        let mut next = pl.cells.add(nalloc_u);
        let mut column = |enabled: bool| {
            if !enabled {
                return ptr::null_mut();
            }
            let start = next;
            next = next.add(nalloc_u);
            start
        };
        let kdim_first = column(has_kdim);
        pl.mult = column(has_weights);
        pl.ldim_first = column(has_ldim);
        pl.moff = if mr.use_month_cells { next } else { ptr::null_mut() };
        pl.mrows = ptr::null_mut();
        let scalable = !has_weights || sift_agg_scope_spec_scalable(spec.scope_weights.cast());
        let (mut mcap, mut mlen) = (0u32, 0u32);
        let csize = cdr.cell_size();
        let ps = &u.ps;
        let dims = if o.as_ref().is_some_and(|or| or.rows_pass) {
            &[]
        } else {
            opt_slice(mr.pb.eb.pred_dim, ps.npred.max(0) as usize)
        };
        let Some(ranges) = crate::preagg::elem::CellRanges::bind(cdr, ps.pred, dims) else {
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
            let dr = sift_agg_map_dim_ldim_first(m, gr.cells.cast());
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
        let mut month_cached = false;
        let mut last_month_key = 0i64;
        let mut last_month_ok = false;
        let mut last_cmatch = 0u32;
        let mut kdim_cache: [(i64, i64, u32); 256] = [(0, 0, u32::MAX); 256];
        let cells_sl = opt_slice_mut(pl.cells, nalloc_u);
        let mult_sl = opt_slice_mut(pl.mult, if has_weights { nalloc_u } else { 0 });
        let ldim_sl = opt_slice_mut(pl.ldim_first, if has_ldim { nalloc_u } else { 0 });
        let kdim_sl = opt_slice_mut(kdim_first, if has_kdim { nalloc_u } else { 0 });
        let moff_sl = opt_slice_mut(pl.moff, if use_month_cells { gr.ncells as usize + 1 } else { 0 });
        let mut kept = 0usize;
        let mut grp_ptr = gr.cells;
        for c in 0..gr.ncells {
            let grp = grp_ptr.cast::<CSiftPreaggGroupHdr>();
            grp_ptr = grp_ptr.add(csize);
            let gr_ref = &*grp;
            if gr_ref.row_count == 0
                || (key_eq_exact
                    && (((gr_ref.dim_null_mask >> key_eq_dim) & 1) != 0 || gr_ref.keys[key_eq_dim] != key_eq_code))
                || !ranges.passes(gr_ref)
            {
                continue;
            }
            if !mapped_elem_passes(mr, grp)? {
                continue;
            }
            if nn_dim >= 0 {
                if ((gr_ref.dim_null_mask >> (nn_dim as u32)) & 1) != 0 {
                    continue;
                }
            } else if nn_meas >= 0 && !sift_agg_map_cell_notnull(&mr.pb, cd, grp) {
                continue;
            }
            let w = if !has_scope {
                1u32
            } else if scope_can_cache {
                let sd = scope_dim as usize;
                if ((gr_ref.dim_null_mask >> sd) & 1) != 0 {
                    continue;
                }
                let sk = gr_ref.keys[sd];
                if scope_cached && sk == last_scope_key {
                    last_scope_w
                } else {
                    let nw = sift_agg_preagg_scope_cell_mult(ptr::addr_of!(mr.pb.scope), cd, mr.pb.dict.as_ptr(), grp);
                    scope_cached = true;
                    last_scope_key = sk;
                    last_scope_w = nw;
                    nw
                }
            } else {
                sift_agg_preagg_scope_cell_mult(ptr::addr_of!(mr.pb.scope), cd, mr.pb.dict.as_ptr(), grp)
            };
            if w == 0 {
                continue;
            }
            if elem_fast_only {
                if key_dim >= 0 && ((gr_ref.dim_null_mask >> (key_dim as u32)) & 1) != 0 {
                    continue;
                }
            } else if !elem_cell_passes_inner(
                o,
                ps.pred,
                ranges.remaining,
                cd,
                mr.pb.dict.as_ptr(),
                grp,
                ptr::addr_of!(mr.pb.pbind).cast(),
                ptr::addr_of!(mr.pb.eb).cast(),
                mr.psets.cast(),
                key_dim,
                mr.pb.is_per_fact,
                mr.use_vq_cells,
            )? {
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
                if ((gr_ref.dim_null_mask >> ld) & 1) != 0 {
                    continue;
                }
                let lk = gr_ref.keys[ld];
                let r = if ldim_cached && lk == last_ldim_key {
                    last_ldim_row
                } else {
                    let nr = sift_agg_map_dim_ldim_first(m, grp);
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
                let mut cmatch = 1u32;
                if rmd >= 0 {
                    let rd = rmd as usize;
                    if ((gr_ref.dim_null_mask >> rd) & 1) != 0 {
                        continue;
                    }
                    let mk = gr_ref.keys[rd];
                    if month_cached && mk == last_month_key {
                        if !last_month_ok {
                            continue;
                        }
                        cmatch = last_cmatch;
                    } else {
                        let ok = crate::map::dim::sift_agg_map_cell_month_matches(m, cd, grp, &mut cmatch);
                        month_cached = true;
                        last_month_key = mk;
                        last_month_ok = ok;
                        last_cmatch = cmatch;
                        if !ok {
                            continue;
                        }
                    }
                } else if !crate::map::dim::sift_agg_map_cell_month_matches(m, cd, grp, &mut cmatch) {
                    continue;
                }
                if mlen + cmatch > mcap {
                    let ncap = (mcap * 2).max(mlen + cmatch).max(64);
                    if !budget_try_reserve(u.budget.cast(), SPILL_MEMORY_CLASS as usize, u64::from(ncap - mcap) * 4) {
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
                sift_pg_base::guard::copy_opt(mr.match_rows, pl.mrows.add(mlen as usize), cmatch as usize);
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
                let kr = if key_dim < 0 || ((gr_ref.dim_null_mask >> (key_dim as u32)) & 1) != 0 {
                    0u32
                } else if kdim_attr_dim >= 0 && ((gr_ref.dim_null_mask >> (kdim_attr_dim as u32)) & 1) != 0 {
                    0u32
                } else {
                    let kv = gr_ref.keys[key_dim as usize];
                    let av = if kdim_attr_dim >= 0 { gr_ref.keys[kdim_attr_dim as usize] } else { 0 };
                    let slot = ((kv as u64) ^ (av as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)) as usize & 255;
                    let entry = kdim_cache[slot];
                    if entry.2 != u32::MAX && entry.0 == kv && entry.1 == av {
                        entry.2
                    } else {
                        let r = sift_agg_map_dim_kdim_first(m, grp);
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
pub(super) unsafe fn cell_rows(m: *mut CMapPreagg, pl: &CMapCellPlan, ncells: u32, ci: usize) -> CellRows {
    unsafe {
        let mr = &*m;
        let ldim = if pl.ldim_first.is_null() { 0 } else { *pl.ldim_first.add(ci) };
        let kdim = if mr.dim_ctx.kdim < 0 { 0 } else { *pl.cells.add(ncells as usize + ci) };
        let periods = if pl.moff.is_null() {
            1
        } else {
            let moff = opt_slice(pl.moff, ci + 2);
            let start = moff[ci];
            let count = moff[ci + 1] - start;
            sift_pg_base::guard::copy_opt(pl.mrows.add(start as usize), mr.match_rows, count as usize);
            count
        };
        CellRows { ldim, kdim, periods }
    }
}
pub(super) unsafe fn for_each_cell_row(
    m: *mut CMapPreagg,
    rows: CellRows,
    mut f: impl FnMut(*mut CMapPreagg) -> bool,
) -> bool {
    unsafe {
        let mut dr = rows.ldim;
        loop {
            let mut kr = rows.kdim;
            (&mut *m).dim_ctx.ldim_row = dr;
            loop {
                let (use_mc, mrows) = {
                    let mr = &mut *m;
                    mr.dim_ctx.kdim_row = kr;
                    (
                        mr.use_month_cells,
                        opt_slice(mr.match_rows, if mr.use_month_cells { rows.periods as usize } else { 0 }),
                    )
                };
                for p in 0..rows.periods {
                    {
                        let mr = &mut *m;
                        mr.has_period_row = use_mc;
                        if use_mc {
                            mr.period_row = mrows[p as usize];
                        }
                    }
                    if !f(m) {
                        return false;
                    }
                }
                kr = if kr != 0 { sift_agg_map_dim_kdim_next(m, kr) } else { 0 };
                if kr == 0 {
                    break;
                }
            }
            dr = if dr != 0 { sift_agg_map_dim_ldim_next(m, dr) } else { 0 };
            if dr == 0 {
                break;
            }
        }
        true
    }
}
pub(super) unsafe fn build_dist_vtypes(mr: &CMapPreagg, naggs: usize) -> Vec<u32> {
    unsafe {
        let aggs = &(&*mr.spec).calls[..naggs];
        opt_slice(mr.pb.dist_str, naggs)
            .iter()
            .zip(aggs.iter())
            .map(|(&is_str, agg)| {
                if is_str {
                    SVEC_STRVIEW
                } else if agg_class_for_oid(agg.arg.typid) == SAGG_C_I32 {
                    SVEC_I32
                } else {
                    SVEC_I64
                }
            })
            .collect()
    }
}
pub(super) struct DistGroupPrep {
    pub(super) mode: u8,
    pub(super) d: i32,
    pub(super) is_str: bool,
    pub(super) nn_meas: i32,
    pub(super) zval: i64,
    pub(super) ndist: usize,
    pub(super) cap: u32,
}
pub(super) unsafe fn prepare_dist_group(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    j: usize,
    naggs: usize,
    vtypes: &[u32],
    nn_meas_by_agg: &[i32],
) -> Result<Option<DistGroupPrep>, SiftError> {
    Ok(unsafe {
        let mr = &mut *m;
        let dist_modes = opt_slice(mr.pb.dist_mode, naggs);
        let dist_seen = opt_slice_mut(mr.dist_seen, naggs);
        let mode = dist_modes[j];
        if mode == DIST_SRC_NONE || dist_seen[j] {
            return Ok(None);
        }
        let dists = opt_slice(mr.pb.dist, naggs);
        let dist_strs = opt_slice(mr.pb.dist_str, naggs);
        let d = dists[j];
        let is_str = dist_strs[j];
        let nn_meas = nn_meas_by_agg[j];
        let mut zval = 0i64;
        if mode == DIST_SRC_ZONE_CONST {
            let or = &*o;
            let gd_nrows = u32::from((*or.gd).nrows);
            let dz = opt_slice(mr.pb.dist_zones, naggs);
            let zp = dz[j].add(or.g as usize);
            let Some(value) = zone_const(&*zp, gd_nrows) else { return Ok(None) };
            zval = value;
        }
        mr.dv = sift_pg_agg_exec::CSiftVec::from_parts(sift_pg_agg_exec::CSiftVecParts {
            r#type: vtypes[j],
            ..mr.dv.parts()
        })?;
        let ndist = map_group_dist_aggs(
            j,
            dist_modes,
            dists,
            dist_strs,
            nn_meas_by_agg,
            vtypes,
            dist_seen,
            opt_slice_mut(mr.dist_aggs, naggs),
        );
        let mut cap = 0u32;
        if mode == DIST_SRC_LIST {
            cap = if is_str {
                mr.pb.ddict[d as usize].d.n.max(SIFT_PAG_DIST_LIST_MAX as u32)
            } else {
                SIFT_PAG_DIST_PACKED_MAX
            };
            let m_cx = sift_pg_map_chunk_cx(m.cast());
            crate::preagg::dist::verify::sift_agg_preagg_dist_dvals_grow(m_cx, &mut mr.dvals, &mut mr.dvals_cap, cap)?;
        }
        Some(DistGroupPrep { mode, d, is_str, nn_meas, zval, ndist, cap })
    })
}
pub(super) unsafe fn cell_nn_meas_zero(grp: *const CSiftPreaggGroupHdr, nn_meas: i32) -> bool {
    if nn_meas < 0 {
        return false;
    }
    unsafe { (&*grp.cast::<u8>().add(144 + (nn_meas as usize) * 48).cast::<CSiftPreaggMeasure>()).count_nonnull == 0 }
}
pub(super) unsafe fn cell_passes_bin_mask(
    grp: *const CSiftPreaggGroupHdr,
    nmeasures: u8,
    where_bin_mask: u8,
    bm: u8,
) -> bool {
    unsafe {
        let gr = &*grp;
        let bins = &*grp.cast::<u8>().add(144 + (nmeasures as usize) * 48).cast::<[u32; 5]>();
        let Some((bcnt, _)) = map_bin_direct_counts(bins, gr.row_count, where_bin_mask) else {
            return false;
        };
        map_bin_mask_sum(&bcnt, bm) > 0
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn push_dist_bin(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    dict: *const CSiftKeyDict,
    values: &[i64],
    bin: c_int,
    ndist: c_int,
    rows: CellRows,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    unsafe {
        for_each_cell_row(m, rows, |m| {
            let mut rest = values;
            while !rest.is_empty() {
                let (vals, tail) = rest.split_at(rest.len().min(VEC_LEN - n as usize));
                let end = n + vals.len() as u32;
                for r in n..end {
                    crate::map_helpers::map_cell_dims_rs(m, grp, r, err);
                    if err_failed(err) {
                        return false;
                    }
                    if bin >= 0 {
                        crate::map_helpers::map_bin_value_rs(m, cd, bin, r);
                    }
                }
                let put = put_dict_vals(&(&*m).dv, dict, vals, n as usize);
                if result_to_status(err, put) != SiftStatus::Ok {
                    return false;
                }
                (n, rest) = (end, tail);
                if (n as usize) == VEC_LEN {
                    emit_cells_impl(m, ndist, n, err);
                    if err_failed(err) {
                        n = 0;
                        return false;
                    }
                    batch_reset_impl(m);
                    n = 0;
                }
            }
            true
        });
        n
    }
}
pub(crate) unsafe fn sift_rs_map_fold_dist_cells(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    plan: *const CMapCellPlan,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let result = (|| -> Result<(), SiftError> {
            if m.is_null() || cd.is_null() || gran.is_null() || plan.is_null() {
                return Ok(());
            }
            {
                let pl = &*plan;
                if pl.ncells == 0 {
                    return Ok(());
                }
                if super::dist_direct::try_fold_dist_cells_direct_rs(m, o, cd, gran, pl, err) {
                    return Ok(());
                }
                let mr = &mut *m;
                let gr = &*gran;
                let cdr = &*cd;
                let naggs = (&*mr.spec).calls.len();
                let nc = pl.ncells as usize;
                let pl_cells = opt_slice(pl.cells, nc);
                let nb = if cdr.bin_meas != 0 { SIFT_PAG_NBINS + 1 } else { 1 };
                let csize = cdr.cell_size();
                let vtypes = build_dist_vtypes(mr, naggs);
                let nn_meas_by_agg = opt_slice(mr.pb.dist_nn_meas, naggs);
                let bin_masks = opt_slice(mr.pb.bin_mask, if mr.pb.bin_direct { naggs } else { 0 });
                let where_bm = mr.pb.where_bin_mask;
                let bcol_id = mr.pb.bcol;
                opt_slice_mut(mr.dist_seen, naggs).fill(false);
                let (mut refs, mut bufs) = (Vec::new(), Vec::new());
                let push_bin = |grp: *const CSiftPreaggGroupHdr,
                                dict: *const CSiftKeyDict,
                                vals: &[i64],
                                bin: c_int,
                                nd: c_int,
                                cm: CellRows,
                                n: u32|
                 -> u32 { push_dist_bin(m, cd, grp, dict, vals, bin, nd, cm, n, err) };
                for j in 0..naggs {
                    let Some(DistGroupPrep { mode, d, is_str, nn_meas, zval, ndist, cap }) =
                        prepare_dist_group(m, o, j, naggs, &vtypes, nn_meas_by_agg)?
                    else {
                        continue;
                    };
                    let cell_grp =
                        |ci: usize| gr.cells.add((pl_cells[ci] as usize) * csize).cast::<CSiftPreaggGroupHdr>();
                    let dim_dict_and_val = |grp: &CSiftPreaggGroupHdr| {
                        let dict = if mode == DIST_SRC_DIM && is_str {
                            ptr::addr_of!((&*m).pb.dict[d as usize])
                        } else {
                            ptr::null()
                        };
                        let val = if mode == DIST_SRC_DIM { grp.keys[d as usize] } else { zval };
                        (dict, val)
                    };
                    if mr.pb.bin_direct {
                        let group_aggs: Vec<i32> = opt_slice(mr.dist_aggs, ndist).to_vec();
                        let dist_aggs = opt_slice_mut(mr.dist_aggs, naggs);
                        if mode != DIST_SRC_LIST {
                            let mut handled = 0u64;
                            for &ga in &group_aggs {
                                let bm = bin_masks[ga as usize] & 0x3F;
                                if bm == 0 || ((handled >> bm) & 1) != 0 {
                                    continue;
                                }
                                handled |= 1u64 << bm;
                                let mut sub_ndist = 0usize;
                                for &ga2 in &group_aggs {
                                    if (bin_masks[ga2 as usize] & 0x3F) == bm {
                                        dist_aggs[sub_ndist] = ga2;
                                        sub_ndist += 1;
                                    }
                                }
                                if sub_ndist == 0 {
                                    continue;
                                }
                                batch_reset_impl(m);
                                let mut n = 0u32;
                                for ci in 0..nc {
                                    let grp = cell_grp(ci);
                                    let gr_ref = &*grp;
                                    if mode == DIST_SRC_DIM && ((gr_ref.dim_null_mask >> (d as u32)) & 1) != 0 {
                                        continue;
                                    }
                                    if cell_passes_bin_mask(grp, cdr.nmeasures, where_bm, bm) {
                                        let cm = cell_rows(m, pl, gr.ncells, ci);
                                        let (dict, val) = dim_dict_and_val(gr_ref);
                                        n = push_bin(grp, dict, &[val], -1, sub_ndist as i32, cm, n);
                                        if err_failed(err) {
                                            return Ok(());
                                        }
                                    }
                                }
                                if n > 0 {
                                    emit_cells_impl(m, sub_ndist as i32, n, err);
                                    if err_failed(err) {
                                        return Ok(());
                                    }
                                }
                            }
                            continue;
                        }
                        let mut umask = 0u8;
                        for &ga in &group_aggs {
                            umask |= bin_masks[ga as usize];
                        }
                        for b in 0..nb {
                            if ((umask >> b) & 1) == 0 {
                                continue;
                            }
                            let mut sub_ndist = 0usize;
                            for &ga in &group_aggs {
                                if ((bin_masks[ga as usize] >> b) & 1) != 0 {
                                    dist_aggs[sub_ndist] = ga;
                                    sub_ndist += 1;
                                }
                            }
                            if sub_ndist == 0 {
                                continue;
                            }
                            batch_reset_impl(m);
                            let mut n = 0u32;
                            refs.resize(nc, ptr::null::<CLiveDistRef>());
                            bufs.resize(nc, ptr::null::<u8>());
                            let slot = d as usize * nb + b;
                            let offset = cdr.dist_offset(slot);
                            for (ci, rslot) in refs.iter_mut().enumerate() {
                                let grp = gr.cells.add((pl_cells[ci] as usize) * csize);
                                *rslot = grp.add(offset).cast::<CLiveDistRef>();
                            }
                            crate::common::or_err(
                                err,
                                sift_pg_map_dist_batch_read(gran, refs.as_ptr(), nc as i32, bufs.as_mut_ptr()),
                                (),
                            );
                            if err_failed(err) {
                                return Ok(());
                            }
                            for ci in 0..nc {
                                let grp = cell_grp(ci);
                                if ((&*refs[ci]).mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                                    continue;
                                }
                                let cm = cell_rows(m, pl, gr.ncells, ci);
                                let (dvals, dict) = {
                                    let mr = &*m;
                                    (
                                        mr.dvals,
                                        if is_str { ptr::addr_of!(mr.pb.ddict[d as usize]) } else { ptr::null() },
                                    )
                                };
                                let nv = dist_values_buf_rs(refs[ci], bufs[ci], dvals, cap, err);
                                if err_failed(err) {
                                    return Ok(());
                                }
                                n = push_dist_bin(
                                    m,
                                    cd,
                                    grp,
                                    dict,
                                    opt_slice(dvals, nv as usize),
                                    -1,
                                    sub_ndist as i32,
                                    cm,
                                    n,
                                    err,
                                );
                                if err_failed(err) {
                                    return Ok(());
                                }
                            }
                            if n > 0 {
                                emit_cells_impl(m, sub_ndist as i32, n, err);
                                if err_failed(err) {
                                    return Ok(());
                                }
                            }
                        }
                        continue;
                    }
                    batch_reset_impl(m);
                    let mut n = 0u32;
                    for ci in 0..nc {
                        let grp = cell_grp(ci);
                        let gr_ref = &*grp;
                        let cm = cell_rows(m, pl, gr.ncells, ci);
                        if cell_nn_meas_zero(grp, nn_meas) {
                            continue;
                        }
                        if mode != DIST_SRC_LIST {
                            if mode == DIST_SRC_DIM && ((gr_ref.dim_null_mask >> (d as u32)) & 1) != 0 {
                                continue;
                            }
                            let (dict, val) = dim_dict_and_val(gr_ref);
                            if bcol_id < 0 {
                                n = push_bin(grp, dict, &[val], -1, ndist as i32, cm, n);
                            } else {
                                let bins =
                                    &*grp.cast::<u8>().add(144 + (cdr.nmeasures as usize) * 48).cast::<[u32; 5]>();
                                let mut left = gr_ref.row_count;
                                for b in 0..=SIFT_PAG_NBINS {
                                    let cnt = if b < SIFT_PAG_NBINS { u64::from(bins[b]) } else { left };
                                    if b < SIFT_PAG_NBINS {
                                        left = left.wrapping_sub(cnt);
                                    }
                                    if cnt > 0 {
                                        n = push_bin(grp, dict, &[val], b as i32, ndist as i32, cm, n);
                                        if err_failed(err) {
                                            return Ok(());
                                        }
                                    }
                                }
                            }
                            if err_failed(err) {
                                return Ok(());
                            }
                        } else {
                            for b in 0..nb {
                                let slot = if cdr.bin_meas != 0 { (d as usize) * 6 + b } else { d as usize };
                                let rref = grp.cast::<u8>().add(cdr.dist_offset(slot)).cast::<CLiveDistRef>();
                                if ((&*rref).mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                                    continue;
                                }
                                let (dvals, dict) = {
                                    let mr = &*m;
                                    (
                                        mr.dvals,
                                        if is_str { ptr::addr_of!(mr.pb.ddict[d as usize]) } else { ptr::null() },
                                    )
                                };
                                let nv = dist_read_one_rs(gran, rref, dvals, cap, err);
                                if err_failed(err) {
                                    return Ok(());
                                }
                                let bcol = if bcol_id >= 0 { b as i32 } else { -1 };
                                n = push_bin(grp, dict, opt_slice(dvals, nv as usize), bcol, ndist as i32, cm, n);
                                if err_failed(err) {
                                    return Ok(());
                                }
                            }
                        }
                    }
                    if n > 0 {
                        emit_cells_impl(m, ndist as i32, n, err);
                        if err_failed(err) {
                            return Ok(());
                        }
                    }
                }
                (&mut *m).has_period_row = false;
            }
            Ok(())
        })();
        crate::common::or_err(err, result, ())
    }
}
unsafe fn kmap_fold_cell_rs(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    rows: CellRows,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    unsafe {
        if (&*m).dim_ctx.kdim < 0 {
            return fold_cell_one_impl(m, cd, grp, rows.periods, n, err);
        }
        let mut kr = rows.kdim;
        loop {
            (&mut *m).dim_ctx.kdim_row = kr;
            n = fold_cell_one_impl(m, cd, grp, rows.periods, n, err);
            if err_failed(err) {
                return n;
            }
            kr = if kr != 0 { sift_agg_map_dim_kdim_next(m, kr) } else { 0 };
            if kr == 0 {
                break;
            }
        }
        n
    }
}
pub(crate) unsafe fn map_fold_cells_rs(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    plan: *const CMapCellPlan,
    err: *mut SiftErrBuf,
) {
    if m.is_null() || cd.is_null() || gran.is_null() || plan.is_null() {
        return;
    }
    unsafe {
        let pl = &*plan;
        if pl.ncells == 0 {
            return;
        }
        let gr = &*gran;
        let nc = pl.ncells as usize;
        let pl_cells = opt_slice(pl.cells, nc);
        let pl_mult = opt_slice(pl.mult, if pl.mult.is_null() { 0 } else { nc });
        let csize = (&*cd).cell_size();
        let has_ldim = (&*m).dim_ctx.ldim >= 0;
        let mut n = 0u32;
        batch_reset_impl(m);
        for (ci, &cell_idx) in pl_cells.iter().enumerate() {
            let grp = gr.cells.add((cell_idx as usize) * csize).cast::<CSiftPreaggGroupHdr>();
            let rows = cell_rows(m, pl, gr.ncells, ci);
            (&mut *m).scope_mult = pl_mult.get(ci).copied().unwrap_or(1);
            if has_ldim {
                let mut dr = rows.ldim;
                while dr != 0 {
                    (&mut *m).dim_ctx.ldim_row = dr;
                    n = kmap_fold_cell_rs(m, cd, grp, rows, n, err);
                    if err_failed(err) {
                        (&mut *m).scope_mult = 1;
                        return;
                    }
                    dr = sift_agg_map_dim_ldim_next(m, dr);
                }
            } else {
                n = kmap_fold_cell_rs(m, cd, grp, rows, n, err);
                if err_failed(err) {
                    (&mut *m).scope_mult = 1;
                    return;
                }
            }
        }
        (&mut *m).scope_mult = 1;
        if n > 0 {
            emit_cells_impl(m, 0, n, err);
        }
        (&mut *m).has_period_row = false;
    }
}
