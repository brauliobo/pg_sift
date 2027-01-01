mod batch;
mod dist_direct;
mod dist_plan;
mod jexpr_memo;
pub(crate) use crate::consts::SIFT_PAG_NBINS;
use crate::consts::{MAP_BIN_COUNT, MAP_DIST_ONLY, MAP_ROWS_COUNT, MAP_ROWS_ONLY};
use crate::map::abi::{CMapPreagg, SIFT_AGG_MAX_KEYS, make_str_view};
use crate::map::contract::{map_enum_count, sift_agg_map_enum_hash_count};
use crate::map::dim::sift_agg_map_dim_ldim_first;
pub(crate) use crate::map::dim::{sift_agg_map_cell_notnull, sift_agg_map_dim_ldim_next};
use crate::map::emit::sift_agg_map_dim_batch_reset;
use crate::map::kmap::sift_agg_map_dim_kdim_first;
pub(crate) use crate::map::kmap::sift_agg_map_dim_kdim_next;
pub(crate) use crate::preagg::cells::view::{PreaggCells, StoredCell};
use crate::preagg::dist::dist_zones_ok;
use crate::preagg::dist::verify::elem_cell_passes_inner;
use crate::preagg::elem::dicts::dist_sets_ok;
pub(crate) use crate::preagg::elem::range::sift_agg_preagg_mapped_masks_pass;
use crate::preagg::elem_where::sift_agg_preagg_elem_where_passes;
use crate::preagg::live::CLivePartDict;
use crate::preagg::scope::sift_agg_preagg_scope_cell_mult;
pub(crate) use batch::prep_batch_rs;
use batch::sift_pg_map_chunk_cx;
use core::ffi::c_int;
use core::ptr;
pub(crate) use dist_plan::*;
use sift_abi::acc::Acc;
pub(crate) use sift_abi::agg::{SVEC_I32, SVEC_I64};
use sift_f2_agg::bound_agg::BoundAgg;
use sift_f2_agg::map_preagg::fold_cover::{map_bin_direct_counts, map_bin_mask_sum, map_rows_count_tag};
use sift_f2_agg::map_preagg::kmap::pag_enum_hash;
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_scale_acc;
pub(crate) use sift_pg_agg_plan::plan::scope::scan_weights::sift_agg_scope_spec_scalable;
use sift_pg_base::abi::agg_types::CSiftAggCall;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub(crate) use sift_pg_f2_storage::consts::SIFT_PAG_DIST_LIST_MAX;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) const SIFT_PAG_DIST_PACKED_MAX: u32 = 8192;
pub(crate) use crate::consts::{SIFT_PDIST_EMPTY, SIFT_PDIST_MODE_MASK, SIFT_PSCOPE_NONE};
pub(crate) const SPILL_MEMORY_CLASS: u32 = 5;
use batch::{dist_read_one_rs, dist_values_buf_rs, emit_group_rs, sift_pg_map_float_overflow, sift_pg_map_my_pid};
pub(crate) unsafe fn sift_agg_map_dist_gran_ok(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    sel: Option<&[u32]>,
) -> bool {
    let bound = mr.pb.aggs;
    let aggs = bound.as_slice();
    unsafe {
        let zones = opt_slice_mut(mr.pb.dist_zones, aggs.len());
        let loaded = opt_slice_mut(mr.pb.dist_zones_done, aggs.len());
        dist_zones_ok(o, aggs, &mr.pb.pbind, zones, loaded) && dist_sets_ok(cells, sel, aggs, mr.pb.bin_direct)
    }
}
pub(crate) unsafe fn sift_agg_map_cell_passes(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cell: StoredCell<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        let pb = &mr.pb;
        if pb.key_eq_exact {
            let kd = pb.key_dim as usize;
            if cell.is_null(pb.key_dim) || cell.keys[kd] != i64::from(pb.key_eq_code) {
                return Ok(false);
            }
        }
        Ok(map_cell_weight(mr, o, cell, mr.run.npred())? != 0)
    }
}
#[inline(always)]
unsafe fn mapped_elem_passes(mr: &CMapPreagg<'_>, cell: StoredCell<'_>) -> Result<bool, SiftError> {
    unsafe {
        let Some(le) = mr.list_ext.as_ref() else {
            return Ok(true);
        };
        let cdim = mr.pb.cdim.as_ptr();
        if !sift_agg_preagg_mapped_masks_pass(
            cdim,
            le.mapped_notnull_elem_mask,
            le.mapped_null_elem_mask,
            cell.as_ptr(),
        ) {
            return Ok(false);
        }
        if mr.mapped_eev.is_null() {
            return Ok(true);
        }
        let (dict, ev) = (mr.pb.dict.as_ptr(), mr.ev.as_ptr());
        sift_agg_preagg_elem_where_passes(cell.as_ptr(), cdim, dict, ev, mr.mapped_eev, mr.mapped_eev_cols)
    }
}
#[inline(always)]
unsafe fn map_cell_weight(
    mr: &CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cell: StoredCell<'_>,
    npred: c_int,
) -> Result<u32, SiftError> {
    unsafe {
        if !mapped_elem_passes(mr, cell)? {
            return Ok(0);
        }
        if !sift_agg_map_cell_notnull(&mr.pb, cell) {
            return Ok(0);
        }
        let weight = if mr.pb.scope.mode == SIFT_PSCOPE_NONE {
            1
        } else {
            sift_agg_preagg_scope_cell_mult(ptr::addr_of!(mr.pb.scope), cell.cube(), mr.pb.dict.as_ptr(), cell.as_ptr())
        };
        if weight != 0
            && elem_cell_passes_inner(
                o,
                mr.run.preds().as_ptr(),
                npred,
                cell.cube(),
                mr.pb.dict.as_ptr(),
                cell.as_ptr(),
                ptr::addr_of!(mr.pb.pbind).cast(),
                ptr::addr_of!(mr.pb.eb).cast(),
                mr.psets.cast(),
                mr.pb.key_dim,
                mr.pb.is_per_fact,
                mr.use_vq_cells,
            )?
        {
            Ok(weight)
        } else {
            Ok(0)
        }
    }
}
pub(crate) unsafe fn batch_reset_impl(mr: &mut CMapPreagg<'_>) {
    unsafe {
        let u = mr.run;
        let nel = u.nel().max(0) as usize;
        for c in 0..nel {
            sift_pg_base::guard::opt_slice_mut(mr.ev[c].valid_mut_ptr(), VEC_WORDS).fill(0);
        }
        if mr.month_key_idx >= 0 && !mr.dim_ctx.month_shifted {
            u.out().clear_valid(u.key_slot(mr.month_key_idx));
        }
        if mr.use_month_cells {
            let nkeys = mr.run.spec().keys.len();
            for i in 0..nkeys.min(SIFT_AGG_MAX_KEYS) {
                if mr.rpay[i] >= 0 {
                    mr.rvec[i].all_valid = false;
                    sift_pg_base::guard::opt_slice_mut(mr.rvalid[i], VEC_WORDS).fill(0);
                }
            }
        }
        sift_agg_map_dim_batch_reset(mr);
    }
}
unsafe fn cell_acc_impl(
    mr: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    (agg, bound): (&CSiftAggCall, &BoundAgg),
    n: u64,
    nv: u64,
    whole: bool,
    out: *mut Acc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let meas = bound.meas;
        let ar = &mut *out;
        *ar = Acc { n: 0, v0: 0, v1: 0, aux: 0 };
        if meas == MAP_DIST_ONLY {
            return Ok(());
        }
        if meas == MAP_ROWS_ONLY {
            ar.n = if mr.pb.nn_meas >= 0 && mr.pb.nn_dim < 0 && !mr.pb.enum_direct {
                cell.measure(mr.pb.nn_meas).count_nonnull as i64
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
            let dim = -2 - meas;
            ar.n = if cell.is_null(dim) { 0 } else { n as i64 };
        } else if whole {
            let pm = cell.measure(meas);
            if !crate::preagg::cells::sift_agg_preagg_try_meas_acc(ptr::from_ref(agg).cast(), pm, out) {
                sift_pg_map_float_overflow()?;
                return Ok(());
            }
        }
        if mr.scope_mult > 1 && meas != MAP_ROWS_COUNT {
            let _ = sift_agg_scope_scale_acc(ptr::from_ref(agg).cast(), out, mr.scope_mult);
        }
        Ok(())
    }
}
pub(crate) unsafe fn emit_cells_impl(
    mr: &mut CMapPreagg<'_>,
    ndist: c_int,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        prep_batch_rs(mr, n, true)?;
        if mr.run.out().none_active() {
            return Ok(());
        }
        emit_group_rs(mr, ndist, n)
    }
}
unsafe fn batch_push_impl(mr: &mut CMapPreagg<'_>, mut n: u32) -> Result<u32, sift_host::SiftError> {
    n += 1;
    if (n as usize) < VEC_LEN {
        return Ok(n);
    }
    unsafe {
        emit_cells_impl(mr, 0, n)?;
        batch_reset_impl(mr);
    }
    Ok(0)
}
unsafe fn push_bins_impl(
    mr: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    mut n: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let bins = cell.bins();
        let (mut left, mut whole) = (cell.row_count, true);
        let (aggs, bound) = (mr.run.aggs(), mr.pb.aggs);
        let aggs = aggs.iter().zip(bound.as_slice());
        let (naggs, acc) = (aggs.len(), mr.acc);
        for b in 0..=SIFT_PAG_NBINS {
            let cnt = if b < SIFT_PAG_NBINS { u64::from(bins[b]) } else { left };
            if b < SIFT_PAG_NBINS {
                left = left.wrapping_sub(cnt);
            }
            if cnt == 0 {
                continue;
            }
            crate::map_helpers::map_cell_dims_rs(mr, cell, n)?;
            crate::map_helpers::map_bin_value_range(mr, cell.cube(), b as i32, n as usize..n as usize + 1)?;
            for (j, agg) in aggs.clone().enumerate() {
                let dst = acc.add((n as usize) * naggs + j);
                cell_acc_impl(mr, cell, agg, cnt, if b < SIFT_PAG_NBINS { cnt } else { 0 }, whole, dst)?;
            }
            whole = false;
            n = batch_push_impl(mr, n)?;
        }
        Ok(n)
    }
}
unsafe fn fold_cell_count_only(
    mr: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    n: u32,
    cnt: u64,
) -> Result<u32, sift_host::SiftError> {
    if cnt == 0 {
        return Ok(n);
    }
    unsafe {
        let (aggs, bound) = (mr.run.aggs(), mr.pb.aggs);
        let aggs = aggs.iter().zip(bound.as_slice());
        let (naggs, acc) = (aggs.len(), mr.acc);
        crate::map_helpers::map_cell_dims_rs(mr, cell, n)?;
        for (j, agg) in aggs.enumerate() {
            let dst = acc.add((n as usize) * naggs + j);
            cell_acc_impl(mr, cell, agg, cnt, cnt, false, dst)?;
        }
        Ok(batch_push_impl(mr, n)?)
    }
}
unsafe fn fold_cell_enum_group(
    mr: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    mut n: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let values = cell.values();
        let counts = if mr.pb.enum_nn { cell.values_with_measure() } else { values.rows };
        let pd = &*mr.pb.enum_dict.cast::<CLivePartDict>();
        let (ec, nd) = (mr.pb.enum_group_col as usize, pd.n as usize);
        let ev_data = mr.ev[ec].data_mut_ptr().cast::<CSiftStrView>();
        let ev_valid = mr.ev[ec].valid_mut_ptr();
        let offs = opt_slice(pd.off, nd + 1);
        for s in 0..4 {
            let cnt = u64::from(counts[s]);
            if values.hash[s] == 0 || cnt == 0 {
                continue;
            }
            for dc in 0..nd {
                let o0 = offs[dc] as usize;
                let o1 = offs[dc + 1] as usize;
                let ds = opt_slice(pd.bytes.cast::<u8>().add(o0), o1 - o0);
                if pag_enum_hash(ds) == values.hash[s] {
                    *ev_data.add(n as usize) = make_str_view(ds.as_ptr(), (o1 - o0) as u32);
                    *ev_valid.add((n as usize) >> 6) |= 1u64 << ((n as usize) & 63);
                    n = fold_cell_count_only(mr, cell, n, cnt)?;
                    break;
                }
            }
        }
        Ok(n)
    }
}
pub(crate) unsafe fn fold_cell_one_impl(
    map: &mut CMapPreagg<'_>,
    cell: StoredCell<'_>,
    cmatch: u32,
    mut n: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let use_mc = map.use_month_cells;
        let pb_bcol = map.pb.bcol;
        let pb_bin_direct = map.pb.bin_direct;
        let pb_enum_group_col = map.pb.enum_group_col;
        let pb_enum_where = map.pb.enum_where;
        let pb_enum_where_hash = map.pb.enum_where_hash;
        let pb_enum_nn = map.pb.enum_nn;
        let pb_where_bm = map.pb.where_bin_mask;
        let pb_enum_direct = map.pb.enum_direct;
        let (aggs, bound) = (map.run.aggs(), map.pb.aggs);
        let aggs = aggs.iter().zip(bound.as_slice());
        let (naggs, acc) = (aggs.len(), map.acc);
        for p in 0..cmatch {
            map.has_period_row = use_mc;
            if use_mc {
                map.period_row = map.match_rows.row(p);
            }
            if pb_bcol >= 0 && !pb_bin_direct {
                n = push_bins_impl(map, cell, n)?;
                continue;
            }
            if pb_enum_group_col >= 0 {
                n = fold_cell_enum_group(map, cell, n)?;
                continue;
            }
            if pb_enum_where {
                let cnt = sift_agg_map_enum_hash_count(cell, pb_enum_where_hash, pb_enum_nn);
                n = fold_cell_count_only(map, cell, n, cnt)?;
                continue;
            }
            crate::map_helpers::map_cell_dims_rs(map, cell, n)?;
            if pb_bcol >= 0 && pb_bin_direct {
                let Some((bcnt, wcnt)) = map_bin_direct_counts(&cell.bins(), cell.row_count, pb_where_bm) else {
                    continue;
                };
                for (j, agg) in aggs.clone().enumerate() {
                    let dst = acc.add((n as usize) * naggs + j);
                    if agg.0.fclause > 0 {
                        let cnt = map_bin_mask_sum(&bcnt, agg.1.bin_mask);
                        cell_acc_impl(map, cell, agg, cnt, cnt, false, dst)?;
                    } else if pb_where_bm != 0x3F {
                        cell_acc_impl(map, cell, agg, wcnt, wcnt, false, dst)?;
                    } else {
                        cell_acc_impl(
                            map,
                            cell,
                            agg,
                            cell.row_count,
                            cell.row_count.wrapping_sub(bcnt[SIFT_PAG_NBINS]),
                            true,
                            dst,
                        )?;
                    }
                }
            } else {
                for (j, agg) in aggs.clone().enumerate() {
                    let fc = agg.0.fclause;
                    let cnt = if pb_enum_direct {
                        map_enum_count(&map.pb, cell, (fc > 0).then_some(agg.1))
                    } else {
                        cell.row_count
                    };
                    let dst = acc.add((n as usize) * naggs + j);
                    cell_acc_impl(
                        map,
                        cell,
                        agg,
                        cnt,
                        if pb_enum_direct { cnt } else { 0 },
                        !pb_enum_direct || fc == 0,
                        dst,
                    )?;
                }
            }
            n = batch_push_impl(map, n)?;
        }
        Ok(n)
    }
}
