//! Direct C-ABI FFI cutover for `src/col/f2/agg/map_preagg.c`
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::map_preagg::fold_cover`.

mod batch;
mod dist_plan;

pub(crate) use batch::{prep_batch_rs, sift_pg_map_chunk_cx};
pub(crate) use dist_plan::*;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_f2_agg::map_preagg::fold_cover::{
    map_bin_direct_counts, map_bin_mask_sum, map_rows_count_tag,
};
use sift_f2_agg::map_preagg::kmap::pag_enum_hash;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::common::err_failed;
use crate::map::abi::{CMapPreagg, SIFT_AGG_MAX_KEYS, make_str_view};
pub(crate) use crate::map::contract::sift_agg_map_enum_hash_count;
use crate::map::dim::sift_agg_map_dim_ldim_first;
pub(crate) use crate::map::dim::{sift_agg_map_cell_notnull, sift_agg_map_dim_ldim_next};
use crate::map::emit::sift_agg_map_dim_batch_reset;
use crate::map::kmap::sift_agg_map_dim_kdim_first;
pub(crate) use crate::map::kmap::sift_agg_map_dim_kdim_next;
use crate::preagg::cells::CSiftPreaggMeasure;
use crate::preagg::dist::sift_agg_preagg_dist3_cells_ok;
use crate::preagg::dist::verify::elem_cell_passes_inner;
pub(crate) use crate::preagg::elem::range::sift_agg_preagg_mapped_masks_pass;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::elem_where::sift_agg_preagg_elem_where_passes;
use crate::preagg::live::{CLiveGran, CLivePartDict};
use crate::preagg::scope::{CSiftPreaggGroupHdr, sift_agg_preagg_scope_cell_mult};
use crate::source::totals::CAggAcc;
use sift_abi::SiftErrBuf;
pub(crate) use sift_abi::agg::{SAGG_C_I32, SVEC_I32, SVEC_I64, SVEC_STRVIEW};
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_scale_acc;
pub(crate) use sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_spec_scalable;
use sift_pg_base::guard::opt_slice;

pub(crate) use crate::consts::{
    DIST_SRC_DIM, DIST_SRC_LIST, DIST_SRC_NONE, DIST_SRC_ZONE_CONST, SIFT_PAG_NBINS,
};
use crate::consts::{MAP_BIN_COUNT, MAP_DIST_ONLY, MAP_ROWS_COUNT, MAP_ROWS_ONLY};

pub(crate) use sift_pg_f2_storage::consts::SIFT_PAG_DIST_LIST_MAX;
pub(crate) const SIFT_PAG_DIST_PACKED_MAX: u32 = 8192;
pub(crate) use crate::consts::{SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK, SIFT_PSCOPE_NONE};
pub(crate) const SPILL_MEMORY_CLASS: u32 = 5;

use crate::map::contract::pag_bins_size;

use crate::map::dim::pag_enum_size;

#[inline]
const fn pag_fact_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if (cd.flags & (1 << 3)) != 0 {
        8 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd) + pag_enum_size(cd)
    } else {
        0
    }
}

use crate::map::dim::pag_cell_ndist;

#[inline]
pub(crate) const fn pag_cell_size(cd: &CSiftPreaggCubeDesc) -> usize {
    144 + (cd.nmeasures as usize) * 48
        + pag_bins_size(cd)
        + pag_fact_size(cd)
        + pag_cell_ndist(cd) * 8
        + (cd.nsketches as usize) * 8
}

#[inline]
pub(crate) const fn pag_dist_off(cd: &CSiftPreaggCubeDesc, slot: usize) -> usize {
    pag_cell_size(cd) - pag_cell_ndist(cd) * 8 + slot * 8
}

#[inline]
const fn pag_fact_off(cd: &CSiftPreaggCubeDesc) -> usize {
    144 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd)
}

use batch::{
    dist_read_one_rs, dist_values_buf_rs, emit_group_rs, sift_pg_map_dist_batch_read,
    sift_pg_map_float_overflow, sift_pg_map_my_pid,
};

/// Direct C-ABI export of `sift_agg_map_dist_gran_ok`.
///
/// # Safety
/// All pointers match `sift_agg_map_dist_gran_ok`.
pub(crate) unsafe fn sift_agg_map_dist_gran_ok(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    cells: *const u32,
    ncells: u32,
) -> bool {
    if m.is_null() {
        return false;
    }
    // SAFETY: `m` checked non-null and holds valid `pb` and `spec`.
    unsafe {
        let mr = &mut *m;
        sift_agg_preagg_dist3_cells_ok(
            o,
            mr.bcx.cast(),
            cd,
            gran.cast(),
            cells,
            ncells,
            (*mr.spec).naggs,
            mr.pb.dist_mode,
            mr.pb.dist.cast(),
            mr.pb.dist_str,
            if mr.pb.bin_direct {
                mr.pb.bin_mask
            } else {
                ptr::null()
            },
            ptr::addr_of!(mr.pb.pbind).cast(),
            mr.pb.dist_zones,
            mr.pb.dist_zones_done,
        )
    }
}

/// Direct C-ABI export of `sift_agg_map_cell_passes`.
///
/// # Safety
/// All pointers match `sift_agg_map_cell_passes`.
pub(crate) unsafe fn sift_agg_map_cell_passes(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
) -> bool {
    // SAFETY: same cell and binding contract.
    unsafe { !m.is_null() && map_cell_weight(m, o, cd, grp, (*(*m).u).ps.npred) != 0 }
}

#[inline(always)]
unsafe fn map_cell_weight(
    m: *const CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    npred: c_int,
) -> u32 {
    // SAFETY: the caller supplies the live binding and its predicate prefix.
    unsafe {
        let mr = &*m;
        if !mr.list_ext.is_null() {
            let nn = (*mr.list_ext).mapped_notnull_elem_mask;
            let nm = (*mr.list_ext).mapped_null_elem_mask;
            if !sift_agg_preagg_mapped_masks_pass(mr.pb.cdim.as_ptr(), nn, nm, grp) {
                return 0;
            }
            if !mr.mapped_eev.is_null()
                && !sift_agg_preagg_elem_where_passes(
                    grp,
                    mr.pb.cdim.as_ptr(),
                    mr.pb.dict.as_ptr(),
                    mr.ev.as_ptr(),
                    mr.mapped_eev,
                    mr.mapped_eev_cols,
                )
            {
                return 0;
            }
        }
        if !sift_agg_map_cell_notnull(&mr.pb, cd, grp) {
            return 0;
        }
        let weight = if mr.pb.scope.mode == SIFT_PSCOPE_NONE {
            1
        } else {
            sift_agg_preagg_scope_cell_mult(
                ptr::addr_of!(mr.pb.scope).cast(),
                cd,
                mr.pb.dict.as_ptr(),
                grp,
            )
        };
        if weight != 0
            && elem_cell_passes_inner(
                o,
                (*mr.u).ps.pred.cast(),
                npred,
                cd,
                mr.pb.dict.as_ptr(),
                grp,
                ptr::addr_of!(mr.pb.pbind).cast(),
                ptr::addr_of!(mr.pb.eb).cast(),
                mr.psets.cast(),
                mr.pb.key_dim,
                mr.pb.is_per_fact,
                mr.use_vq_cells,
            )
        {
            weight
        } else {
            0
        }
    }
}

pub(crate) unsafe fn batch_reset_impl(m: *mut CMapPreagg) {
    // SAFETY: `m` and `m.u` are live scan state.
    unsafe {
        let mr = &mut *m;
        let nel = (*mr.u).nel.max(0) as usize;
        for c in 0..nel {
            ptr::write_bytes(mr.ev[c].valid, 0, VEC_WORDS);
        }
        if mr.month_key_idx >= 0 && !mr.dim_ctx.month_shifted {
            let slot = *(*(*mr.u).pipe).key_slot.add(mr.month_key_idx as usize) as usize;
            ptr::write_bytes(*(*mr.u).em.out_valid.add(slot), 0, VEC_WORDS);
        }
        if mr.use_month_cells {
            let nkeys = (*mr.spec).nkeys.max(0) as usize;
            for i in 0..nkeys.min(SIFT_AGG_MAX_KEYS) {
                if mr.rpay[i] >= 0 {
                    mr.rvec[i].all_valid = false;
                    ptr::write_bytes(mr.rvalid[i], 0, VEC_WORDS);
                }
            }
        }
        sift_agg_map_dim_batch_reset(m);
    }
}

unsafe fn cell_acc_impl(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    j: usize,
    n: u64,
    nv: u64,
    whole: bool,
    out: *mut CAggAcc,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `m`, `cd`, `grp`, `out` are valid pointers.
    unsafe {
        let mr = &mut *m;
        let meas = *mr.pb.meas.add(j);
        let ar = &mut *out;
        *ar = CAggAcc {
            n: 0,
            v0: 0,
            v1: 0,
            aux: 0,
        };
        if meas == MAP_DIST_ONLY {
            return;
        }
        if meas == MAP_ROWS_ONLY {
            ar.n = if mr.pb.nn_meas >= 0 && mr.pb.nn_dim < 0 && !mr.pb.enum_direct {
                let pm = grp
                    .cast::<u8>()
                    .add(144 + (mr.pb.nn_meas as usize) * 48)
                    .cast::<CSiftPreaggMeasure>();
                (*pm).count_nonnull as i64
            } else {
                n as i64
            };
        } else if meas == MAP_ROWS_COUNT {
            ar.n = n as i64;
            if n > 0 {
                mr.rows_tag = mr.rows_tag.wrapping_add(1);
                let (v0, v1) = map_rows_count_tag(sift_pg_map_my_pid(), mr.rows_tag);
                ar.v0 = v0;
                ar.v1 = v1;
            }
        } else if meas == MAP_BIN_COUNT {
            ar.n = nv as i64;
        } else if meas < MAP_ROWS_ONLY {
            let dim = (-2 - meas) as u32;
            ar.n = if (((*grp).dim_null_mask >> dim) & 1) != 0 {
                0
            } else {
                n as i64
            };
        } else if whole {
            let pm = grp
                .cast::<u8>()
                .add(144 + (meas as usize) * 48)
                .cast::<CSiftPreaggMeasure>();
            let a = (*mr.spec).agg.add(j).cast::<c_void>();
            if !crate::preagg::cells::sift_agg_preagg_try_meas_acc(a, pm, out) {
                sift_pg_map_float_overflow(err);
                return;
            }
        }
        if mr.scope_mult > 1 && meas != MAP_ROWS_COUNT {
            let call = (*mr.spec).agg.add(j).cast::<c_void>();
            let _ = sift_agg_scope_scale_acc(call.cast(), out.cast(), mr.scope_mult);
        }
        let _ = cd;
    }
}

pub(crate) unsafe fn emit_cells_impl(
    m: *mut CMapPreagg,
    ndist: c_int,
    n: u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `prep_batch_rs` and `emit_group_rs` wrap PG calls in `SIFT_HOST_TRY`.
    unsafe {
        prep_batch_rs(m, n, true, err);
        if err_failed(err) {
            return;
        }
        let obs = (*(*m).u).em.obs;
        if (*obs).n_active == 0 {
            return;
        }
        emit_group_rs(m, ndist, n, err);
    }
}

unsafe fn batch_push_impl(m: *mut CMapPreagg, mut n: u32, err: *mut SiftErrBuf) -> u32 {
    n += 1;
    if (n as usize) < VEC_LEN {
        return n;
    }
    // SAFETY: `m` is valid.
    unsafe {
        emit_cells_impl(m, 0, n, err);
        if !err_failed(err) {
            batch_reset_impl(m);
        }
    }
    0
}

unsafe fn push_bins_impl(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `m`, `cd`, `grp` are valid.
    unsafe {
        let bins = &*grp
            .cast::<u8>()
            .add(144 + ((*cd).nmeasures as usize) * 48)
            .cast::<[u32; 5]>();
        let mut left = (*grp).row_count;
        let mut whole = true;
        let naggs = (*(*m).spec).naggs.max(0) as usize;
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
            if cnt == 0 {
                continue;
            }
            crate::map_helpers::map_cell_dims_rs(m, grp, n, err);
            if err_failed(err) {
                return n;
            }
            crate::map_helpers::map_bin_value_rs(m, cd, b as c_int, n);
            for j in 0..naggs {
                let dst = (*m).acc.add((n as usize) * naggs + j);
                cell_acc_impl(
                    m,
                    cd,
                    grp,
                    j,
                    cnt,
                    if b < SIFT_PAG_NBINS { cnt } else { 0 },
                    whole,
                    dst,
                    err,
                );
                if err_failed(err) {
                    return n;
                }
            }
            whole = false;
            n = batch_push_impl(m, n, err);
            if err_failed(err) {
                return n;
            }
        }
        n
    }
}

unsafe fn fold_cell_count_only(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    n: u32,
    cnt: u64,
    err: *mut SiftErrBuf,
) -> u32 {
    if cnt == 0 {
        return n;
    }
    // SAFETY: `m`, `cd`, `grp` are valid.
    unsafe {
        let naggs = (*(*m).spec).naggs.max(0) as usize;
        crate::map_helpers::map_cell_dims_rs(m, grp, n, err);
        if err_failed(err) {
            return n;
        }
        for j in 0..naggs {
            let dst = (*m).acc.add((n as usize) * naggs + j);
            cell_acc_impl(m, cd, grp, j, cnt, cnt, false, dst, err);
            if err_failed(err) {
                return n;
            }
        }
        batch_push_impl(m, n, err)
    }
}

unsafe fn fold_cell_enum_group(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `m`, `cd`, `grp` hold valid enum section and dictionary.
    unsafe {
        let cdr = &*cd;
        let base = grp.cast::<u8>();
        let enum_off = pag_fact_off(cdr) + 8 + (cdr.nmeasures as usize) * 48 + pag_bins_size(cdr);
        let hashes = &*base.add(enum_off).cast::<[u64; 4]>();
        let cnts = &*base.add(enum_off + 32).cast::<[u32; 4]>();
        let nn = if (*m).pb.enum_nn {
            Some(&*base.add(enum_off + 48).cast::<[u32; 4]>())
        } else {
            None
        };
        let pd = &*(*m).pb.enum_dict.cast::<CLivePartDict>();
        let ec = (*m).pb.enum_group_col as usize;
        let nd = pd.n as usize;
        let offs = opt_slice(pd.off, nd + 1);
        for s in 0..4 {
            let cnt = u64::from(match nn {
                Some(a) => a[s],
                None => cnts[s],
            });
            if hashes[s] == 0 || cnt == 0 {
                continue;
            }
            for dc in 0..nd {
                let o0 = offs[dc] as usize;
                let o1 = offs[dc + 1] as usize;
                let ds = opt_slice(pd.bytes.cast::<u8>().add(o0), o1 - o0);
                if pag_enum_hash(ds) == hashes[s] {
                    *(*m).ev[ec].data.cast::<CSiftStrView>().add(n as usize) =
                        make_str_view(ds.as_ptr(), (o1 - o0) as u32);
                    *(*m).ev[ec].valid.add((n as usize) >> 6) |= 1u64 << ((n as usize) & 63);
                    n = fold_cell_count_only(m, cd, grp, n, cnt, err);
                    if err_failed(err) {
                        return n;
                    }
                    break;
                }
            }
        }
        n
    }
}

pub(crate) unsafe fn fold_cell_one_impl(
    m: *mut CMapPreagg,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    cmatch: u32,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    // SAFETY: `m`, `cd`, `grp` are valid.
    unsafe {
        let naggs = (*(*m).spec).naggs.max(0) as usize;
        for p in 0..cmatch {
            (*m).has_period_row = (*m).use_month_cells;
            if (*m).use_month_cells {
                (*m).period_row = *(*m).match_rows.add(p as usize);
            }
            if (*m).pb.bcol >= 0 && !(*m).pb.bin_direct {
                n = push_bins_impl(m, cd, grp, n, err);
                if err_failed(err) {
                    return n;
                }
                continue;
            }
            if (*m).pb.enum_group_col >= 0 {
                n = fold_cell_enum_group(m, cd, grp, n, err);
                if err_failed(err) {
                    return n;
                }
                continue;
            }
            if (*m).pb.enum_where {
                let cnt =
                    sift_agg_map_enum_hash_count(cd, grp, (*m).pb.enum_where_hash, (*m).pb.enum_nn);
                n = fold_cell_count_only(m, cd, grp, n, cnt, err);
                if err_failed(err) {
                    return n;
                }
                continue;
            }
            crate::map_helpers::map_cell_dims_rs(m, grp, n, err);
            if err_failed(err) {
                return n;
            }
            if (*m).pb.bcol >= 0 && (*m).pb.bin_direct {
                let bins = &*grp
                    .cast::<u8>()
                    .add(144 + ((*cd).nmeasures as usize) * 48)
                    .cast::<[u32; 5]>();
                let Some((bcnt, wcnt)) =
                    map_bin_direct_counts(bins, (*grp).row_count, (*m).pb.where_bin_mask)
                else {
                    continue;
                };
                for j in 0..naggs {
                    let fc = (*(*(*m).spec).agg.add(j)).fclause;
                    let dst = (*m).acc.add((n as usize) * naggs + j);
                    if fc > 0 {
                        let cnt = map_bin_mask_sum(&bcnt, *(*m).pb.bin_mask.add(j));
                        cell_acc_impl(m, cd, grp, j, cnt, cnt, false, dst, err);
                    } else if (*m).pb.where_bin_mask != 0x3F {
                        cell_acc_impl(m, cd, grp, j, wcnt, wcnt, false, dst, err);
                    } else {
                        cell_acc_impl(
                            m,
                            cd,
                            grp,
                            j,
                            (*grp).row_count,
                            (*grp).row_count.wrapping_sub(bcnt[SIFT_PAG_NBINS]),
                            true,
                            dst,
                            err,
                        );
                    }
                    if err_failed(err) {
                        return n;
                    }
                }
            } else {
                for j in 0..naggs {
                    let e = (*m).pb.enum_direct;
                    let fc = (*(*(*m).spec).agg.add(j)).fclause;
                    let cnt = if e {
                        crate::map::contract::map_enum_count_rs(
                            &(*m).pb,
                            cd,
                            grp,
                            if fc > 0 { j as c_int } else { -1 },
                        )
                    } else {
                        (*grp).row_count
                    };
                    let dst = (*m).acc.add((n as usize) * naggs + j);
                    cell_acc_impl(
                        m,
                        cd,
                        grp,
                        j,
                        cnt,
                        if e { cnt } else { 0 },
                        !e || fc == 0,
                        dst,
                        err,
                    );
                    if err_failed(err) {
                        return n;
                    }
                }
            }
            n = batch_push_impl(m, n, err);
            if err_failed(err) {
                return n;
            }
        }
        n
    }
}
