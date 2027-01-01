use crate::leaf::ops::{
    sift_pg_map_dead_baked, sift_pg_map_derived_list_gran_ok, sift_pg_map_derived_list_granule_current,
    sift_pg_map_live_subtract, sift_pg_map_note_elem_hit, sift_pg_map_rows_known, sift_pg_map_vqual_absence,
};
pub(crate) use crate::preagg::cells::view::PreaggCells;
use crate::two::core::abi_ops::{preagg_span_ref, preagg_span_unref};
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::mem::palloc_aligned_in_checked;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub(crate) mod cd;
use crate::consts::{SIFT_GVIS_PER_ROW, SIFT_PREAGG_DEAD_MAX};
use crate::map::abi::{CMapCellPlan, CMapCombineSpan, CMapPreagg};
use crate::map::contract::{map_dense_rejects_rs, map_live_budget_rejects_rs, map_read_soa_gran_rs};
use crate::map::dim::{map_dim_gran_ok_rs, map_dim_verify_shift_rs};
use crate::map::emit::part::{sift_pg_map_gran_live_dirty, sift_pg_map_mcxt_reset};
use crate::map::fold::{map_build_cell_plan_rs, sift_agg_map_dist_gran_ok};
use crate::map::kmap::map_dim_kmap_gran_injective_rs;
use crate::map_helpers::map_stored_slot;
use crate::preagg::core::misses::Miss;
use crate::preagg::dist::verify::{cell_mode, sift_agg_preagg_elem_verify_cells};
use crate::preagg::elem::preds::sift_agg_preagg_preds_pass_dims;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::elem_month::plan::set_period;
pub(crate) use cd::map_cd_filter_rs;
use core::ffi::{CStr, c_int};
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::consts::{SIFT_PREAGG_GRANULE, SLUG_COL_DELTA};
use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_WIRE_SOA;
use sift_pg_f2_storage::storage::l0::zone_verdict::ZoneVerdict;
const SLUG_VARIANT_EXC: &CStr = c"variant_exception";
const SLUG_LOOKUP_STALE: &CStr = c"lookup_stale";
use sift_pg_f2_storage::consts::{SLUG_PRED_NOT_IN_CUBE, SLUG_UNSETTLED_VIS};
const SLUG_DEAD_ROWS: &CStr = c"dead_rows_in_granule";
use sift_pg_f2_storage::consts::SLUG_COST_EXCEEDS;
const SLUG_KMAP_COLL: &CStr = c"kmap_collision";
const SLUG_SCOPE_UNSCALABLE: &CStr = c"scope_weight_unscalable";
const SLUG_DIST_OVERFLOW: &CStr = c"dist_overflow";
const SLUG_GRAN_SKIPPED: &CStr = c"granule_skipped";
#[inline]
fn sum_gran_elements(cells: PreaggCells<'_>) -> u64 {
    cells.iter().map(|cell| cell.row_count).sum()
}
#[inline]
fn save_span_flags(mr: &CMapPreagg<'_>, sp: &mut CMapCombineSpan) {
    sp.pb = mr.pb;
    if !mr.pb.record.is_null() {
        sp.record = unsafe { *mr.pb.record };
        sp.has_record = true;
    }
    sp.done = true;
    sp.use_vq_cells = mr.use_vq_cells;
    sp.use_month_cells = mr.use_month_cells;
    sp.has_const_month = mr.has_const_month;
    sp.const_month = mr.const_month;
}
pub(crate) unsafe fn sift_agg_map_release_bound(mr: &mut CMapPreagg<'_>, sp: &mut CMapCombineSpan) {
    unsafe {
        if !sp.gran.span.is_null() {
            preagg_span_unref(sp.gran.span);
            sp.gran.span = ptr::null_mut();
        }
        if sp.has_plan {
            mr.run.release(sp.plan.reserved);
            sp.has_plan = false;
        }
    }
}
unsafe fn pre_checks_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pruned_out: &mut bool,
    nmatch_out: &mut u32,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let pb = &mut mr.pb;
        if !pb.derived.is_null() {
            let gok = sift_pg_map_derived_list_gran_ok(pb.derived, ptr::addr_of!(pb.pbind).cast(), o)?;
            if !gok {
                return Ok(1);
            }
            let cur = sift_pg_map_derived_list_granule_current(
                ptr::addr_of_mut!(mr.list_bind).cast(),
                pb.derived,
                o,
                pb.record.cast(),
            )?;
            if !cur {
                return Ok(2);
            }
        }
        if !mr.preds_checked {
            let pass = sift_agg_preagg_preds_pass_dims(
                o,
                sift_pg_base::pg::McxtRef::from_raw(mr.bcx),
                mr.run.preds(),
                mr.psets.cast(),
                pb.eb.pred_dim,
                Some(cd),
                ptr::addr_of_mut!(pb.pbind).cast(),
            )?;
            if !pass {
                return Ok(3);
            }
        }
        let rk = sift_pg_map_rows_known(
            (&raw mut (*mr.run.raw()).vet.heap).cast(),
            (*mr.run.raw()).vis.as_mut_ptr().cast(),
            o,
        )?;
        if !rk {
            return Ok(4);
        }
        let check_dead = if pb.stored.is_null() {
            true
        } else {
            let st = &*pb.stored;
            if st.granularity == SIFT_PREAGG_GRANULE
                || (st.granularity == crate::preagg::core::abi::SIFT_PREAGG_PART
                    && o.desc().is_some_and(|d| d.ngranules == 1))
            {
                false
            } else {
                let baked = sift_pg_map_dead_baked(pb.stored, pb.record, o)?;
                !baked
            }
        };
        if check_dead {
            let mut dead = [0u16; SIFT_PREAGG_DEAD_MAX];
            if sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_dead_rows(o.as_ptr().cast(), &mut dead) != Some(0)
            {
                return Ok(5);
            }
        }
        let absence = sift_pg_map_vqual_absence(pb.eb.vq.cast(), o)?;
        let mut pruned = absence == ZoneVerdict::ZNone;
        let mut rc = 0;
        if absence == ZoneVerdict::ZMaybe {
            rc = 3;
        } else if !pruned {
            let rdim = (mr.range_dim >= 0).then(|| mr.run.dim(mr.range_dim));
            let distinct = mr.has_count_rows.then(|| &mr.dist_rpay[..mr.run.nkeys()]);
            let (pb, eb, rows) = (&mut mr.pb.pbind, &mut mr.pb.eb, &mut mr.match_rows);
            let mode = cell_mode(o, mr.bcx.as_ref(), cd, rdim, mr.range_leaf, mr.month_leaf, distinct, pb, eb, rows)?;
            let answers = mode.is_some();
            let mode = mode.unwrap_or_default();
            (mr.use_vq_cells, mr.use_month_cells) = (mode.vq_cells, mode.month_cells);
            (mr.has_const_month, mr.const_month) = (mode.const_month.is_some(), mode.const_month.unwrap_or(0));
            (pruned, *nmatch_out) = (mode.pruned, mode.nmatch);
            if !answers {
                rc = 3;
            } else if !pruned {
                if !map_dim_gran_ok_rs(mr, o, &mut pruned)? {
                    rc = 3;
                }
            }
        }
        *pruned_out = pruned;
        Ok(rc)
    }
}
pub(crate) unsafe fn map_gran_live_dirty_or_err(
    pb: &crate::map::abi::CMapBind,
    o: &GranuleOffer<'_>,
) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_map_gran_live_dirty(pb.stored, pb.record, o, pb.cd_att_bloom, pb.cd_inputs) }
}
unsafe fn read_gran_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    sp_mode: bool,
    gran_out: &mut CPreaggGran,
    need_live_out: &mut bool,
    whole_out: &mut bool,
    old_cx_out: &mut Option<sift_pg_base::pg::PgMcxtGuard>,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let need_live = map_gran_live_dirty_or_err(&mr.pb, o)?;
        *need_live_out = need_live;
        let mut whole = false;
        let dense_rej = map_dense_rejects_rs(mr, o, cd, &mut whole)?;
        *whole_out = whole;
        if dense_rej {
            return Ok(1);
        }
        if !sp_mode {
            sift_pg_map_mcxt_reset(mr.gcx.cast(), false);
        }
        let guard = sift_pg_base::pg::PgMcxtGuard::switch(mr.gcx.cast());
        if !need_live && (*mr.pb.pp).wire_layout == SIFT_PAG_WIRE_SOA {
            if !map_read_soa_gran_rs(mr, o, cd, gran_out)? {
                return Ok(1);
            }
        } else {
            if need_live && map_live_budget_rejects_rs(mr, o, cd)? {
                return Ok(1);
            }
            let pb = &mr.pb;
            let rel = if !pb.stored.is_null() { (*pb.stored).index } else { o.rel() };
            let section = PreaggSection::new(sift_pg_base::pg::held(rel), &*pb.pp.cast());
            *gran_out = section.granule(pb.cube, map_stored_slot(pb.record.as_ref(), o.g()), true, None)?;
        }
        *old_cx_out = Some(guard);
        Ok(0)
    }
}
unsafe fn verify_and_plan_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    nmatch: u32,
    plan_out: &mut CMapCellPlan,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let (cd, gran) = (cells.cube(), cells.gran());
        if !sift_agg_preagg_elem_verify_cells(
            o,
            mr.run.preds(),
            cd,
            &mr.pb.dict,
            ptr::from_ref(gran).cast(),
            ptr::addr_of!(mr.pb.pbind).cast(),
            ptr::addr_of!(mr.pb.eb).cast(),
            mr.psets.cast(),
            mr.pb.key_dim,
            mr.pb.is_per_fact,
            mr.use_vq_cells,
            mr.month_key_idx >= 0 && !mr.has_const_month,
        )? {
            return Ok(1);
        }
        if !map_dim_verify_shift_rs(mr, o, cells, nmatch)? {
            return Ok(1);
        }
        if mr.has_count_rows && mr.dim_ctx.kdim >= 0 {
            let inj_ok = map_dim_kmap_gran_injective_rs(mr, o, cells, nmatch)?;
            if !inj_ok {
                return Ok(2);
            }
        }
        mr.has_period_row = false;
        let planned = map_build_cell_plan_rs(mr, o, cells, &mut *plan_out)?;
        Ok(if planned { 0 } else { 3 })
    }
}
unsafe fn fold_with_ctx_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    cells: PreaggCells<'_>,
    plan: &CMapCellPlan,
    match_rows: *const u32,
    nmatch: u32,
    switch_gcx: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt = switch_gcx.then(|| sift_pg_base::pg::PgMcxtGuard::switch(mr.gcx.cast()));
        if mr.range_dim < 0 || mr.use_month_cells {
            crate::map::fold::map_fold_cells_rs(mr, cells, plan)?;
            if mr.pb.has_dist {
                crate::map::fold::sift_rs_map_fold_dist_cells(mr, o, cells, plan)?;
            }
        } else {
            let rdim = mr.run.dim(mr.range_dim);
            for p in 0..nmatch {
                let pr = *match_rows.add(p as usize);
                mr.period_row = pr;
                let pays = &mr.rpay[..mr.run.nkeys()];
                set_period(rdim, pr, pays, &mut mr.rvec, &mr.rvalid, 0..sift_vec::VEC_LEN)?;
                crate::map::fold::map_fold_cells_rs(mr, cells, plan)?;
                if mr.pb.has_dist {
                    crate::map::fold::sift_rs_map_fold_dist_cells(mr, o, cells, plan)?;
                }
            }
        }
        Ok(())
    }
}
pub(crate) unsafe fn map_apply_bound_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    sp: Option<&mut CMapCombineSpan>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(sp) = sp else {
            return Ok(());
        };
        {
            let spr = &mut *sp;
            mr.pb = spr.pb;
            mr.pb.record = if spr.has_record { ptr::addr_of!(spr.record) } else { ptr::null() };
            mr.use_vq_cells = spr.use_vq_cells;
            mr.use_month_cells = spr.use_month_cells;
            mr.has_const_month = spr.has_const_month;
            mr.const_month = spr.const_month;
            if spr.pruned {
                return Ok(());
            }
            let gran = spr.gran;
            let cells = PreaggCells::new(&gran, &(*mr.pb.pp).cube[mr.pb.cube as usize]);
            if (spr.need_live || spr.whole) && !spr.gran.pruned_all {
                mr.members_read += sum_gran_elements(cells);
                mr.member_rows_read += o.nrows();
            }
            if !spr.gran.pruned_all && spr.gran.ncells > 0 {
                let rows = if !spr.match_rows.is_null() { spr.match_rows } else { mr.match_rows.as_ptr() };
                fold_with_ctx_rs(mr, o, cells, &spr.plan, rows, spr.nmatch, true)?;
            }
            sift_agg_map_release_bound(mr, spr);
        }

        Ok(())
    }
}
pub(crate) unsafe fn map_try_bound_rs(
    mr: &mut CMapPreagg<'_>,
    o: &GranuleOffer<'_>,
    sp: *mut CMapCombineSpan,
    miss: &mut Option<Miss>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut done = false;

        {
            let offer = o;
            if !sp.is_null() {
                sift_pg_base::guard::opt_slice_mut(sp.cast::<u8>(), size_of::<CMapCombineSpan>()).fill(0);
            }
            if offer.has_patch() && mr.pb.stored.is_null() {
                *miss = Some(Miss::lasting(SLUG_COL_DELTA));
                return Ok(done);
            }
            if !mr.pb.usable || (!mr.pb.stored.is_null() && offer.vis() == SIFT_GVIS_PER_ROW as u32) {
                return Ok(done);
            }
            let cd = &(*mr.pb.pp).cube[mr.pb.cube as usize];
            let (mut pruned, mut nmatch) = (false, 1u32);
            let pre_rc = pre_checks_rs(mr, o, cd, &mut pruned, &mut nmatch)?;
            match pre_rc {
                0 => {}
                1 => {
                    *miss = Some(Miss::fixable(SLUG_VARIANT_EXC));
                    return Ok(done);
                }
                2 => {
                    *miss = Some(Miss::fixable(SLUG_LOOKUP_STALE));
                    return Ok(done);
                }
                3 => {
                    *miss = Some(Miss::fixable(SLUG_PRED_NOT_IN_CUBE));
                    return Ok(done);
                }
                4 => {
                    *miss = Some(Miss::fixable(SLUG_UNSETTLED_VIS));
                    return Ok(done);
                }
                _ => {
                    *miss = Some(Miss::fixable(SLUG_DEAD_ROWS));
                    return Ok(done);
                }
            }
            if pruned {
                if !sp.is_null() {
                    let spr = &mut *sp;
                    save_span_flags(mr, spr);
                    spr.pruned = true;
                } else {
                    sift_pg_map_note_elem_hit(mr.pb.stored, o, mr.pb.cube, (*mr.run.raw()).stats.cast());
                }
                done = true;
                return Ok(done);
            }
            let mut gran = CPreaggGran::default();
            let (mut need_live, mut whole, mut old_cx) = (false, false, None);
            let read_rc = read_gran_rs(mr, o, cd, !sp.is_null(), &mut gran, &mut need_live, &mut whole, &mut old_cx)?;
            if read_rc == 1 {
                *miss = Some(Miss::lasting(SLUG_COST_EXCEEDS));
                return Ok(done);
            }
            if sp.is_null() && (need_live || whole) && !gran.pruned_all {
                mr.members_read += sum_gran_elements(PreaggCells::new(&gran, cd));
                mr.member_rows_read += o.nrows();
            }
            if need_live && !gran.pruned_all && gran.ncells > 0 {
                let meas: Vec<c_int> = mr.pb.aggs.as_slice().iter().map(|agg| agg.meas).collect();
                let subtracted = sift_pg_map_live_subtract(
                    mr.pb.stored,
                    mr.pb.record.cast(),
                    o,
                    cd,
                    mr.pb.dict.as_ptr().cast(),
                    mr.run.spec().calls.as_ptr().cast(),
                    mr.run.spec().calls.count(),
                    meas.as_ptr(),
                    mr.pb.nn_meas,
                    mr.pb.bcol >= 0,
                    mr.pb.has_dist,
                    mr.pb.is_per_fact,
                    mr.pb.cd_att_bloom,
                    mr.pb.cd_inputs.cast(),
                    &mut gran,
                )?;
                if !subtracted {
                    *miss = Some(Miss::fixable(SLUG_COL_DELTA));
                    gran.ncells = 0;
                }
            }
            if gran.pruned_all {
                done = true;
                if !sp.is_null() {
                    let spr = &mut *sp;
                    spr.pb = mr.pb;
                    spr.gran = gran;
                    spr.gran.span = ptr::null_mut();
                    spr.gran.cells = ptr::null_mut();
                    spr.gran.ncells = 0;
                    spr.nmatch = nmatch;
                    spr.need_live = need_live;
                    spr.whole = whole;
                    spr.done = true;
                    spr.use_vq_cells = mr.use_vq_cells;
                    spr.use_month_cells = mr.use_month_cells;
                    spr.has_const_month = mr.has_const_month;
                    spr.const_month = mr.const_month;
                }
            } else if gran.ncells > 0 {
                let mut plan = CMapCellPlan::default();
                let vrc = verify_and_plan_rs(mr, o, PreaggCells::new(&gran, cd), nmatch, &mut plan)?;
                match vrc {
                    1 => *miss = Some(Miss::fixable(SLUG_PRED_NOT_IN_CUBE)),
                    2 => *miss = Some(Miss::lasting(SLUG_KMAP_COLL)),
                    3 => *miss = Some(Miss::lasting(SLUG_SCOPE_UNSCALABLE)),
                    0 => {
                        let sel = opt_slice(plan.cells, plan.ncells as usize);
                        if mr.pb.has_dist && !sift_agg_map_dist_gran_ok(mr, o, PreaggCells::new(&gran, cd), Some(sel)) {
                            *miss = Some(Miss::lasting(SLUG_DIST_OVERFLOW));
                        } else if !sp.is_null() {
                            let match_rows = if mr.range_dim >= 0 && !mr.use_month_cells && nmatch > 0 {
                                let p = palloc_aligned_in_checked(mr.gcx.cast(), (nmatch as usize) * 4, 4, false)
                                    .inspect_err(|_| mr.run.release(plan.reserved))?
                                    .cast::<u32>();

                                sift_pg_base::guard::copy_opt(mr.match_rows.as_ptr(), p, nmatch as usize);
                                p
                            } else {
                                ptr::null_mut()
                            };
                            let spr = &mut *sp;
                            save_span_flags(mr, spr);
                            spr.gran = gran;
                            spr.plan = plan;
                            spr.nmatch = nmatch;
                            spr.need_live = need_live;
                            spr.whole = whole;
                            spr.has_plan = true;
                            spr.match_rows = match_rows;
                            preagg_span_ref(spr.gran.span.as_mut());
                            done = true;
                        } else {
                            fold_with_ctx_rs(
                                mr,
                                o,
                                PreaggCells::new(&gran, cd),
                                &plan,
                                mr.match_rows.as_ptr(),
                                nmatch,
                                false,
                            )?;
                            done = true;
                        }
                        if sp.is_null() || !done {
                            mr.run.release(plan.reserved);
                        }
                    }
                    _ => {}
                }
            } else if miss.is_none() {
                *miss = Some(Miss::lasting(SLUG_GRAN_SKIPPED));
            }
            drop(old_cx);
            if done && sp.is_null() {
                sift_pg_map_note_elem_hit(mr.pb.stored, o, mr.pb.cube, (*mr.run.raw()).stats.cast());
            }
        }

        Ok(done)
    }
}
