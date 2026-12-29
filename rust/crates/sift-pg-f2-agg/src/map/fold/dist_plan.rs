use super::{
    DIST_SRC_DIM, DIST_SRC_LIST, DIST_SRC_NONE, DIST_SRC_ZONE_CONST, SAGG_C_I32,
    SIFT_PAG_DIST_LIST_MAX, SIFT_PAG_DIST_PACKED_MAX, SIFT_PAG_NBINS, SIFT_PDIST_EMPTY,
    SIFT_PDIST_MODE_MASK, SPILL_MEMORY_CLASS, SVEC_I32, SVEC_I64, SVEC_STRVIEW, batch_reset_impl,
    dist_read_one_rs, dist_values_buf_rs, emit_cells_impl, fold_cell_one_impl, map_cell_weight,
    sift_agg_map_dim_kdim_first, sift_agg_map_dim_kdim_next, sift_agg_map_dim_ldim_first,
    sift_agg_map_dim_ldim_next, sift_agg_scope_spec_scalable, sift_pg_map_chunk_cx,
    sift_pg_map_dist_batch_read,
};
use crate::common::{err_failed, host_alloc_in, host_realloc_ptr};
use crate::map::abi::{CMapCellPlan, CMapPreagg, budget_try_reserve, zone_const};
use crate::preagg::cells::CSiftPreaggMeasure;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::live::{CLiveDistRef, CLiveGran};
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_f2_agg::map_preagg::fold_cover::{
    map_bin_direct_counts, map_bin_mask_sum, map_group_dist_aggs,
};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_vec::VEC_LEN;
pub(crate) unsafe fn map_build_cell_plan_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gr: &CLiveGran,
    pl: &mut CMapCellPlan,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let has_weights = !(*mr.spec).scope_weights.is_null();
        let has_ldim = mr.dim_ctx.ldim >= 0;
        let has_kdim = mr.dim_ctx.kdim >= 0;
        let nalloc = u64::from(gr.ncells.max(1));
        let base_bytes =
            nalloc * 4 * (1 + u64::from(has_kdim) + u64::from(has_weights) + u64::from(has_ldim))
                + if mr.use_month_cells {
                    u64::from(gr.ncells + 1) * 4
                } else {
                    0
                };
        pl.reserved = 0;
        if !budget_try_reserve(
            (*mr.u).budget.cast(),
            SPILL_MEMORY_CLASS as usize,
            base_bytes,
        ) {
            return false;
        }
        pl.reserved = base_bytes;
        pl.cells =
            host_alloc_in(ptr::null_mut::<HostMemCtx>(), base_bytes as usize, 4, false).cast();
        if pl.cells.is_null() {
            return false;
        }
        pl.ncells = 0;
        let mut next = pl.cells.add(nalloc as usize);
        let mut column = |enabled: bool| {
            if !enabled {
                return ptr::null_mut();
            }
            let start = next;
            next = next.add(nalloc as usize);
            start
        };
        let kdim_first = column(has_kdim);
        pl.mult = column(has_weights);
        pl.ldim_first = column(has_ldim);
        pl.moff = if mr.use_month_cells {
            next
        } else {
            ptr::null_mut()
        };
        pl.mrows = ptr::null_mut();
        let scalable =
            !has_weights || sift_agg_scope_spec_scalable((*mr.spec).scope_weights.cast());
        let (mut mcap, mut mlen) = (0u32, 0u32);
        let csize = (*cd).cell_size();
        let ps = &(*mr.u).ps;
        let dims = if !o.is_null() && (*o).rows_pass {
            &[]
        } else {
            opt_slice(mr.pb.eb.pred_dim, ps.npred.max(0) as usize)
        };
        let Some(ranges) = crate::preagg::elem::CellRanges::bind(&*cd, ps.pred, dims) else {
            if !pl.moff.is_null() {
                *pl.moff = 0;
            }
            return true;
        };
        let key_eq_exact = mr.pb.key_eq_exact;
        let key_eq_dim = mr.pb.key_dim as usize;
        let key_eq_code = i64::from(mr.pb.key_eq_code);
        let mut kept = 0usize;
        for c in 0..gr.ncells {
            let grp = gr
                .cells
                .add((c as usize) * csize)
                .cast::<CSiftPreaggGroupHdr>();
            if (*grp).row_count == 0
                || (key_eq_exact
                    && ((((*grp).dim_null_mask >> key_eq_dim) & 1) != 0
                        || (*grp).keys[key_eq_dim] != key_eq_code))
                || !ranges.passes(&*grp)
            {
                continue;
            }
            let w = map_cell_weight(m, o, cd, grp, ranges.remaining);
            if w == 0 {
                continue;
            }
            if w > 1 && !scalable {
                return false;
            }
            let mut dr = 0u32;
            if has_ldim {
                dr = sift_agg_map_dim_ldim_first(m, grp);
                if dr == 0 {
                    continue;
                }
            }
            if mr.use_month_cells {
                let mut cmatch = 1u32;
                if !crate::map::dim::sift_agg_map_cell_month_matches(m, cd, grp, &mut cmatch) {
                    continue;
                }
                if mlen + cmatch > mcap {
                    let ncap = (mcap * 2).max(mlen + cmatch).max(64);
                    if !budget_try_reserve(
                        (*mr.u).budget.cast(),
                        SPILL_MEMORY_CLASS as usize,
                        u64::from(ncap - mcap) * 4,
                    ) {
                        return false;
                    }
                    pl.reserved += u64::from(ncap - mcap) * 4;
                    mcap = ncap;
                    pl.mrows = if pl.mrows.is_null() {
                        host_alloc_in(ptr::null_mut::<HostMemCtx>(), (mcap as usize) * 4, 4, false)
                    } else {
                        host_realloc_ptr(pl.mrows.cast(), (mcap as usize) * 4)
                    }
                    .cast::<u32>();
                    if pl.mrows.is_null() {
                        return false;
                    }
                }
                *pl.moff.add(kept) = mlen;
                ptr::copy_nonoverlapping(
                    mr.match_rows,
                    pl.mrows.add(mlen as usize),
                    cmatch as usize,
                );
                mlen += cmatch;
            }
            let idx = kept;
            if has_weights {
                *pl.mult.add(idx) = w;
            }
            if has_ldim {
                *pl.ldim_first.add(idx) = dr;
            }
            if has_kdim {
                *kdim_first.add(idx) = sift_agg_map_dim_kdim_first(m, grp);
            }
            *pl.cells.add(idx) = c;
            kept += 1;
        }
        pl.ncells = kept as u32;
        if !pl.moff.is_null() {
            *pl.moff.add(pl.ncells as usize) = mlen;
        }
        true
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
        let ldim = if pl.ldim_first.is_null() {
            0
        } else {
            *pl.ldim_first.add(ci)
        };
        let kdim = if (*m).dim_ctx.kdim < 0 {
            0
        } else {
            *pl.cells.add(ncells as usize + ci)
        };
        let periods = if pl.moff.is_null() {
            1
        } else {
            let start = *pl.moff.add(ci);
            let count = *pl.moff.add(ci + 1) - start;
            ptr::copy_nonoverlapping(
                pl.mrows.add(start as usize),
                (*m).match_rows,
                count as usize,
            );
            count
        };
        CellRows {
            ldim,
            kdim,
            periods,
        }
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
            (*m).dim_ctx.ldim_row = dr;
            loop {
                (*m).dim_ctx.kdim_row = kr;
                for p in 0..rows.periods {
                    (*m).has_period_row = (*m).use_month_cells;
                    if (*m).use_month_cells {
                        (*m).period_row = *(*m).match_rows.add(p as usize);
                    }
                    if !f(m) {
                        return false;
                    }
                }
                kr = if kr != 0 {
                    sift_agg_map_dim_kdim_next(m, kr)
                } else {
                    0
                };
                if kr == 0 {
                    break;
                }
            }
            dr = if dr != 0 {
                sift_agg_map_dim_ldim_next(m, dr)
            } else {
                0
            };
            if dr == 0 {
                break;
            }
        }
        true
    }
}
pub(super) unsafe fn build_dist_vtypes(mr: &CMapPreagg, naggs: usize) -> Vec<u32> {
    unsafe {
        let mut vtypes = vec![0u32; naggs];
        for (k, &is_str) in opt_slice(mr.pb.dist_str, naggs).iter().enumerate() {
            vtypes[k] = if is_str {
                SVEC_STRVIEW
            } else if agg_class_for_oid((*(*mr.spec).agg.add(k)).arg.typid) == SAGG_C_I32 {
                SVEC_I32
            } else {
                SVEC_I64
            };
        }
        vtypes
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
) -> Option<DistGroupPrep> {
    unsafe {
        let mr = &mut *m;
        let mode = *mr.pb.dist_mode.add(j);
        if mode == DIST_SRC_NONE || *mr.dist_seen.add(j) {
            return None;
        }
        let d = *mr.pb.dist.add(j);
        let is_str = *mr.pb.dist_str.add(j);
        let nn_meas = nn_meas_by_agg[j];
        let mut zval = 0i64;
        if mode == DIST_SRC_ZONE_CONST {
            let gd_nrows = u32::from((*(*o).gd).nrows);
            let zp = (*mr.pb.dist_zones.add(j)).add((*o).g as usize);
            zval = zone_const(&*zp, gd_nrows)?;
        }
        mr.dv.r#type = vtypes[j];
        let ndist = map_group_dist_aggs(
            j,
            opt_slice(mr.pb.dist_mode, naggs),
            opt_slice(mr.pb.dist, naggs),
            opt_slice(mr.pb.dist_str, naggs),
            nn_meas_by_agg,
            vtypes,
            opt_slice_mut(mr.dist_seen, naggs),
            opt_slice_mut(mr.dist_aggs, naggs),
        );
        let mut cap = 0u32;
        if mode == DIST_SRC_LIST {
            cap = if is_str {
                mr.pb.ddict[d as usize]
                    .d
                    .n
                    .max(SIFT_PAG_DIST_LIST_MAX as u32)
            } else {
                SIFT_PAG_DIST_PACKED_MAX
            };
            let m_cx = sift_pg_map_chunk_cx(m.cast());
            crate::preagg::dist::verify::sift_agg_preagg_dist_dvals_grow(
                m_cx,
                &mut mr.dvals,
                &mut mr.dvals_cap,
                cap,
            );
        }
        Some(DistGroupPrep {
            mode,
            d,
            is_str,
            nn_meas,
            zval,
            ndist,
            cap,
        })
    }
}
pub(super) unsafe fn cell_nn_meas_zero(grp: *const CSiftPreaggGroupHdr, nn_meas: i32) -> bool {
    if nn_meas < 0 {
        return false;
    }
    unsafe {
        let pm = grp
            .cast::<u8>()
            .add(144 + (nn_meas as usize) * 48)
            .cast::<CSiftPreaggMeasure>();
        (*pm).count_nonnull == 0
    }
}
pub(super) unsafe fn cell_passes_bin_mask(
    grp: *const CSiftPreaggGroupHdr,
    nmeasures: u8,
    where_bin_mask: u8,
    bm: u8,
) -> bool {
    unsafe {
        let bins = &*grp
            .cast::<u8>()
            .add(144 + (nmeasures as usize) * 48)
            .cast::<[u32; 5]>();
        let Some((bcnt, _)) = map_bin_direct_counts(bins, (*grp).row_count, where_bin_mask) else {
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
            for &val in values {
                crate::map_helpers::map_cell_dims_rs(m, grp, n, err);
                if err_failed(err) {
                    return false;
                }
                if bin >= 0 {
                    crate::map_helpers::map_bin_value_rs(m, cd, bin, n);
                }
                crate::preagg::elem::dicts::sift_agg_preagg_dict_str_vec(
                    &mut (*m).dv,
                    dict,
                    val,
                    n,
                );
                n += 1;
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
    if m.is_null() || cd.is_null() || gran.is_null() || plan.is_null() {
        return;
    }
    unsafe {
        let pl = &*plan;
        if pl.ncells == 0 {
            return;
        }
        if super::dist_direct::try_fold_dist_cells_direct_rs(m, o, cd, gran, pl, err) {
            return;
        }
        let mr = &mut *m;
        let cdr = &*cd;
        let naggs = (*mr.spec).naggs.max(0) as usize;
        let nb = if cdr.bin_meas != 0 {
            SIFT_PAG_NBINS + 1
        } else {
            1
        };
        let csize = cdr.cell_size();
        let vtypes = build_dist_vtypes(mr, naggs);
        let nn_meas_by_agg = opt_slice(mr.pb.dist_nn_meas, naggs);
        opt_slice_mut(mr.dist_seen, naggs).fill(false);
        let (mut refs, mut bufs) = (Vec::new(), Vec::new());
        let push_bin =
            |grp: *const CSiftPreaggGroupHdr,
             dict: *const CSiftKeyDict,
             vals: &[i64],
             bin: c_int,
             nd: c_int,
             cm: CellRows,
             n: u32|
             -> u32 { push_dist_bin(m, cd, grp, dict, vals, bin, nd, cm, n, err) };
        for j in 0..naggs {
            let Some(DistGroupPrep {
                mode,
                d,
                is_str,
                nn_meas,
                zval,
                ndist,
                cap,
            }) = prepare_dist_group(m, o, j, naggs, &vtypes, nn_meas_by_agg)
            else {
                continue;
            };
            let cell_grp = |ci: usize| {
                (*gran)
                    .cells
                    .add((*pl.cells.add(ci) as usize) * csize)
                    .cast::<CSiftPreaggGroupHdr>()
            };
            let dim_dict_and_val = |grp: *const CSiftPreaggGroupHdr| {
                let dict = if mode == DIST_SRC_DIM && is_str {
                    ptr::addr_of!((*m).pb.dict[d as usize])
                } else {
                    ptr::null()
                };
                let val = if mode == DIST_SRC_DIM {
                    (*grp).keys[d as usize]
                } else {
                    zval
                };
                (dict, val)
            };
            if mr.pb.bin_direct {
                let group_aggs: Vec<i32> = opt_slice(mr.dist_aggs, ndist).to_vec();
                if mode != DIST_SRC_LIST {
                    let mut handled = 0u64;
                    for &ga in &group_aggs {
                        let bm = *mr.pb.bin_mask.add(ga as usize) & 0x3F;
                        if bm == 0 || ((handled >> bm) & 1) != 0 {
                            continue;
                        }
                        handled |= 1u64 << bm;
                        let mut sub_ndist = 0usize;
                        for &ga2 in &group_aggs {
                            if (*mr.pb.bin_mask.add(ga2 as usize) & 0x3F) == bm {
                                *mr.dist_aggs.add(sub_ndist) = ga2;
                                sub_ndist += 1;
                            }
                        }
                        if sub_ndist == 0 {
                            continue;
                        }
                        batch_reset_impl(m);
                        let mut n = 0u32;
                        for ci in 0..(pl.ncells as usize) {
                            let grp = cell_grp(ci);
                            if mode == DIST_SRC_DIM
                                && (((*grp).dim_null_mask >> (d as u32)) & 1) != 0
                            {
                                continue;
                            }
                            if cell_passes_bin_mask(
                                grp,
                                cdr.nmeasures,
                                (*m).pb.where_bin_mask,
                                bm,
                            ) {
                                let cm = cell_rows(m, pl, (*gran).ncells, ci);
                                let (dict, val) = dim_dict_and_val(grp);
                                n = push_bin(grp, dict, &[val], -1, sub_ndist as i32, cm, n);
                                if err_failed(err) {
                                    return;
                                }
                            }
                        }
                        if n > 0 {
                            emit_cells_impl(m, sub_ndist as i32, n, err);
                            if err_failed(err) {
                                return;
                            }
                        }
                    }
                    continue;
                }
                let mut umask = 0u8;
                for &ga in &group_aggs {
                    umask |= *mr.pb.bin_mask.add(ga as usize);
                }
                for b in 0..nb {
                    if ((umask >> b) & 1) == 0 {
                        continue;
                    }
                    let mut sub_ndist = 0usize;
                    for &ga in &group_aggs {
                        if ((*mr.pb.bin_mask.add(ga as usize) >> b) & 1) != 0 {
                            *mr.dist_aggs.add(sub_ndist) = ga;
                            sub_ndist += 1;
                        }
                    }
                    if sub_ndist == 0 {
                        continue;
                    }
                    batch_reset_impl(m);
                    let mut n = 0u32;
                    let nc = pl.ncells as usize;
                    refs.resize(nc, ptr::null::<CLiveDistRef>());
                    bufs.resize(nc, ptr::null::<u8>());
                    let slot = d as usize * nb + b;
                    let offset = cdr.dist_offset(slot);
                    for (ci, rslot) in refs.iter_mut().enumerate() {
                        let grp = (*gran).cells.add((*pl.cells.add(ci) as usize) * csize);
                        *rslot = grp.add(offset).cast::<CLiveDistRef>();
                    }
                    sift_pg_map_dist_batch_read(
                        gran,
                        refs.as_ptr(),
                        nc as i32,
                        bufs.as_mut_ptr(),
                        err,
                    );
                    if err_failed(err) {
                        return;
                    }
                    for ci in 0..nc {
                        let grp = (*gran)
                            .cells
                            .add((*pl.cells.add(ci) as usize) * csize)
                            .cast::<CSiftPreaggGroupHdr>();
                        if ((*refs[ci]).mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                            continue;
                        }
                        let cm = cell_rows(m, pl, (*gran).ncells, ci);
                        let nv = dist_values_buf_rs(refs[ci], bufs[ci], (*m).dvals, cap, err);
                        if err_failed(err) {
                            return;
                        }
                        let dict = if is_str {
                            ptr::addr_of!((*m).pb.ddict[d as usize])
                        } else {
                            ptr::null()
                        };
                        n = push_dist_bin(
                            m,
                            cd,
                            grp,
                            dict,
                            opt_slice((*m).dvals, nv as usize),
                            -1,
                            sub_ndist as i32,
                            cm,
                            n,
                            err,
                        );
                        if err_failed(err) {
                            return;
                        }
                    }
                    if n > 0 {
                        emit_cells_impl(m, sub_ndist as i32, n, err);
                        if err_failed(err) {
                            return;
                        }
                    }
                }
                continue;
            }
            batch_reset_impl(m);
            let mut n = 0u32;
            for ci in 0..(pl.ncells as usize) {
                let grp = cell_grp(ci);
                let cm = cell_rows(m, pl, (*gran).ncells, ci);
                if cell_nn_meas_zero(grp, nn_meas) {
                    continue;
                }
                if mode != DIST_SRC_LIST {
                    if mode == DIST_SRC_DIM && (((*grp).dim_null_mask >> (d as u32)) & 1) != 0 {
                        continue;
                    }
                    let (dict, val) = dim_dict_and_val(grp);
                    if (*m).pb.bcol < 0 {
                        n = push_bin(grp, dict, &[val], -1, ndist as i32, cm, n);
                    } else {
                        let bins = &*grp
                            .cast::<u8>()
                            .add(144 + (cdr.nmeasures as usize) * 48)
                            .cast::<[u32; 5]>();
                        let mut left = (*grp).row_count;
                        for b in 0..=SIFT_PAG_NBINS {
                            let cnt = if b < SIFT_PAG_NBINS {
                                u64::from(bins[b])
                            } else {
                                left
                            };
                            if b < SIFT_PAG_NBINS {
                                left = left.wrapping_sub(cnt);
                            }
                            if cnt > 0 {
                                n = push_bin(grp, dict, &[val], b as i32, ndist as i32, cm, n);
                                if err_failed(err) {
                                    return;
                                }
                            }
                        }
                    }
                    if err_failed(err) {
                        return;
                    }
                } else {
                    for b in 0..nb {
                        let slot = if cdr.bin_meas != 0 {
                            (d as usize) * 6 + b
                        } else {
                            d as usize
                        };
                        let rref = grp
                            .cast::<u8>()
                            .add(cdr.dist_offset(slot))
                            .cast::<CLiveDistRef>();
                        if ((*rref).mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                            continue;
                        }
                        let nv = dist_read_one_rs(gran, rref, (*m).dvals, cap, err);
                        if err_failed(err) {
                            return;
                        }
                        let dict = if is_str {
                            ptr::addr_of!((*m).pb.ddict[d as usize])
                        } else {
                            ptr::null()
                        };
                        let bcol = if (*m).pb.bcol >= 0 { b as i32 } else { -1 };
                        let vals_s = opt_slice((*m).dvals, nv as usize);
                        n = push_bin(grp, dict, vals_s, bcol, ndist as i32, cm, n);
                        if err_failed(err) {
                            return;
                        }
                    }
                }
            }
            if n > 0 {
                emit_cells_impl(m, ndist as i32, n, err);
                if err_failed(err) {
                    return;
                }
            }
        }
        (*m).has_period_row = false;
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
        if (*m).dim_ctx.kdim < 0 {
            return fold_cell_one_impl(m, cd, grp, rows.periods, n, err);
        }
        let mut kr = rows.kdim;
        loop {
            (*m).dim_ctx.kdim_row = kr;
            n = fold_cell_one_impl(m, cd, grp, rows.periods, n, err);
            if err_failed(err) {
                return n;
            }
            kr = if kr != 0 {
                sift_agg_map_dim_kdim_next(m, kr)
            } else {
                0
            };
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
        let csize = (*cd).cell_size();
        let mut n = 0u32;
        batch_reset_impl(m);
        for ci in 0..(pl.ncells as usize) {
            let grp = (*gran)
                .cells
                .add((*pl.cells.add(ci) as usize) * csize)
                .cast::<CSiftPreaggGroupHdr>();
            let rows = cell_rows(m, pl, (*gran).ncells, ci);
            (*m).scope_mult = if !pl.mult.is_null() {
                *pl.mult.add(ci)
            } else {
                1
            };
            if (*m).dim_ctx.ldim >= 0 {
                let mut dr = rows.ldim;
                while dr != 0 {
                    (*m).dim_ctx.ldim_row = dr;
                    n = kmap_fold_cell_rs(m, cd, grp, rows, n, err);
                    if err_failed(err) {
                        (*m).scope_mult = 1;
                        return;
                    }
                    dr = sift_agg_map_dim_ldim_next(m, dr);
                }
            } else {
                n = kmap_fold_cell_rs(m, cd, grp, rows, n, err);
                if err_failed(err) {
                    (*m).scope_mult = 1;
                    return;
                }
            }
        }
        (*m).scope_mult = 1;
        if n > 0 {
            emit_cells_impl(m, 0, n, err);
        }
        (*m).has_period_row = false;
    }
}
