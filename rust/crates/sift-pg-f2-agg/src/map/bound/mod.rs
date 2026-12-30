pub(crate) use crate::leaf::ops::{
    sift_pg_map_dead_baked, sift_pg_map_derived_list_gran_ok,
    sift_pg_map_derived_list_granule_current, sift_pg_map_gran_read_view,
    sift_pg_map_live_subtract, sift_pg_map_note_elem_hit, sift_pg_map_rows_known,
    sift_pg_map_span_ref, sift_pg_map_span_unref, sift_pg_map_vqual_absence,
};
pub(crate) mod cd;
use crate::common::{err_failed, err_status, finish_out, host_alloc_in};
use crate::consts::{SIFT_GVIS_PER_ROW, SIFT_PREAGG_DEAD_MAX};
use crate::map::abi::{
    CMapCellPlan, CMapCombineSpan, CMapPreagg, CMapPreaggPart, CMapPreaggStored, budget_release,
};
use crate::map::contract::{
    map_dense_rejects_rs, map_live_budget_rejects_rs, map_read_soa_gran_rs,
};
use crate::map::dim::{map_dim_gran_ok_rs, map_dim_verify_shift_rs};
use crate::map::emit::part::{sift_pg_map_gran_live_dirty, sift_pg_map_mcxt_reset};
use crate::map::fold::{SPILL_MEMORY_CLASS, map_build_cell_plan_rs, sift_agg_map_dist_gran_ok};
use crate::map::kmap::map_dim_kmap_gran_injective_rs;
use crate::map_helpers::map_stored_slot;
use crate::preagg::dist::verify::{
    sift_agg_preagg_elem_post_vis_ok, sift_agg_preagg_elem_verify_cells,
};
use crate::preagg::elem::preds::sift_agg_preagg_preds_pass_dims;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::live::CLiveGran;
use crate::preagg::scope::CSiftPreaggGroupHdr;
pub(crate) use cd::map_cd_filter_rs;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::consts::{SIFT_PREAGG_GRANULE, SLUG_COL_DELTA};
use sift_pg_f2_storage::storage::abi::consts::SIFT_PAG_WIRE_SOA;
use sift_pg_f2_storage::storage::l0::zone_verdict::ZoneVerdict;
const SLUG_VARIANT_EXC: &[u8] = b"variant_exception\0";
const SLUG_LOOKUP_STALE: &[u8] = b"lookup_stale\0";
use sift_pg_f2_storage::consts::{SLUG_PRED_NOT_IN_CUBE, SLUG_UNSETTLED_VIS};
const SLUG_DEAD_ROWS: &[u8] = b"dead_rows_in_granule\0";
use sift_pg_f2_storage::consts::SLUG_COST_EXCEEDS;
const SLUG_KMAP_COLL: &[u8] = b"kmap_collision\0";
const SLUG_SCOPE_UNSCALABLE: &[u8] = b"scope_weight_unscalable\0";
const SLUG_DIST_OVERFLOW: &[u8] = b"dist_overflow\0";
const SLUG_GRAN_SKIPPED: &[u8] = b"granule_skipped\0";
#[inline]
unsafe fn set_miss(
    reason_out: *mut *const c_char,
    fixable_out: *mut bool,
    slug: &'static [u8],
    fixable: bool,
) {
    unsafe {
        if !reason_out.is_null() {
            *reason_out = slug.as_ptr().cast::<c_char>();
        }
        sift_pg_base::guard::write_opt(fixable_out, fixable);
    }
}
#[inline]
fn sum_gran_elements(cd: &CSiftPreaggCubeDesc, gran: &CLiveGran) -> u64 {
    unsafe {
        let csize = cd.cell_size();
        let mut n = 0u64;
        for c in 0..gran.ncells {
            let grp = gran
                .cells
                .add((c as usize) * csize)
                .cast::<CSiftPreaggGroupHdr>();
            n += (*grp).row_count;
        }
        n
    }
}
#[inline]
fn save_span_flags(mr: &CMapPreagg, sp: &mut CMapCombineSpan) {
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
pub(crate) unsafe fn sift_agg_map_release_bound(m: *mut CMapPreagg, sp: *mut CMapCombineSpan) {
    let _: Result<(), sift_host::SiftError> = (|| {
        if m.is_null() || sp.is_null() {
            return Ok(());
        }
        unsafe {
            let spr = &mut *sp;
            if !spr.gran.span.is_null() {
                sift_pg_map_span_unref(spr.gran.span);
                spr.gran.span = ptr::null_mut();
            }
            if spr.has_plan {
                budget_release(
                    ((*(*m).u).budget).cast(),
                    SPILL_MEMORY_CLASS as usize,
                    spr.plan.reserved,
                );
                spr.has_plan = false;
            }
        }
        Ok(())
    })();
}
unsafe fn pre_checks_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pruned_out: &mut bool,
    nmatch_out: &mut u32,
    err: *mut SiftErrBuf,
) -> c_int {
    unsafe {
        let mr = &mut *m;
        let pb = &mut mr.pb;
        if !pb.derived.is_null() {
            let gok = crate::common::or_err(
                err,
                sift_pg_map_derived_list_gran_ok(pb.derived, ptr::addr_of!(pb.pbind).cast(), o),
                false,
            );
            return_on_error!(err, 0);
            if !gok {
                return 1;
            }
            let cur = crate::common::or_err(
                err,
                sift_pg_map_derived_list_granule_current(
                    ptr::addr_of_mut!(mr.list_bind).cast(),
                    pb.derived,
                    o,
                    pb.record.cast(),
                ),
                false,
            );
            return_on_error!(err, 0);
            if !cur {
                return 2;
            }
        }
        if !mr.preds_checked {
            let pass = crate::common::or_err(
                err,
                sift_agg_preagg_preds_pass_dims(
                    o,
                    mr.bcx,
                    (*mr.u).ps.pred,
                    (*mr.u).ps.npred,
                    mr.psets.cast(),
                    pb.eb.pred_dim,
                    cd,
                    ptr::addr_of_mut!(pb.pbind).cast(),
                ),
                false,
            );
            return_on_error!(err, 0);
            if !pass {
                return 3;
            }
        }
        let rk = crate::common::or_err(
            err,
            sift_pg_map_rows_known(
                ptr::addr_of_mut!((*mr.u).vet_heap).cast(),
                (*mr.u).vis.as_mut_ptr().cast(),
                o,
            ),
            false,
        );
        return_on_error!(err, 0);
        if !rk {
            return 4;
        }
        let offer_view = crate::views::OfferView::from_raw(o);
        let check_dead = if pb.stored.is_null() {
            true
        } else {
            let st = &*pb.stored.cast::<CMapPreaggStored>();
            if st.granularity == SIFT_PREAGG_GRANULE
                || (st.granularity == crate::preagg::core::abi::SIFT_PREAGG_PART
                    && offer_view
                        .and_then(|v| v.desc())
                        .is_some_and(|d| d.ngranules == 1))
            {
                false
            } else {
                let baked = crate::common::or_err(
                    err,
                    sift_pg_map_dead_baked(pb.stored, pb.record, o),
                    false,
                );
                return_on_error!(err, 0);
                !baked
            }
        };
        if check_dead {
            let mut dead = [0u16; SIFT_PREAGG_DEAD_MAX];
            if sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_dead_rows(
                o.cast(),
                dead.as_mut_ptr(),
            ) != 0
            {
                return 5;
            }
        }
        let absence = crate::common::or_err(
            err,
            sift_pg_map_vqual_absence(pb.eb.vq.cast(), o),
            ZoneVerdict::ZMaybe,
        );
        return_on_error!(err, 0);
        let mut pruned = absence == ZoneVerdict::ZNone;
        let mut rc = 0;
        if absence == ZoneVerdict::ZMaybe {
            rc = 3;
        } else if !pruned {
            let rdim = if mr.range_dim >= 0 {
                (*(*mr.u).pipe).dim[mr.range_dim as usize]
            } else {
                ptr::null()
            };
            let rpay = if mr.has_count_rows {
                mr.dist_rpay.as_ptr()
            } else {
                mr.rpay.as_ptr()
            };
            let post_ok = sift_agg_preagg_elem_post_vis_ok(
                o,
                mr.bcx,
                cd,
                rdim.cast(),
                mr.range_leaf,
                mr.month_leaf,
                mr.has_count_rows,
                rpay,
                (*mr.spec).nkeys,
                ptr::addr_of_mut!(mr.pb.pbind).cast(),
                ptr::addr_of_mut!(mr.pb.eb).cast(),
                &mut mr.use_vq_cells,
                &mut mr.use_month_cells,
                &mut mr.has_const_month,
                &mut mr.const_month,
                &mut pruned,
                &mut mr.match_rows,
                &mut mr.match_cap,
                nmatch_out,
            );
            if !post_ok {
                rc = 3;
            } else if !pruned {
                let mut dim_ok = false;
                let _ = map_dim_gran_ok_rs(m, o, &mut pruned, &mut dim_ok, err);
                return_on_error!(err, 0);
                if !dim_ok {
                    rc = 3;
                }
            }
        }
        *pruned_out = pruned;
        rc
    }
}
pub(crate) unsafe fn map_gran_live_dirty_or_err(
    pb: &crate::map::abi::CMapBind,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        crate::common::or_err(
            err,
            sift_pg_map_gran_live_dirty(pb.stored, pb.record, o, pb.cd_att_bloom, pb.cd_inputs),
            false,
        )
    }
}
unsafe fn read_gran_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    sp_mode: bool,
    gran_out: *mut CLiveGran,
    need_live_out: &mut bool,
    whole_out: &mut bool,
    old_cx_out: &mut Option<sift_pg_base::pg::PgMcxtGuard>,
    err: *mut SiftErrBuf,
) -> c_int {
    unsafe {
        let mr = &mut *m;
        let pb = &mr.pb;
        let need_live = map_gran_live_dirty_or_err(pb, o, err);
        return_on_error!(err, 0);
        *need_live_out = need_live;
        let mut whole = false;
        let dense_rej = map_dense_rejects_rs(m, o, cd, &mut whole, err);
        *whole_out = whole;
        return_on_error!(err, 0);
        if dense_rej {
            return 1;
        }
        if !sp_mode {
            sift_pg_map_mcxt_reset(mr.gcx.cast(), false);
        }
        let guard = sift_pg_base::pg::PgMcxtGuard::switch(mr.gcx.cast());
        let pp = &*pb.pp.cast::<CMapPreaggPart>();
        if !need_live && pp.wire_layout == SIFT_PAG_WIRE_SOA {
            let soa_ok = map_read_soa_gran_rs(m, o, cd, gran_out.cast(), err);
            if err_failed(err) || !soa_ok {
                return if err_failed(err) { 0 } else { 1 };
            }
        } else {
            if need_live {
                let live_rej = map_live_budget_rejects_rs(m, o, cd, err);
                if err_failed(err) || live_rej {
                    return if err_failed(err) { 0 } else { 1 };
                }
            }
            let rel = if !pb.stored.is_null() {
                (*pb.stored.cast::<CMapPreaggStored>()).index
            } else {
                (*o).rel
            };
            crate::common::or_err(
                err,
                sift_pg_map_gran_read_view(
                    rel,
                    pb.pp.cast(),
                    pb.cube,
                    map_stored_slot(pb.record, (*o).g),
                    gran_out,
                ),
                (),
            );
            if err_failed(err) {
                return 0;
            }
        }
        *old_cx_out = Some(guard);
        0
    }
}
unsafe fn verify_and_plan_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    nmatch: u32,
    plan_out: &mut CMapCellPlan,
    err: *mut SiftErrBuf,
) -> c_int {
    unsafe {
        let mr = &mut *m;
        if !sift_agg_preagg_elem_verify_cells(
            o,
            (*mr.u).ps.pred,
            (*mr.u).ps.npred,
            cd,
            mr.pb.dict.as_ptr(),
            gran.cast(),
            ptr::addr_of!(mr.pb.pbind).cast(),
            ptr::addr_of!(mr.pb.eb).cast(),
            mr.psets.cast(),
            mr.pb.key_dim,
            mr.pb.is_per_fact,
            mr.use_vq_cells,
            mr.month_key_idx >= 0 && !mr.has_const_month,
        ) {
            return 1;
        }
        let shift_ok = crate::common::or_err(err, map_dim_verify_shift_rs(m, o, cd, gran, nmatch), false);
        return_on_error!(err, 0);
        if !shift_ok {
            return 1;
        }
        if mr.has_count_rows && mr.dim_ctx.kdim >= 0 {
            let mut inj_ok = false;
            let _ = map_dim_kmap_gran_injective_rs(m, o, cd, gran, nmatch, &mut inj_ok, err);
            return_on_error!(err, 0);
            if !inj_ok {
                return 2;
            }
        }
        mr.has_period_row = false;
        let planned = crate::common::or_err(err, map_build_cell_plan_rs(m, o, cd, &*gran, &mut *plan_out), false);
        if planned || err_failed(err) {
            0
        } else {
            3
        }
    }
}
unsafe fn fold_with_ctx_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    plan: *const CMapCellPlan,
    match_rows: *const u32,
    nmatch: u32,
    switch_gcx: bool,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mr = &mut *m;
        let _mcxt = switch_gcx.then(|| sift_pg_base::pg::PgMcxtGuard::switch(mr.gcx.cast()));
        if mr.range_dim < 0 || mr.use_month_cells {
            crate::map::fold::map_fold_cells_rs(m, cd, gran, plan, err);
            if !err_failed(err) && mr.pb.has_dist {
                crate::map::fold::sift_rs_map_fold_dist_cells(m, o, cd, gran, plan, err);
            }
        } else {
            let rdim = (*(*mr.u).pipe).dim[mr.range_dim as usize];
            let nkeys = (*mr.spec).nkeys;
            for p in 0..nmatch {
                let pr = *match_rows.add(p as usize);
                mr.period_row = pr;
                let put = crate::preagg::elem_month::plan::sift_agg_preagg_range_set_period(
                    rdim,
                    pr,
                    mr.rpay.as_ptr(),
                    nkeys,
                    mr.rvec.as_mut_ptr(),
                    mr.rvalid.as_mut_ptr(),
                );
                if crate::common::result_to_status(err, put) != sift_abi::SiftStatus::Ok {
                    return;
                }
                crate::map::fold::map_fold_cells_rs(m, cd, gran, plan, err);
                if err_failed(err) {
                    break;
                }
                if mr.pb.has_dist {
                    crate::map::fold::sift_rs_map_fold_dist_cells(m, o, cd, gran, plan, err);
                    if err_failed(err) {
                        break;
                    }
                }
            }
        }
    }
}
pub(crate) unsafe fn map_apply_bound_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    sp: *mut CMapCombineSpan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                if m.is_null() || o.is_null() || sp.is_null() {
                    return Ok(());
                }
                {
                    let mr = &mut *m;
                    let spr = &mut *sp;
                    mr.pb = spr.pb;
                    mr.pb.record = if spr.has_record {
                        ptr::addr_of!(spr.record)
                    } else {
                        ptr::null()
                    };
                    mr.use_vq_cells = spr.use_vq_cells;
                    mr.use_month_cells = spr.use_month_cells;
                    mr.has_const_month = spr.has_const_month;
                    mr.const_month = spr.const_month;
                    if spr.pruned {
                        return Ok(());
                    }
                    let cd = mr
                        .pb
                        .pp
                        .add(40)
                        .cast::<CSiftPreaggCubeDesc>()
                        .add(mr.pb.cube as usize);
                    if (spr.need_live || spr.whole) && !spr.gran.pruned_all {
                        mr.members_read += sum_gran_elements(&*cd, &spr.gran);
                        mr.member_rows_read += (*o).nrows();
                    }
                    if !spr.gran.pruned_all && spr.gran.ncells > 0 {
                        let rows = if !spr.match_rows.is_null() {
                            spr.match_rows
                        } else {
                            mr.match_rows
                        };
                        fold_with_ctx_rs(
                            m,
                            o,
                            cd,
                            ptr::addr_of!(spr.gran),
                            ptr::addr_of!(spr.plan),
                            rows,
                            spr.nmatch,
                            true,
                            err,
                        );
                    }
                    sift_agg_map_release_bound(m, sp);
                    return_on_error!(err, Ok(()));
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
pub(crate) unsafe fn map_try_bound_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    sp: *mut CMapCombineSpan,
    miss_reason: *mut *const c_char,
    miss_fixable: *mut bool,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut done = false;
        let _ = {
            let _f = || {
                if m.is_null() || o.is_null() {
                    return Ok(());
                }
                {
                    let mr = &mut *m;
                    let offer = crate::views::OfferView::from_ref(&*o);
                    if !sp.is_null() {
                        sift_pg_base::guard::opt_slice_mut(
                            sp.cast::<u8>(),
                            size_of::<CMapCombineSpan>(),
                        )
                        .fill(0);
                    }
                    if offer.has_patch() && mr.pb.stored.is_null() {
                        set_miss(miss_reason, miss_fixable, SLUG_COL_DELTA, false);
                        return Ok(());
                    }
                    if !mr.pb.usable
                        || (!mr.pb.stored.is_null() && offer.vis() == SIFT_GVIS_PER_ROW as u32)
                    {
                        return Ok(());
                    }
                    let cd = mr
                        .pb
                        .pp
                        .add(40)
                        .cast::<CSiftPreaggCubeDesc>()
                        .add(mr.pb.cube as usize);
                    let (mut pruned, mut nmatch) = (false, 1u32);
                    let pre_rc = pre_checks_rs(m, o, cd, &mut pruned, &mut nmatch, err);
                    return_on_error!(err, Ok(()));
                    match pre_rc {
                        0 => {}
                        1 => {
                            set_miss(miss_reason, miss_fixable, SLUG_VARIANT_EXC, true);
                            return Ok(());
                        }
                        2 => {
                            set_miss(miss_reason, miss_fixable, SLUG_LOOKUP_STALE, true);
                            return Ok(());
                        }
                        3 => {
                            set_miss(miss_reason, miss_fixable, SLUG_PRED_NOT_IN_CUBE, true);
                            return Ok(());
                        }
                        4 => {
                            set_miss(miss_reason, miss_fixable, SLUG_UNSETTLED_VIS, true);
                            return Ok(());
                        }
                        _ => {
                            set_miss(miss_reason, miss_fixable, SLUG_DEAD_ROWS, true);
                            return Ok(());
                        }
                    }
                    if pruned {
                        if !sp.is_null() {
                            let spr = &mut *sp;
                            save_span_flags(mr, spr);
                            spr.pruned = true;
                        } else {
                            sift_pg_map_note_elem_hit(
                                mr.pb.stored,
                                o,
                                mr.pb.cube,
                                (*mr.u).stats.cast(),
                            );
                        }
                        done = true;
                        return Ok(());
                    }
                    let mut gran = CLiveGran::default();
                    let (mut need_live, mut whole, mut old_cx) = (false, false, None);
                    let read_rc = read_gran_rs(
                        m,
                        o,
                        cd,
                        !sp.is_null(),
                        &mut gran,
                        &mut need_live,
                        &mut whole,
                        &mut old_cx,
                        err,
                    );
                    return_on_error!(err, Ok(()));
                    if read_rc == 1 {
                        set_miss(miss_reason, miss_fixable, SLUG_COST_EXCEEDS, false);
                        return Ok(());
                    }
                    if sp.is_null() && (need_live || whole) && !gran.pruned_all {
                        mr.members_read += sum_gran_elements(&*cd, &gran);
                        mr.member_rows_read += crate::views::OfferView::from_ref(&*o).nrows();
                    }
                    if need_live && !gran.pruned_all && gran.ncells > 0 {
                        let subtracted = crate::common::or_err(
                            err,
                            sift_pg_map_live_subtract(
                                mr.pb.stored,
                                mr.pb.record.cast(),
                                o,
                                cd,
                                mr.pb.dict.as_ptr().cast(),
                                (*mr.spec).agg.cast(),
                                (*mr.spec).naggs,
                                mr.pb.meas,
                                mr.pb.nn_meas,
                                mr.pb.bcol >= 0,
                                mr.pb.has_dist,
                                mr.pb.is_per_fact,
                                mr.pb.cd_att_bloom,
                                mr.pb.cd_inputs.cast(),
                                &mut gran,
                            ),
                            false,
                        );
                        if err_failed(err) {
                            return Ok(());
                        }
                        if !subtracted {
                            set_miss(miss_reason, miss_fixable, SLUG_COL_DELTA, true);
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
                        let vrc = verify_and_plan_rs(m, o, cd, &gran, nmatch, &mut plan, err);
                        if err_failed(err) {
                            return Ok(());
                        }
                        match vrc {
                            1 => set_miss(miss_reason, miss_fixable, SLUG_PRED_NOT_IN_CUBE, true),
                            2 => set_miss(miss_reason, miss_fixable, SLUG_KMAP_COLL, false),
                            3 => set_miss(miss_reason, miss_fixable, SLUG_SCOPE_UNSCALABLE, false),
                            0 => {
                                if mr.pb.has_dist
                                    && !sift_agg_map_dist_gran_ok(
                                        m,
                                        o,
                                        cd,
                                        &gran,
                                        plan.cells,
                                        plan.ncells,
                                    )
                                {
                                    set_miss(miss_reason, miss_fixable, SLUG_DIST_OVERFLOW, false);
                                } else if !sp.is_null() {
                                    let match_rows =
                                        if mr.range_dim >= 0 && !mr.use_month_cells && nmatch > 0 {
                                            let p = host_alloc_in(
                                                mr.gcx.cast(),
                                                (nmatch as usize) * 4,
                                                4,
                                                false,
                                            )
                                            .cast::<u32>();
                                            if p.is_null() {
                                                budget_release(
                                                    ((*mr.u).budget).cast(),
                                                    SPILL_MEMORY_CLASS as usize,
                                                    plan.reserved,
                                                );
                                                return Ok(());
                                            }
                                            sift_pg_base::guard::copy_opt(
                                                mr.match_rows,
                                                p,
                                                nmatch as usize,
                                            );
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
                                    if !spr.gran.span.is_null() {
                                        sift_pg_map_span_ref(spr.gran.span);
                                    }
                                    done = true;
                                } else {
                                    fold_with_ctx_rs(
                                        m,
                                        o,
                                        cd,
                                        &gran,
                                        &plan,
                                        mr.match_rows,
                                        nmatch,
                                        false,
                                        err,
                                    );
                                    if err_failed(err) {
                                        return Ok(());
                                    }
                                    done = true;
                                }
                                if sp.is_null() || !done {
                                    budget_release(
                                        ((*mr.u).budget).cast(),
                                        SPILL_MEMORY_CLASS as usize,
                                        plan.reserved,
                                    );
                                }
                            }
                            _ => {}
                        }
                    } else if !miss_reason.is_null() && (*miss_reason).is_null() {
                        set_miss(miss_reason, miss_fixable, SLUG_GRAN_SKIPPED, false);
                    }
                    drop(old_cx);
                    if done && sp.is_null() {
                        sift_pg_map_note_elem_hit(
                            mr.pb.stored,
                            o,
                            mr.pb.cube,
                            (*mr.u).stats.cast(),
                        );
                    }
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, done)
    }
}
