mod ambig;
mod decode;

use crate::common::err_failed;
use crate::preagg::core::CSiftPreaggReads;
use crate::preagg::dist::sift_agg_preagg_cell_month;
use crate::preagg::dist::verify::elem_cell_passes_inner;
use crate::preagg::elem::{sift_agg_preagg_find_meas, sift_agg_preagg_mapped_masks_pass};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::preagg::elem_where::ElemWhereCache;
use crate::preagg::scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::two::core::abi::{
    CTwoPartBind, CTwoPreaggCtx, TWO_MAX_MEAS, TWO_STAR_MAX_DIMS, pag_fact_bins, pag_fact_count,
    pag_fact_meas, pag_group, pag_measure, stored_slot, two_preagg_cell_fcnt,
};
use crate::two::core::comp::two_preagg_entity_present;
use crate::two::core::pg::{sift_f2pg_two_gran_read, sift_f2pg_two_rstat_inc};
use crate::two::fill::derived::two_preagg_read_rel;
use crate::two::shared::cache::two_preagg_shared_read_gran;
use crate::two::star_read::{CSiftPreaggReadSpec, ProjMasks, merge_shared_proj_masks, spec_key};
use ambig::{AmbigCell, MAX_AMBIG_CELLS, ResolveAmbiguousArgs, resolve_ambiguous_null_sub_cells};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_abi::format::{SIFT_PCUBE_KIND, SIFT_PCUBE_PER_FACT};
use sift_f2_agg::two_preagg::cohort::{RollupCellIndex, match_pair_rollup_dims};
use sift_f2_agg::two_preagg::comp_exec::{
    NullSubBinAction, NullSubBinVerifyArgs, STWO_AGG_BIN_COUNT, STWO_AGG_FACT_COUNT,
    verify_null_sub_bin_action,
};
use sift_f2_agg::two_preagg::par_reduce::month_in_plan;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
use sift_host::SiftError;

#[inline]
unsafe fn alloc_zmask(ncells: u32, err: &mut SiftErrBuf) -> Option<*mut u64> {
    let zmask = unsafe {
        crate::two::core::abi::alloc_typed_mcxt::<u64>(
            ptr::null_mut(),
            ncells as usize,
            0,
            true,
            err,
        )
    };
    if zmask.is_null() || err_failed(err) {
        None
    } else {
        Some(zmask)
    }
}

fn find_pair_rollup_cube(
    pb: &CTwoPartBind,
    cd: &CSiftPreaggCubeDesc,
    sub_dim: usize,
    dim_map: &mut [c_int; SIFT_PREAGG_MAX_DIMS],
    parent_dim: &mut [c_int; SIFT_PREAGG_MAX_DIMS],
    rnn_meas_out: &mut c_int,
) -> c_int {
    let kind_mask = SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT;
    let cn = usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS);
    unsafe {
        let pp = &*pb.pp;
        for k in 0..(pp.hdr.ncubes as usize) {
            let rcd = &*(&pp.cube[k] as *const _ as *const CSiftPreaggCubeDesc);
            let rn = usize::from(rcd.ndims).min(SIFT_PREAGG_MAX_DIMS);
            let Some((dm, pm)) = match_pair_rollup_dims(
                cd.flags,
                cd.bin_meas,
                [cd.bin_cut[0].to_bits(), cd.bin_cut[1].to_bits()],
                &cd.dim_leaf[..cn],
                &cd.dim_kind[..cn],
                rcd.flags,
                rcd.bin_meas,
                [rcd.bin_cut[0].to_bits(), rcd.bin_cut[1].to_bits()],
                &rcd.dim_leaf[..rn],
                &rcd.dim_kind[..rn],
                kind_mask,
                sub_dim,
            ) else {
                continue;
            };
            dim_map[..cn].copy_from_slice(&dm);
            parent_dim[..rn].copy_from_slice(&pm);
            if pb.nn_meas >= 0 {
                let rm =
                    sift_agg_preagg_find_meas(rcd, c_int::from(cd.meas_leaf[pb.nn_meas as usize]));
                if rm < 0 {
                    continue;
                }
                *rnn_meas_out = rm;
            } else {
                *rnn_meas_out = -1;
            }
            return k as i32;
        }
        -1
    }
}
unsafe fn verify_null_sub_with_bins(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CPreaggGran,
    sel: *const u32,
    nsel: u32,
    sub_dim: c_int,
    subtract: bool,
    star: *const CSiftPreaggReadSpec,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        if !star.is_null() && (((*star).bound_mask >> (sub_dim as u32)) & 1) != 0 {
            ctx.gran_data_rejected = true;
            return false;
        }
        let cdr = &*cd;
        let mut dim_map: [c_int; SIFT_PREAGG_MAX_DIMS] = [0; SIFT_PREAGG_MAX_DIMS];
        let mut parent_dim: [c_int; SIFT_PREAGG_MAX_DIMS] = [0; SIFT_PREAGG_MAX_DIMS];
        let mut rnn_meas = -1;
        let rcube = find_pair_rollup_cube(
            &ctx.pb,
            cdr,
            sub_dim as usize,
            &mut dim_map,
            &mut parent_dim,
            &mut rnn_meas,
        );
        if rcube < 0 {
            ctx.gran_data_rejected = true;
            return false;
        }
        let gr = &*gran;
        let sel_s = opt_slice(sel, nsel as usize);
        let mut null_sub_cells: Vec<u32> = Vec::new();
        for &c in sel_s {
            let grp = &*pag_group(cdr, gr.cells, c);
            if ((grp.dim_null_mask >> (sub_dim as u32)) & 1) != 0 {
                null_sub_cells.push(c);
            }
        }
        if null_sub_cells.is_empty() {
            let Some(zmask) = alloc_zmask(gr.ncells, &mut *err) else {
                return false;
            };
            ctx.null_sub_zero_mask = zmask;
            return true;
        }
        let offer = &*o;
        let rcd_ptr = &(*ctx.pb.pp).cube[rcube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let rcd = &*rcd_ptr;
        let rnd = usize::from(rcd.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let cnd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let read_rel = two_preagg_read_rel(&ctx.pb, offer);
        let read_gen = if !ctx.pb.record.is_null() {
            (*ctx.pb.record).link.derived_gen
        } else {
            (*offer.desc.cast::<CSiftPartDesc>()).part_gen
        };
        let read_slot = stored_slot(ctx.pb.record, offer.g);
        let mut rspec = <CSiftPreaggReadSpec as FromZeros>::new_zeroed();
        if !star.is_null() {
            let sr = &*star;
            for d in 0..cnd {
                if (sr.bound_mask & (1u16 << d)) == 0 {
                    continue;
                }
                let rd = dim_map[d];
                if rd >= 0 && (rd as usize) < SIFT_PREAGG_MAX_DIMS {
                    let rdu = rd as usize;
                    rspec.bound_mask |= 1u16 << rdu;
                    rspec.dim_bound[rdu] = sr.dim_bound[d];
                }
            }
        }
        let mut rmasks = ProjMasks {
            dim_mask: ((1u32 << rnd) - 1) as u16,
            meas_mask: if rnn_meas >= 0 && (rnn_meas as usize) < 16 {
                1u16 << (rnn_meas as u32)
            } else {
                0
            },
            dist_mask: 0,
            sketch_mask: 0,
            need_bins: true,
            need_fact: true,
        };
        merge_shared_proj_masks(ctx, ctx.pb.pp, rcube, rcd, offer.rows_pass, &mut rmasks);
        rmasks.dim_mask |= rspec.bound_mask;
        rmasks.apply_to(&mut rspec);
        let rspec_key = spec_key(rcd, &rspec);
        let rspec_ptr: *const CSiftPreaggReadSpec =
            if !subtract && (*ctx.pb.pp).wire_layout == crate::two::core::abi::TWO_PAG_WIRE_SOA {
                &rspec
            } else {
                ptr::null()
            };
        let mut rgran = CPreaggGran::default();
        if !ctx.shared.is_null() && !subtract {
            two_preagg_shared_read_gran(
                ctx.shared.cast(),
                read_rel.cast(),
                read_gen,
                ctx.pb.pp,
                rcube,
                read_slot,
                rspec_ptr,
                rspec_key,
                &mut rgran,
                &mut *err,
            );
        } else {
            let _ = crate::guard::run_ffi(err, || {
                sift_f2pg_two_gran_read(
                    read_rel, ctx.pb.pp, rcube, read_slot, true, rspec_ptr, &mut rgran,
                )
            });
        }
        return_on_error!(err, false);
        if rgran.ncells > 0 && subtract {
            let mut rdict = [<CSiftKeyDict as FromZeros>::new_zeroed(); SIFT_PREAGG_MAX_DIMS];
            for rd in 0..rnd {
                rdict[rd] = ctx.pb.dict[parent_dim[rd] as usize];
            }
            let mut reads = CSiftPreaggReads {
                meas: 0,
                minmax: 0,
                float_sum: 0,
                dist: 0,
                per_fact: true,
                _pad0: [0; 31],
            };
            if (0..TWO_MAX_MEAS as i32).contains(&rnn_meas) {
                reads.meas |= 1u32 << (rnn_meas as u32);
            }
            if rcd.bin_meas > 0 {
                reads.meas |= 1u32 << (u32::from(rcd.bin_meas) - 1);
            }
            if !crate::two::core::abi::call_elem_live_subtract(
                ctx,
                o,
                rcd_ptr,
                rdict.as_ptr(),
                &reads,
                &mut rgran,
                &mut *err,
            ) {
                ctx.gran_data_rejected = true;
                return false;
            }
        }
        if rgran.ncells == 0 {
            ctx.gran_data_rejected = true;
            return false;
        }
        let Some(zmask) = alloc_zmask(gr.ncells, &mut *err) else {
            return false;
        };
        let ntargets = null_sub_cells.len();
        let mut target_idx = RollupCellIndex::new(rnd, ntargets);
        for (ti, &c) in null_sub_cells.iter().enumerate() {
            let grp = &*pag_group(cdr, gr.cells, c);
            target_idx.insert_projected(
                ti as u32,
                cnd,
                grp.dim_null_mask,
                &grp.keys[..cnd],
                sub_dim as usize,
                &dim_map[..cnd],
            );
        }
        let mut rgran_cell = vec![u32::MAX; ntargets];
        let mut found = 0usize;
        for rc in 0..rgran.ncells {
            let rgrp = &*pag_group(rcd, rgran.cells, rc);
            if rgrp.row_count != 0
                && let Some(ti) = target_idx.lookup_rollup(rgrp.dim_null_mask, &rgrp.keys[..rnd])
            {
                let tiu = ti as usize;
                if rgran_cell[tiu] == u32::MAX {
                    rgran_cell[tiu] = rc;
                    found += 1;
                    if found == ntargets {
                        break;
                    }
                }
            }
        }
        let mut sum_fcnt = vec![0u64; ntargets];
        let mut nonnull_bins = vec![[0u64; 6]; ntargets];
        let mut sub_dim_has_pred = false;
        if !offer.rows_pass && !ctx.u.is_null() && !ctx.pb.eb.pred_dim.is_null() {
            let npred = (*ctx.u).ps.npred.max(0) as usize;
            for k in 0..npred {
                if *ctx.pb.eb.pred_dim.add(k) == sub_dim {
                    sub_dim_has_pred = true;
                    break;
                }
            }
        }
        let scan_sel_only = ctx.eev.is_null()
            && (ctx.ext.is_null() || (*ctx.ext).mapped_null_elem_mask == 0)
            && !sub_dim_has_pred;
        let mut accum_cell = |c: u32| {
            let cgrp_p = pag_group(cdr, gr.cells, c);
            let cgrp = &*cgrp_p;
            if cgrp.row_count != 0
                && let Some(ti) = target_idx.project_and_lookup(
                    cnd,
                    cgrp.dim_null_mask,
                    &cgrp.keys[..cnd],
                    sub_dim as usize,
                    &dim_map[..cnd],
                )
            {
                let fcnt = two_preagg_cell_fcnt(cdr, &ctx.pb, cgrp_p);
                let tiu = ti as usize;
                sum_fcnt[tiu] = sum_fcnt[tiu].wrapping_add(fcnt);
                if ((cgrp.dim_null_mask >> (sub_dim as u32)) & 1) == 0 {
                    let cb = &*pag_fact_bins(cdr, cgrp_p);
                    let mut cb_sum = 0u64;
                    for b in 0..5 {
                        let v = u64::from(cb[b]);
                        nonnull_bins[tiu][b] = nonnull_bins[tiu][b].saturating_add(v);
                        cb_sum = cb_sum.saturating_add(v);
                    }
                    let c_null = if fcnt >= cb_sum { fcnt - cb_sum } else { fcnt };
                    nonnull_bins[tiu][5] = nonnull_bins[tiu][5].saturating_add(c_null);
                }
            }
        };
        if scan_sel_only {
            for &c in sel_s {
                accum_cell(c);
            }
        } else {
            for c in 0..gr.ncells {
                accum_cell(c);
            }
        }
        let mut ok = true;
        let mut ambig: Vec<AmbigCell> = Vec::new();
        for (ti, &c) in null_sub_cells.iter().enumerate() {
            let rc = rgran_cell[ti];
            if rc == u32::MAX {
                ok = false;
                break;
            }
            let grp_p = pag_group(cdr, gr.cells, c);
            let s_fcnt = sum_fcnt[ti];
            let rgrp_p = pag_group(rcd, rgran.cells, rc);
            let n1 = if rnn_meas >= 0 {
                (*pag_fact_meas(rcd, rgrp_p, rnn_meas)).count_nonnull
            } else {
                pag_fact_count(rcd, rgrp_p)
            };
            let fcnt0 = two_preagg_cell_fcnt(cdr, &ctx.pb, grp_p);
            let bins0 = *pag_fact_bins(cdr, grp_p);
            let bins1 = *pag_fact_bins(rcd, rgrp_p);
            let nn_bins = nonnull_bins[ti];
            let (mut cell_zm, mut cell_ambig, mut m) = (0u64, 0u64, (*ctx.plan).rewrite_dist_id);
            while m != 0 {
                let j = m.trailing_zeros() as usize;
                m &= m - 1;
                let src = (*ctx.plan).agg[j].src as u8;
                if src == STWO_AGG_FACT_COUNT {
                    cell_zm |= 1u64 << (j as u32);
                } else if src == STWO_AGG_BIN_COUNT {
                    match verify_null_sub_bin_action(NullSubBinVerifyArgs {
                        fcnt0,
                        bins0,
                        n1,
                        bins1,
                        s_fcnt,
                        nonnull_bins: nn_bins,
                        mask: ctx.pb.bin_mask[j],
                    }) {
                        NullSubBinAction::ZeroArm0 => cell_zm |= 1u64 << (j as u32),
                        NullSubBinAction::KeepArm0 => {}
                        NullSubBinAction::Ambiguous => {
                            cell_ambig |= 1u64 << (j as u32);
                        }
                    }
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                break;
            }
            if cell_ambig != 0 {
                if ambig.len() >= MAX_AMBIG_CELLS {
                    ok = false;
                    break;
                }
                ambig.push(AmbigCell {
                    cell: c,
                    fcnt0,
                    bins0,
                    n1,
                    bins1,
                    agg_mask: cell_ambig,
                });
            }
            *zmask.add(c as usize) = cell_zm;
        }
        if ok && !ambig.is_empty() {
            ok = resolve_ambiguous_null_sub_cells(ResolveAmbiguousArgs {
                ctx,
                o,
                cd,
                gran,
                sub_dim: sub_dim as usize,
                subtract,
                ambig: &ambig,
                zmask,
                err,
            });
        }
        if !ok {
            ctx.gran_data_rejected = true;
            return false;
        }
        ctx.null_sub_zero_mask = zmask;
        true
    }
}
pub(crate) unsafe fn two_preagg_pair_verify_null_sub(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CPreaggGran,
    sel: *const u32,
    nsel: u32,
    sub_dim: c_int,
    subtract: bool,
    star: *const CSiftPreaggReadSpec,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        if ctx.ext.is_null()
            || !(*ctx.ext).pair_rollup_ok
            || !ctx.pb.is_list
            || ((*cd).flags & SIFT_PCUBE_PER_FACT) == 0
        {
            ctx.gran_data_rejected = true;
            return false;
        }
        let (mut has_bin, mut m) = (false, (*ctx.plan).rewrite_dist_id);
        while m != 0 {
            let j = m.trailing_zeros() as usize;
            m &= m - 1;
            let src = (*ctx.plan).agg[j].src as u8;
            if src == STWO_AGG_BIN_COUNT {
                has_bin = true;
            } else if src != STWO_AGG_FACT_COUNT {
                ctx.gran_data_rejected = true;
                return false;
            }
        }
        if has_bin {
            return verify_null_sub_with_bins(
                ctx, o, cd, gran, sel, nsel, sub_dim, subtract, star, err,
            );
        }
        let gr = &*gran;
        let Some(zmask) = alloc_zmask(gr.ncells, err) else {
            return false;
        };
        let (cdr, rw) = (&*cd, (*ctx.plan).rewrite_dist_id);
        for &c in opt_slice(sel, nsel as usize) {
            let grp = &*pag_group(cdr, gr.cells, c);
            if ((grp.dim_null_mask >> (sub_dim as u32)) & 1) != 0 {
                *zmask.add(c as usize) = rw;
            }
        }
        ctx.null_sub_zero_mask = zmask;
        true
    }
}

unsafe fn two_preagg_cell_passes(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    npred: c_int,
    ew_cache: &mut ElemWhereCache,
) -> Result<bool, SiftError> {
    unsafe {
        let grpr = &*grp;
        if ctx.mplan.partial {
            let md = ctx.mplan.month_dim;
            if md < 0 || ((grpr.dim_null_mask >> (md as u32)) & 1) != 0 {
                return Ok(false);
            }
            let months = opt_slice(ctx.mplan.months, ctx.mplan.nmonths.max(0) as usize);
            if !month_in_plan(months, sift_agg_preagg_cell_month(&*cd, &*grp, md)) {
                return Ok(false);
            }
        }
        if !elem_cell_passes_inner(
            o,
            (*ctx.u).ps.pred,
            npred,
            cd,
            ctx.pb.dict.as_ptr(),
            grp,
            &ctx.pb.pbind,
            &ctx.pb.eb,
            ctx.psets.cast(),
            ctx.pb.key_dim,
            ctx.pb.is_list,
            ctx.use_vq_cells,
        ) {
            return Ok(false);
        }
        if !ctx.ext.is_null()
            && !sift_agg_preagg_mapped_masks_pass(
                ctx.pb.cdim.as_ptr(),
                (*ctx.ext).mapped_notnull_elem_mask & !ctx.pb.gran_nn_mask,
                (*ctx.ext).mapped_null_elem_mask,
                grp,
            )
        {
            return Ok(false);
        }
        if ctx.pb.nn_meas >= 0 {
            let m = if ctx.pb.is_list {
                pag_fact_meas(&*cd, grp, ctx.pb.nn_meas)
            } else {
                pag_measure(grp, ctx.pb.nn_meas)
            };
            if (*m).count_nonnull == 0 {
                return Ok(false);
            }
        }
        if !two_preagg_entity_present(ctx, &*o, grpr) {
            return Ok(false);
        }
        if ctx.eev.is_null() {
            return Ok(true);
        }
        ew_cache.passes(
            grp,
            ctx.pb.cdim.as_ptr(),
            ctx.pb.dict.as_ptr(),
            ctx.ev.as_ptr(),
            ctx.eev,
            ctx.eev_cols,
        )
    }
}

pub(crate) unsafe fn two_preagg_filter_cells(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    cells: *const c_void,
    ncells: u32,
    pass: *mut bool,
    sel: *mut u32,
) -> Result<u32, SiftError> {
    unsafe {
        let cdr = &*cd;
        let ps = &(*ctx.u).ps;
        let dims = if !o.is_null() && (*o).rows_pass {
            &[]
        } else {
            opt_slice(ctx.pb.eb.pred_dim, ps.npred.max(0) as usize)
        };
        let mut checked = 0u64;
        let mut nsel = 0u32;
        if let Some(ranges) = crate::preagg::elem::CellRanges::bind(cdr, ps.pred, dims) {
            let fast_path = !ctx.mplan.partial
                && ctx.pb.pbind.nf_dim < 0
                && ranges.remaining <= 0
                && ctx.pb.eb.vq.is_null()
                && ctx.eev.is_null()
                && (ctx.sp.entity_star.is_null() || ctx.sp.entity_raw_leaf < 0);
            if fast_path {
                let is_list = ctx.pb.is_list;
                let fact_off = cdr.fact_offset();
                let key_dim = ctx.pb.key_dim;
                let nfdims = (ctx.pb.eb.nfdims.max(0) as usize).min(TWO_STAR_MAX_DIMS);
                let mut fdim_has_last = [false; TWO_STAR_MAX_DIMS];
                let mut fdim_last_key = [0i64; TWO_STAR_MAX_DIMS];
                let mut fdim_last_ok = [false; TWO_STAR_MAX_DIMS];
                let nn_mask = if ctx.ext.is_null() {
                    0
                } else {
                    (*ctx.ext).mapped_notnull_elem_mask & !ctx.pb.gran_nn_mask
                };
                let null_mask = if ctx.ext.is_null() {
                    0
                } else {
                    (*ctx.ext).mapped_null_elem_mask
                };
                let has_mapped_masks = (nn_mask | null_mask) != 0;
                let nn_meas = ctx.pb.nn_meas;
                for c in 0..ncells {
                    let grp_p = pag_group(cdr, cells, c);
                    let gr = &*grp_p;
                    let ok = if gr.row_count != 0 {
                        checked += 1;
                        let mut p = ranges.passes(gr);
                        if p {
                            if is_list {
                                p = core::ptr::read_unaligned(
                                    grp_p.byte_add(fact_off).cast::<u64>(),
                                ) != 0;
                            } else if key_dim >= 0 {
                                p = ((gr.dim_null_mask >> (key_dim as u32)) & 1) == 0;
                            }
                        }
                        if p && nfdims > 0 {
                            for i in 0..nfdims {
                                let fd = ctx.pb.eb.fdim_cube[i];
                                if fd < 0 || ((gr.dim_null_mask >> (fd as u32)) & 1) != 0 {
                                    p = false;
                                    break;
                                }
                                let k = gr.keys[fd as usize];
                                let hit = if fdim_has_last[i] && fdim_last_key[i] == k {
                                    fdim_last_ok[i]
                                } else {
                                    let fdim = (*ctx.pb.eb.fdims.add(i)).dim;
                                    let res = !fdim.is_null()
                                        && crate::abi_readers::star_dim_has(fdim.cast(), k);
                                    fdim_has_last[i] = true;
                                    fdim_last_key[i] = k;
                                    fdim_last_ok[i] = res;
                                    res
                                };
                                if !hit {
                                    p = false;
                                    break;
                                }
                            }
                        }
                        if p && has_mapped_masks {
                            p = sift_agg_preagg_mapped_masks_pass(
                                ctx.pb.cdim.as_ptr(),
                                nn_mask,
                                null_mask,
                                grp_p,
                            );
                        }
                        if p && nn_meas >= 0 {
                            let m = if is_list {
                                pag_fact_meas(cdr, grp_p, nn_meas)
                            } else {
                                pag_measure(grp_p, nn_meas)
                            };
                            p = (*m).count_nonnull != 0;
                        }
                        p
                    } else {
                        false
                    };
                    *pass.add(c as usize) = ok;
                    if ok {
                        *sel.add(nsel as usize) = c;
                        nsel += 1;
                    }
                }
            } else {
                let mut ew_cache = ElemWhereCache::new(ctx.pb.cdim.as_ptr(), ctx.eev_cols);
                for c in 0..ncells {
                    let grp_p = pag_group(cdr, cells, c);
                    let ok = if (*grp_p).row_count != 0 {
                        checked += 1;
                        ranges.passes(&*grp_p)
                            && two_preagg_cell_passes(
                                ctx,
                                o,
                                cd,
                                grp_p,
                                ranges.remaining,
                                &mut ew_cache,
                            )?
                    } else {
                        false
                    };
                    *pass.add(c as usize) = ok;
                    if ok {
                        *sel.add(nsel as usize) = c;
                        nsel += 1;
                    }
                }
            }
        } else {
            sift_pg_base::guard::opt_slice_mut(pass, ncells as usize).fill(false);
            for c in 0..ncells {
                if (*pag_group(cdr, cells, c)).row_count != 0 {
                    checked += 1;
                }
            }
        }
        if checked > 0 {
            sift_f2pg_two_rstat_inc(5, checked);
        }
        Ok(nsel)
    }
}
