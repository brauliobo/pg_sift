use super::par::{two_preagg_batch_add, two_preagg_batch_is_sync, two_preagg_batch_sel_scratch};
use super::par_batch::{two_preagg_batch_acquire_cx, two_preagg_batch_return_cx};
use crate::common::{call_eb, finish_out, sift_host_pg_mcxt_reset};
use crate::map::cohort_kmap::two_preagg_filter_cells;
use crate::preagg::dist::{
    sift_agg_preagg_dist3_cells_ok, sift_agg_preagg_elem_cal_ok, sift_agg_preagg_elem_post_vis_ok,
    sift_agg_preagg_elem_verify_cells,
};
use crate::preagg::elem::sift_agg_preagg_preds_pass_or_partial;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, CSiftPreaggMonthPlan, sift_agg_preagg_partial_months,
};
use crate::two::core::abi::{
    CTwoPreaggCtx, TWO_DERIVED_BATCH_CD, TWO_GDESC_HAS_PREAGG, TWO_MAX_AGGS, TWO_PAG_WIRE_SOA,
    TWO_PPASS_FULL, TWO_PPASS_NONE, TWO_PREAGG_DEAD_MAX, TWO_SEC_DERIVED_LIST, dead_baked,
    gran_nulls_all_have, gran_nulls_none_have_mask, reads_for_aggs, stored_slot,
};
use crate::two::core::comp::{
    two_preagg_entity_gran_ok, two_preagg_pair_gran_ok, two_preagg_pair_note_gran,
    two_preagg_verify_ext_gran, two_preagg_verify_month_unit,
};
use crate::two::core::pg::{
    sift_agg_preagg_rows_known, sift_f2pg_two_gran_nulls_read, sift_f2pg_two_gran_read,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_note_elem_hit, sift_f2pg_two_rel_has_emb_preagg,
};
use crate::two::core::spine::two_preagg_verify_jexpr_gran;
use crate::two::fill::derived::{
    sift_derived_list_gran_ok, two_preagg_bind_or_try_granule, two_preagg_read_rel,
};
use crate::two::shared::cache::{
    two_preagg_has_viable_stored, two_preagg_shared_read_gran, two_preagg_shared_sel_get,
};
use crate::two::star_read::{CSiftPreaggReadSpec, StarReadScratch, two_preagg_star_read_spec};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_PART_EXT_PREAGG, SIFT_PCUBE_PER_FACT};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::comp_exec::STWO_AGG_BIN_COUNT;
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::group_cells::sift_agg_group_takes_cells;
use sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_dead_rows;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
unsafe fn prep_partial_months(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    rdim: *const sift_pg_agg_plan::plan::abi::star::CSiftStarDim,
    month_dim: c_int,
    date_leaf: c_int,
) -> bool {
    unsafe {
        if !sift_agg_preagg_elem_cal_ok(
            o,
            ctx.pcx,
            ctx.month_leaf,
            &mut ctx.pb.pbind,
            &mut ctx.pb.eb,
            &mut ctx.has_const_month,
            &mut ctx.const_month,
        ) {
            return false;
        }
        if !sift_agg_preagg_partial_months(
            o,
            ctx.pcx,
            cd,
            (*ctx.u).ps.pred,
            (*ctx.u).ps.npred,
            ctx.pb.eb.pred_dim,
            rdim,
            ctx.range_leaf,
            true,
            ctx.rpay.as_ptr(),
            (*ctx.outer_spec).nkeys,
            (&raw mut ctx.pb.pbind).cast(),
            (&raw const ctx.pb.eb).cast(),
            month_dim,
            date_leaf,
            &mut ctx.match_rows,
            &mut ctx.match_cap,
            &mut ctx.mplan,
        ) {
            ctx.gran_no_months = true;
            return false;
        }
        true
    }
}
unsafe fn two_preagg_try_cube(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    dry_run: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let offer = &*o;
        let allow_partial = ctx.allow_partial_month
            && !(!ctx.pb.derived.is_null()
                && crate::two::core::abi::dlp_lookup_stale(ctx.pb.derived));
        ctx.mplan = CSiftPreaggMonthPlan {
            partial: false,
            any_boundary: false,
            month_dim: -1,
            date_leaf: -1,
            nmonths: 0,
            months: ptr::null_mut(),
        };
        ctx.gran_partial = false;
        ctx.gran_no_months = false;
        let cd = &(*ctx.pb.pp).cube[ctx.pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let mut pm_dim = -1;
        let mut pm_leaf = -1;
        let ppass = sift_agg_preagg_preds_pass_or_partial(
            o,
            ctx.pcx,
            (*ctx.u).ps.pred,
            (*ctx.u).ps.npred,
            ctx.psets.cast(),
            ctx.pb.eb.pred_dim,
            cd,
            &mut ctx.pb.pbind,
            allow_partial,
            &mut pm_dim,
            &mut pm_leaf,
        );
        if ppass == TWO_PPASS_NONE {
            return Ok(false);
        }
        if !sift_agg_preagg_rows_known(
            (&raw mut (*ctx.u).vet_heap).cast(),
            (&raw mut (*ctx.u).vis).cast(),
            o,
        ) {
            return Ok(false);
        }
        let mut dead = [0u16; TWO_PREAGG_DEAD_MAX];
        if (ctx.pb.stored.is_null()
            || (!sift_f2_agg::preagg::is_per_granule(
                (*ctx.pb.stored).granularity,
                (*ctx.pb.stored).has_lookup,
            ) && !dead_baked(ctx.pb.stored, ctx.pb.record, offer)))
            && sift_preagg_dead_rows(o.cast(), dead.as_mut_ptr()) != 0
        {
            return Ok(false);
        }
        let rdim: *const u8 = if ctx.range_dim >= 0 {
            (*(*ctx.u).pipe).dim[ctx.range_dim as usize].cast()
        } else {
            ptr::null()
        };
        let mut pruned = false;
        let mut nmatch = 1u32;
        if ppass == TWO_PPASS_FULL {
            if !sift_agg_preagg_elem_post_vis_ok(
                o,
                ctx.pcx,
                cd,
                rdim.cast(),
                ctx.range_leaf,
                ctx.month_leaf,
                true,
                ctx.rpay.as_ptr(),
                (*ctx.outer_spec).nkeys,
                &mut ctx.pb.pbind,
                &mut ctx.pb.eb,
                &mut ctx.use_vq_cells,
                &mut ctx.use_month_cells,
                &mut ctx.has_const_month,
                &mut ctx.const_month,
                &mut pruned,
                &mut ctx.match_rows,
                &mut ctx.match_cap,
                &mut nmatch,
            ) {
                if !allow_partial || ctx.range_dim < 0 || ctx.pb.eb.range_month_dim < 0 {
                    return Ok(false);
                }
                let md = ctx.pb.eb.range_month_dim;
                if !prep_partial_months(ctx, o, cd, rdim.cast(), md, ctx.range_leaf) {
                    return Ok(false);
                }
                ctx.use_vq_cells = false;
                ctx.use_month_cells = true;
                nmatch = 0;
            }
        } else {
            if !prep_partial_months(ctx, o, cd, rdim.cast(), pm_dim, pm_leaf) {
                return Ok(false);
            }
            ctx.use_vq_cells = false;
            ctx.use_month_cells = ctx.range_dim >= 0;
            nmatch = if ctx.range_dim >= 0 { 0 } else { 1 };
        }
        if pruned {
            if !dry_run {
                two_preagg_pair_note_gran(ctx, o);
                let delta = if offer.gd.is_null() {
                    offer
                        .desc
                        .cast::<CSiftPartDesc>()
                        .as_ref()
                        .map_or(1, |d| u64::from(d.ngranules))
                } else {
                    1
                };
                (*(*ctx.u).stats).grans_preagg += delta;
            }
            return Ok(true);
        }
        let sync = two_preagg_batch_is_sync(ctx);
        let offer_view = crate::views::OfferView::from_ref(offer);
        let read_rel = two_preagg_read_rel(&ctx.pb, offer);
        let read_gen =
            crate::two::core::abi_ops::offer_read_gen(ctx.pb.record.as_ref(), &offer_view);
        let read_slot = stored_slot(ctx.pb.record, offer_view.g());
        let subtract = !ctx.pb.stored.is_null()
            && (*ctx.pb.stored).live
            && crate::preagg::core::source_live::elem_gran_live_ok(
                &*ctx
                    .pb
                    .stored
                    .cast::<crate::preagg::core::abi::CSiftPreaggStored>(),
                &offer_view,
            )
            && (!offer.dead.is_null()
                || offer_view.pend_hit()
                || (offer_view.patch_attnum_bloom() & (*ctx.pb.stored).att_bloom) != 0
                || (!ctx.pb.record.is_null()
                    && ((*ctx.pb.record).link.src_ndead > 0
                        || ((*ctx.pb.record).link.flags & TWO_DERIVED_BATCH_CD) != 0)));
        let mut spec: CSiftPreaggReadSpec = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut star_scratch = StarReadScratch::default();
        let mut spec_key = 0u64;
        let star = if subtract || (*ctx.pb.pp).wire_layout != TWO_PAG_WIRE_SOA {
            ptr::null()
        } else {
            two_preagg_star_read_spec(
                core::ptr::from_mut(ctx).cast(),
                o,
                cd,
                &mut spec,
                &mut star_scratch,
                &mut spec_key,
            )
        };
        if ctx.pb.nn_check_cube >= 0 {
            let mut gn = sift_pg_f2_storage::host::SiftPreaggGranNulls { n: 0, pat: [0; 3] };
            let got = call_eb(|eb| {
                sift_f2pg_two_gran_nulls_read(
                    read_rel,
                    ctx.pb.pp,
                    ctx.pb.nn_check_cube,
                    read_slot,
                    &mut gn,
                    &mut *eb,
                )
            })?;
            if !got
                || !gran_nulls_none_have_mask(&gn, (*ctx.pb.pp).hdr.flags, ctx.pb.nn_check_dim_mask)
            {
                ctx.gran_data_rejected = true;
                return Ok(false);
            }
        }
        if !ctx.ext.is_null() && (*ctx.ext).pair_disjoint_ecol >= 0 {
            let sub_dim = ctx.pb.cdim[(*ctx.ext).pair_disjoint_ecol as usize];
            if sub_dim < 0 {
                ctx.gran_data_rejected = true;
                return Ok(false);
            }
            if !(*ctx.ext).pair_rollup_ok {
                let mut gn = sift_pg_f2_storage::host::SiftPreaggGranNulls { n: 0, pat: [0; 3] };
                let got = call_eb(|eb| {
                    sift_f2pg_two_gran_nulls_read(
                        read_rel,
                        ctx.pb.pp,
                        ctx.pb.cube,
                        read_slot,
                        &mut gn,
                        &mut *eb,
                    )
                })?;
                if got && gran_nulls_all_have(&gn, (*ctx.pb.pp).hdr.flags, sub_dim) {
                    ctx.gran_data_rejected = true;
                    return Ok(false);
                }
            }
        }
        let gran_cx = if sync {
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(ctx.gran_scratch_cx, eb))?;
            ctx.gran_scratch_cx
        } else {
            two_preagg_batch_acquire_cx(ctx)?
        };
        let mut queued = false;
        let run_res = (|| -> Result<bool, SiftError> {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gran_cx);
            let mut gran = CPreaggGran::default();
            if !ctx.shared.is_null() {
                call_eb(|eb| {
                    two_preagg_shared_read_gran(
                        ctx.shared.cast(),
                        read_rel.cast(),
                        read_gen,
                        ctx.pb.pp,
                        ctx.pb.cube,
                        read_slot,
                        star,
                        spec_key,
                        &mut gran,
                        &mut *eb,
                    );
                })?;
            } else if !star.is_null() {
                call_eb(|eb| {
                    sift_f2pg_two_gran_read(
                        read_rel,
                        ctx.pb.pp,
                        ctx.pb.cube,
                        read_slot,
                        true,
                        star,
                        &mut gran,
                        &mut *eb,
                    );
                })?;
                gran.read_key = spec_key;
            } else {
                call_eb(|eb| {
                    sift_f2pg_two_gran_read(
                        read_rel,
                        ctx.pb.pp,
                        ctx.pb.cube,
                        read_slot,
                        true,
                        ptr::null(),
                        &mut gran,
                        &mut *eb,
                    );
                })?;
            }
            if gran.pruned_all {
                return Ok(true);
            }
            if gran.ncells > 0 && subtract {
                let na = (*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize;
                let mut has_bin = false;
                for j in 0..na {
                    if ((*ctx.plan).agg[j].src as u8) == STWO_AGG_BIN_COUNT {
                        has_bin = true;
                    }
                }
                let reads = reads_for_aggs(
                    &*cd,
                    sift_pg_base::guard::opt_slice((*ctx.outer_spec).agg, na),
                    &ctx.pb.meas[..na],
                    ctx.pb.nn_meas,
                    has_bin,
                    ctx.pb.has_dist,
                    ((*cd).flags & SIFT_PCUBE_PER_FACT) != 0,
                );
                if !call_eb(|eb| {
                    crate::two::core::abi::call_elem_live_subtract(
                        ctx,
                        o,
                        cd,
                        ctx.pb.dict.as_ptr(),
                        &reads,
                        &mut gran,
                        &mut *eb,
                    )
                })? {
                    gran.ncells = 0;
                }
            }
            if gran.ncells == 0 {
                return Ok(false);
            }
            let has_month = if !ctx.ext.is_null() {
                (*ctx.ext).has_month
            } else {
                (*ctx.plan).month_key_idx >= 0
            };
            if !two_preagg_entity_gran_ok(ctx, o)
                || !sift_agg_preagg_elem_verify_cells(
                    o,
                    (*ctx.u).ps.pred,
                    (*ctx.u).ps.npred,
                    cd,
                    ctx.pb.dict.as_ptr(),
                    (&raw const gran).cast(),
                    &mut ctx.pb.pbind,
                    &mut ctx.pb.eb,
                    ctx.psets.cast(),
                    ctx.pb.key_dim,
                    ctx.pb.is_list,
                    ctx.use_vq_cells,
                    has_month && !ctx.has_const_month,
                )
            {
                return Ok(false);
            }
            let ssel = if !ctx.shared.is_null() {
                two_preagg_shared_sel_get(ctx, o, cd, &gran, read_rel.cast(), read_gen, read_slot)
            } else {
                ptr::null_mut()
            };
            let (mut pass, mut sel, nsel) = if !ssel.is_null() {
                (
                    (*ssel).pass.as_mut_ptr(),
                    (*ssel).sel.as_mut_ptr(),
                    (*ssel).nsel,
                )
            } else {
                let (mut p, mut s) = (ptr::null_mut(), ptr::null_mut());
                if sync {
                    two_preagg_batch_sel_scratch(ctx, gran.ncells, &mut p, &mut s)?;
                } else {
                    p = call_eb(|eb| {
                        sift_f2pg_two_mcxt_alloc(
                            ptr::null_mut(),
                            gran.ncells as usize,
                            0,
                            false,
                            eb,
                        )
                    })?
                    .cast::<bool>();
                    s = call_eb(|eb| {
                        sift_f2pg_two_mcxt_alloc(
                            ptr::null_mut(),
                            (gran.ncells as usize) * size_of::<u32>(),
                            0,
                            false,
                            eb,
                        )
                    })?
                    .cast::<u32>();
                }
                let ns = two_preagg_filter_cells(ctx, o, cd, gran.cells, gran.ncells, p, s);
                (p, s, ns)
            };
            let _ = (&mut pass, &mut sel);
            let dist_ok = !ctx.pb.has_dist
                || sift_agg_preagg_dist3_cells_ok(
                    o,
                    ctx.pcx,
                    cd,
                    (&raw const gran).cast(),
                    sel,
                    nsel,
                    (*ctx.plan).naggs,
                    ctx.pb.dist_mode.as_ptr(),
                    ctx.pb.dist.as_ptr(),
                    ctx.pb.dist_str.as_ptr(),
                    ctx.pb.bin_mask.as_ptr(),
                    &mut ctx.pb.pbind,
                    ctx.pb.dist_zones.as_mut_ptr().cast(),
                    ctx.pb.dist_zones_done.as_mut_ptr(),
                );
            if !dist_ok
                || !call_eb(|eb| {
                    two_preagg_verify_ext_gran(
                        ctx, o, cd, &gran, nmatch, sel, nsel, subtract, star, eb,
                    )
                })?
                || !two_preagg_verify_jexpr_gran(ctx, o)
                || !two_preagg_verify_month_unit(ctx, cd, &gran, nmatch, sel, nsel)
            {
                return Ok(false);
            }
            if !dry_run {
                queued = two_preagg_batch_add(ctx, &*o, &gran, nmatch, pass, sel, nsel, ssel)?;
            }
            Ok(true)
        })();
        if !sync && !queued {
            two_preagg_batch_return_cx(ctx, gran_cx);
        }
        let done = run_res?;
        if done && !dry_run {
            ctx.gran_partial = ctx.mplan.partial && ctx.mplan.any_boundary;
            two_preagg_pair_note_gran(ctx, o);
            sift_f2pg_two_note_elem_hit(ctx.pb.stored, o, ctx.pb.cube, (*ctx.u).stats);
        }
        Ok(done)
    }
}
unsafe fn two_preagg_try_bound_ex(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    dry_run: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let offer = &*o;
        if !offer.patch.is_null() && ctx.pb.stored.is_null() {
            return Ok(false);
        }
        if ctx.derived_cubes.is_null() {
            let has_cube = !ctx.pb.stored.is_null()
                || (!offer.gd.is_null()
                    && ((*offer.gd.cast::<sift_abi::ffi::CSiftGranuleDesc>()).flags
                        & TWO_GDESC_HAS_PREAGG)
                        != 0);
            return if ctx.pb.usable && has_cube {
                two_preagg_try_cube(ctx, o, dry_run)
            } else {
                Ok(false)
            };
        }
        if !(*ctx.derived_cubes).derived.is_null()
            && !sift_derived_list_gran_ok(
                (*ctx.derived_cubes).derived,
                &(*ctx.derived_cubes).pbind,
                o,
            )
        {
            return Ok(false);
        }
        let mut cand = ctx.derived_cubes;
        while !cand.is_null() {
            ctx.pb = *cand;
            let res = two_preagg_try_cube(ctx, o, dry_run);
            *cand = ctx.pb;
            if res? {
                return Ok(true);
            }
            cand = (*cand).next;
        }
        Ok(false)
    }
}
pub(crate) unsafe fn two_preagg_validate_bound(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    unsafe { two_preagg_try_bound_ex(ctx, o, true) }
}
unsafe fn two_preagg_try_bound(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    unsafe { two_preagg_try_bound_ex(ctx, o, false) }
}
pub(crate) unsafe fn two_preagg_try_granule_rs(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> Result<bool, SiftError> {
    unsafe {
        if !sift_agg_group_takes_cells(ctx.outer_group.cast()) || !two_preagg_pair_gran_ok(ctx, o) {
            return Ok(false);
        }
        let Some(offer) = crate::views::OfferView::from_raw(o) else {
            return Ok(false);
        };
        let Some(desc) = offer.desc() else {
            return Ok(false);
        };
        if ctx.stored.is_null()
            && (desc.ext_flags & SIFT_PART_EXT_PREAGG) == 0
            && sift_part_section(offer.part(), TWO_SEC_DERIVED_LIST).is_null()
        {
            if desc.level > 0 || !sift_f2pg_two_rel_has_emb_preagg(offer.rel()) {
                ctx.permanent_no_cube = true;
            }
            return Ok(false);
        }
        let need_bind = !ctx.bound
            || ctx.part_gen != desc.part_gen
            || !ctx.stored.is_null()
            || offer.gd().is_none();
        let ok = if need_bind {
            two_preagg_bind_or_try_granule(ctx, o, Some(two_preagg_try_bound))?
        } else {
            two_preagg_try_bound(ctx, o)?
        };
        if !ok && offer.gd().is_some() {
            let untouched = !ctx.progress.used_fallback
                && (*(*ctx.u).stats).grans_preagg == ctx.progress.grans0;
            let can_bail = !ctx.ext.is_null()
                && (*ctx.ext).bail_no_cube
                && untouched
                && (ctx.permanent_no_cube
                    || (!ctx.stored.is_null() && !two_preagg_has_viable_stored(ctx)));
            if can_bail {
                ctx.progress.gran_bailed = true;
            }
        }
        Ok(ok)
    }
}
pub unsafe extern "C" fn sift_rs_two_preagg_try_granule(
    arg: *mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ok = false;
        let st = crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            if !arg.is_null() && !o.is_null() {
                ok = two_preagg_try_granule_rs(&mut *arg.cast::<CTwoPreaggCtx>(), o)?;
            }
            Ok(())
        });
        if st.is_ok() {
            finish_out(out, err, ok)
        } else {
            st
        }
    }
}
