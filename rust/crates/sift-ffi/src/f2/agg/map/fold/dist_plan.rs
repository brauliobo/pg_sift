//! Cell-plan building, distinct folding, and cell-fold entry points (`map_preagg.c`).

use core::ffi::c_int;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_f2_agg::map_preagg::fold_cover::map_group_dist_aggs;
use sift_vec::VEC_LEN;

use super::{
    DIST_SRC_DIM, DIST_SRC_LIST, DIST_SRC_NONE, DIST_SRC_ZONE_CONST, SAGG_C_I32, SIFT_AMEM_SPILL,
    SIFT_PAG_DIST_LIST_MAX, SIFT_PAG_DIST_PACKED_MAX, SIFT_PAG_NBINS, SIFT_PDIST_EMPTY,
    SIFT_PDIST_MODE_MASK, SVEC_I32, SVEC_I64, SVEC_STRVIEW, batch_reset_impl, dist_read_one_rs,
    dist_values_buf_rs, emit_cells_impl, fold_cell_one_impl, pag_cell_size, pag_dist_off,
    sift_agg_map_cell_passes, sift_agg_map_dim_kdim_first, sift_agg_map_dim_kdim_next,
    sift_agg_map_dim_ldim_first, sift_agg_map_dim_ldim_next, sift_agg_preagg_scope_cell_mult,
    sift_agg_scope_spec_scalable, sift_pg_map_chunk_cx, sift_pg_map_dist_batch_read,
};
use crate::f2::agg::common::{err_failed, err_status, finish_out, host_alloc_in, host_realloc_ptr};
use crate::f2::agg::map::abi::{CMapCellPlan, CMapPreagg, budget_try_reserve, zone_const};
use crate::f2::agg::preagg::cells::CSiftPreaggMeasure;
use crate::f2::agg::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2::agg::preagg::live::{CLiveDistRef, CLiveGran};
use crate::f2::agg::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::guard::{opt_slice, opt_slice_mut};
use sift_abi::{SiftErrBuf, SiftStatus};

/// Rust implementation of `sift_agg_map_build_cell_plan`.
///
/// # Safety
/// All pointers match `sift_agg_map_build_cell_plan`.
pub(crate) unsafe fn map_build_cell_plan_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    plan: *mut CMapCellPlan,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let _ = crate::ffi_guard!(err, {
        if m.is_null() || cd.is_null() || gran.is_null() || plan.is_null() {
            return Ok(());
        }
        // SAFETY: pointers checked non-null.
        unsafe {
            let mr = &mut *m;
            let gr = &*gran;
            let pl = &mut *plan;
            let has_weights = !(*mr.spec).scope_weights.is_null();
            let has_ldim = mr.dim_ctx.ldim >= 0;
            let nalloc = u64::from(gr.ncells.max(1));
            let base_bytes = nalloc * 4 * (1 + u64::from(has_weights) + u64::from(has_ldim))
                + if mr.use_month_cells {
                    u64::from(gr.ncells + 1) * 4
                } else {
                    0
                };
            pl.reserved = 0;
            if !budget_try_reserve((*mr.u).budget, SIFT_AMEM_SPILL as usize, base_bytes) {
                return Ok(());
            }
            let alloc_u32 = |cnt: usize| -> *mut u32 {
                host_alloc_in(ptr::null_mut::<HostMemCtx>(), cnt * 4, 4, false).cast::<u32>()
            };
            pl.reserved = base_bytes;
            pl.cells = alloc_u32(nalloc as usize);
            pl.ncells = 0;
            pl.mult = if has_weights {
                alloc_u32(nalloc as usize)
            } else {
                ptr::null_mut()
            };
            pl.ldim_first = if has_ldim {
                alloc_u32(nalloc as usize)
            } else {
                ptr::null_mut()
            };
            pl.moff = if mr.use_month_cells {
                alloc_u32((gr.ncells + 1) as usize)
            } else {
                ptr::null_mut()
            };
            pl.mrows = ptr::null_mut();
            let scalable =
                !has_weights || sift_agg_scope_spec_scalable((*mr.spec).scope_weights.cast());
            let mut mcap = 0u32;
            let mut mlen = 0u32;
            let csize = pag_cell_size(&*cd);
            for c in 0..gr.ncells {
                let grp = gr
                    .cells
                    .add((c as usize) * csize)
                    .cast::<CSiftPreaggGroupHdr>();
                if (*grp).row_count == 0 || !sift_agg_map_cell_passes(m, o, cd, grp) {
                    continue;
                }
                let mut w = 1u32;
                if has_weights {
                    w = sift_agg_preagg_scope_cell_mult(
                        ptr::addr_of!(mr.pb.scope).cast(),
                        cd,
                        mr.pb.dict.as_ptr(),
                        grp,
                    );
                    if w == 0 {
                        continue;
                    }
                    if w > 1 && !scalable {
                        return Ok(());
                    }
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
                    if !crate::f2::agg::map::dim::sift_agg_map_cell_month_matches(
                        m,
                        cd,
                        grp,
                        &mut cmatch,
                    ) {
                        continue;
                    }
                    if mlen + cmatch > mcap {
                        let ncap = (mcap * 2).max(mlen + cmatch).max(64);
                        if !budget_try_reserve(
                            (*mr.u).budget,
                            SIFT_AMEM_SPILL as usize,
                            u64::from(ncap - mcap) * 4,
                        ) {
                            return Ok(());
                        }
                        pl.reserved += u64::from(ncap - mcap) * 4;
                        mcap = ncap;
                        pl.mrows = if pl.mrows.is_null() {
                            host_alloc_in(
                                ptr::null_mut::<HostMemCtx>(),
                                (mcap as usize) * 4,
                                4,
                                false,
                            )
                        } else {
                            host_realloc_ptr(pl.mrows.cast(), (mcap as usize) * 4)
                        }
                        .cast::<u32>();
                        if pl.mrows.is_null() {
                            return Ok(());
                        }
                    }
                    *pl.moff.add(pl.ncells as usize) = mlen;
                    ptr::copy_nonoverlapping(
                        mr.match_rows,
                        pl.mrows.add(mlen as usize),
                        cmatch as usize,
                    );
                    mlen += cmatch;
                }
                let idx = pl.ncells as usize;
                if has_weights {
                    *pl.mult.add(idx) = w;
                }
                if has_ldim {
                    *pl.ldim_first.add(idx) = dr;
                }
                *pl.cells.add(idx) = c;
                pl.ncells += 1;
            }
            if !pl.moff.is_null() {
                *pl.moff.add(pl.ncells as usize) = mlen;
            }
            ok = true;
        }
        Ok(())
    });
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, ok) }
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
    cmatch: u32,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `m`, `cd`, `grp` are live.
    unsafe {
        let has_ldim = (*m).dim_ctx.ldim >= 0;
        let has_kdim = (*m).dim_ctx.kdim >= 0;
        let mut dr = if has_ldim {
            sift_agg_map_dim_ldim_first(m, grp)
        } else {
            0
        };
        if has_ldim && dr == 0 {
            return n;
        }
        loop {
            let mut kr = if has_kdim {
                sift_agg_map_dim_kdim_first(m, grp)
            } else {
                0
            };
            (*m).dim_ctx.ldim_row = dr;
            loop {
                (*m).dim_ctx.kdim_row = kr;
                for p in 0..cmatch {
                    (*m).has_period_row = (*m).use_month_cells;
                    if (*m).use_month_cells {
                        (*m).period_row = *(*m).match_rows.add(p as usize);
                    }
                    for &val in values {
                        crate::f2::agg::map_helpers::map_cell_dims_rs(m, grp, n, err);
                        if err_failed(err) {
                            return n;
                        }
                        if bin >= 0 {
                            crate::f2::agg::map_helpers::map_bin_value_rs(m, cd, bin, n);
                        }
                        crate::f2::agg::preagg::elem::dicts::sift_agg_preagg_dict_str_vec(
                            &mut (*m).dv,
                            dict,
                            val,
                            n,
                        );
                        n += 1;
                        if (n as usize) == VEC_LEN {
                            emit_cells_impl(m, ndist, n, err);
                            if err_failed(err) {
                                return 0;
                            }
                            batch_reset_impl(m);
                            n = 0;
                        }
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
        n
    }
}

/// Rust implementation of `sift_agg_map_fold_dist_cells`.
///
/// # Safety
/// All pointers match `sift_agg_map_fold_dist_cells`.
pub(crate) unsafe fn sift_rs_map_fold_dist_cells(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    plan: *const CMapCellPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = crate::ffi_guard!(err, {
        if m.is_null() || cd.is_null() || gran.is_null() || plan.is_null() {
            return Ok(());
        }
        // SAFETY: pointers checked non-null.
        unsafe {
            let pl = &*plan;
            if pl.ncells == 0 {
                return Ok(());
            }
            let mr = &mut *m;
            let cdr = &*cd;
            let naggs = (*mr.spec).naggs.max(0) as usize;
            let nb = if cdr.bin_meas != 0 {
                SIFT_PAG_NBINS + 1
            } else {
                1
            };
            let csize = pag_cell_size(cdr);
            let mut vtypes = vec![0u32; naggs];
            let mut nn_vec = vec![-1i32; naggs];
            for k in 0..naggs {
                let is_str = *mr.pb.dist_str.add(k);
                vtypes[k] = if is_str {
                    SVEC_STRVIEW
                } else if agg_class_for_oid((*(*mr.spec).agg.add(k)).arg.typid) == SAGG_C_I32 {
                    SVEC_I32
                } else {
                    SVEC_I64
                };
                nn_vec[k] = if !mr.pb.dist_nn_meas.is_null() {
                    *mr.pb.dist_nn_meas.add(k)
                } else {
                    -1
                };
            }
            let seen = opt_slice_mut(mr.dist_seen, naggs);
            seen.fill(false);

            let plan_matches = |mp: *mut CMapPreagg, ci: usize| -> u32 {
                if (*mp).use_month_cells {
                    let off0 = *pl.moff.add(ci);
                    let cm = *pl.moff.add(ci + 1) - off0;
                    ptr::copy_nonoverlapping(
                        pl.mrows.add(off0 as usize),
                        (*mp).match_rows,
                        cm as usize,
                    );
                    cm
                } else {
                    1
                }
            };
            let push_bin = |grp: *const CSiftPreaggGroupHdr,
                            dict: *const CSiftKeyDict,
                            vals: &[i64],
                            bin: c_int,
                            nd: c_int,
                            cm: u32,
                            n: u32|
             -> u32 {
                push_dist_bin(m, cd, grp, dict, vals, bin, nd, cm, n, err)
            };

            for j in 0..naggs {
                let mode = *mr.pb.dist_mode.add(j);
                if mode == DIST_SRC_NONE || *mr.dist_seen.add(j) {
                    continue;
                }
                let d = *mr.pb.dist.add(j);
                let is_str = *mr.pb.dist_str.add(j);
                let nn_meas = nn_vec[j];
                let mut zval = 0i64;
                if mode == DIST_SRC_ZONE_CONST {
                    let gd_nrows = u32::from((*(*o).gd).nrows);
                    let zp = (*mr.pb.dist_zones.add(j)).add((*o).g as usize);
                    if let Some(zv) = zone_const(&*zp, gd_nrows) {
                        zval = zv;
                    } else {
                        continue;
                    }
                }
                mr.dv.r#type = vtypes[j];
                let ndist = map_group_dist_aggs(
                    j,
                    opt_slice(mr.pb.dist_mode, naggs),
                    opt_slice(mr.pb.dist, naggs),
                    opt_slice(mr.pb.dist_str, naggs),
                    &nn_vec,
                    &vtypes,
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
                    crate::f2::agg::preagg::dist::verify::sift_agg_preagg_dist_dvals_grow(
                        m_cx,
                        &mut mr.dvals,
                        &mut mr.dvals_cap,
                        cap,
                    );
                }
                if mr.pb.bin_direct {
                    let group_aggs: Vec<i32> = opt_slice(mr.dist_aggs, ndist).to_vec();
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
                        if mode == DIST_SRC_LIST {
                            let nc = pl.ncells as usize;
                            let mut refs = vec![ptr::null::<CLiveDistRef>(); nc];
                            let mut bufs = vec![ptr::null::<u8>(); nc];
                            for (ci, rslot) in refs.iter_mut().enumerate() {
                                let grp = (*gran).cells.add((*pl.cells.add(ci) as usize) * csize);
                                let slot = if cdr.bin_meas != 0 {
                                    (d as usize) * 6 + b
                                } else {
                                    d as usize
                                };
                                *rslot = grp.add(pag_dist_off(cdr, slot)).cast::<CLiveDistRef>();
                            }
                            sift_pg_map_dist_batch_read(
                                gran,
                                refs.as_ptr(),
                                nc as c_int,
                                bufs.as_mut_ptr(),
                                err,
                            );
                            if err_failed(err) {
                                return Ok(());
                            }
                            for ci in 0..nc {
                                let grp = (*gran)
                                    .cells
                                    .add((*pl.cells.add(ci) as usize) * csize)
                                    .cast::<CSiftPreaggGroupHdr>();
                                let cm = plan_matches(m, ci);
                                if ((*refs[ci]).mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                                    continue;
                                }
                                let nv =
                                    dist_values_buf_rs(refs[ci], bufs[ci], (*m).dvals, cap, err);
                                if err_failed(err) {
                                    return Ok(());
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
                                    sub_ndist as c_int,
                                    cm,
                                    n,
                                    err,
                                );
                                if err_failed(err) {
                                    return Ok(());
                                }
                            }
                        } else {
                            for ci in 0..(pl.ncells as usize) {
                                let grp = (*gran)
                                    .cells
                                    .add((*pl.cells.add(ci) as usize) * csize)
                                    .cast::<CSiftPreaggGroupHdr>();
                                let cm = plan_matches(m, ci);
                                if mode == DIST_SRC_DIM
                                    && (((*grp).dim_null_mask >> (d as u32)) & 1) != 0
                                {
                                    continue;
                                }
                                let bins = &*grp
                                    .cast::<u8>()
                                    .add(144 + (cdr.nmeasures as usize) * 48)
                                    .cast::<[u32; 5]>();
                                let cnt = if b < SIFT_PAG_NBINS {
                                    u64::from(bins[b])
                                } else {
                                    let mut left = (*grp).row_count;
                                    for &bc in bins {
                                        left = left.wrapping_sub(u64::from(bc));
                                    }
                                    left
                                };
                                if cnt > 0 {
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
                                    n = push_bin(grp, dict, &[val], -1, sub_ndist as c_int, cm, n);
                                    if err_failed(err) {
                                        return Ok(());
                                    }
                                }
                            }
                        }
                        if n > 0 {
                            emit_cells_impl(m, sub_ndist as c_int, n, err);
                            if err_failed(err) {
                                return Ok(());
                            }
                        }
                    }
                    continue;
                }
                batch_reset_impl(m);
                let mut n = 0u32;
                for ci in 0..(pl.ncells as usize) {
                    let grp = (*gran)
                        .cells
                        .add((*pl.cells.add(ci) as usize) * csize)
                        .cast::<CSiftPreaggGroupHdr>();
                    let cm = plan_matches(m, ci);
                    if nn_meas >= 0 {
                        let pm = grp
                            .cast::<u8>()
                            .add(144 + (nn_meas as usize) * 48)
                            .cast::<CSiftPreaggMeasure>();
                        if (*pm).count_nonnull == 0 {
                            continue;
                        }
                    }
                    if mode != DIST_SRC_LIST {
                        if mode == DIST_SRC_DIM && (((*grp).dim_null_mask >> (d as u32)) & 1) != 0 {
                            continue;
                        }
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
                        if (*m).pb.bcol < 0 {
                            n = push_bin(grp, dict, &[val], -1, ndist as c_int, cm, n);
                        } else {
                            let bins = &*grp
                                .cast::<u8>()
                                .add(144 + (cdr.nmeasures as usize) * 48)
                                .cast::<[u32; 5]>();
                            let mut left = (*grp).row_count;
                            #[allow(clippy::needless_range_loop)]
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
                                    n = push_bin(
                                        grp,
                                        dict,
                                        &[val],
                                        b as c_int,
                                        ndist as c_int,
                                        cm,
                                        n,
                                    );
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
                            let slot = if cdr.bin_meas != 0 {
                                (d as usize) * 6 + b
                            } else {
                                d as usize
                            };
                            let rref = grp
                                .cast::<u8>()
                                .add(pag_dist_off(cdr, slot))
                                .cast::<CLiveDistRef>();
                            if ((*rref).mode & SIFT_PDIST_MODE_MASK) == SIFT_PDIST_EMPTY {
                                continue;
                            }
                            let nv = dist_read_one_rs(gran, rref, (*m).dvals, cap, err);
                            if err_failed(err) {
                                return Ok(());
                            }
                            let dict = if is_str {
                                ptr::addr_of!((*m).pb.ddict[d as usize])
                            } else {
                                ptr::null()
                            };
                            let bcol = if (*m).pb.bcol >= 0 { b as c_int } else { -1 };
                            let vals_s = opt_slice((*m).dvals, nv as usize);
                            n = push_bin(grp, dict, vals_s, bcol, ndist as c_int, cm, n);
                            if err_failed(err) {
                                return Ok(());
                            }
                        }
                    }
                }
                if n > 0 {
                    emit_cells_impl(m, ndist as c_int, n, err);
                    if err_failed(err) {
                        return Ok(());
                    }
                }
            }
            (*m).has_period_row = false;
        }
        Ok(())
    });
    err_status(err)
}

/// Callback invoked by `sift_agg_map_kmap_fold_cell` from C (`MapFoldCellFn`).
///
/// # Safety
/// Called synchronously from inside `sift_rs_map_fold_cells` where PG errors rethrow via C wrapper.
unsafe fn kmap_fold_cell_rs(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    cmatch: u32,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `m`, `cd`, `grp` are valid.
    unsafe {
        if (*m).dim_ctx.kdim < 0 {
            return fold_cell_one_impl(m, cd, grp, cmatch, n, err);
        }
        let mut kr = sift_agg_map_dim_kdim_first(m, grp);
        loop {
            (*m).dim_ctx.kdim_row = kr;
            n = fold_cell_one_impl(m, cd, grp, cmatch, n, err);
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

/// Rust implementation of `sift_agg_map_fold_cells` (called directly from `map_bound_ffi`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_fold_cells_rs(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    plan: *const CMapCellPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = crate::ffi_guard!(err, {
        if m.is_null() || cd.is_null() || gran.is_null() || plan.is_null() {
            return Ok(());
        }
        // SAFETY: pointers checked non-null.
        unsafe {
            let pl = &*plan;
            if pl.ncells == 0 {
                return Ok(());
            }
            let csize = pag_cell_size(&*cd);
            let mut n = 0u32;
            batch_reset_impl(m);
            for ci in 0..(pl.ncells as usize) {
                let grp = (*gran)
                    .cells
                    .add((*pl.cells.add(ci) as usize) * csize)
                    .cast::<CSiftPreaggGroupHdr>();
                let cmatch = if (*m).use_month_cells {
                    let off0 = *pl.moff.add(ci);
                    let cm = *pl.moff.add(ci + 1) - off0;
                    ptr::copy_nonoverlapping(
                        pl.mrows.add(off0 as usize),
                        (*m).match_rows,
                        cm as usize,
                    );
                    cm
                } else {
                    1
                };
                (*m).scope_mult = if !pl.mult.is_null() {
                    *pl.mult.add(ci)
                } else {
                    1
                };
                if (*m).dim_ctx.ldim >= 0 {
                    let mut dr = *pl.ldim_first.add(ci);
                    while dr != 0 {
                        (*m).dim_ctx.ldim_row = dr;
                        n = kmap_fold_cell_rs(m, cd, grp, cmatch, n, err);
                        if err_failed(err) {
                            (*m).scope_mult = 1;
                            return Ok(());
                        }
                        dr = sift_agg_map_dim_ldim_next(m, dr);
                    }
                } else {
                    n = kmap_fold_cell_rs(m, cd, grp, cmatch, n, err);
                    if err_failed(err) {
                        (*m).scope_mult = 1;
                        return Ok(());
                    }
                }
            }
            (*m).scope_mult = 1;
            if n > 0 {
                emit_cells_impl(m, 0, n, err);
            }
            (*m).has_period_row = false;
        }
        Ok(())
    });
    err_status(err)
}
