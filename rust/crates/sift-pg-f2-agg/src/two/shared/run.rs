use super::cache::{
    TwoSharedScanState, two_preagg_has_viable_stored, two_preagg_prune_stored_static,
    two_preagg_shared_flush_all, two_preagg_shared_reset_cache,
};
use crate::common::{call_eb, finish_out};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggMonthPlan};
use crate::sink::core::sift_r3_rs_pull_begin;
use crate::sink::granule::sift_r3_rs_pull_next;
use crate::source::plan_injective::{
    sift_r3_rs_preagg_cover_parts, sift_r3_rs_two_preagg_ctx_finish, sift_r3_rs_two_preagg_ctx_init,
};
use crate::source::small::sift_r3_rs_preagg_probe_first_granule;
use crate::two::core::abi::{
    CSiftTwoCellsPlan, CSiftTwoCoverage, CSiftTwoExtPlan, CSiftTwoSharedArm, CTwoPreaggCtx,
    CTwoPullProgress, CTwoUnRun, TWO_EXT_MAGIC, TWO_SEC_DERIVED_LIST,
};
use crate::two::core::comp::{two_preagg_gran_set_new, two_preagg_gran_set_skip};
use crate::two::core::pg::{
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_current, sift_f2pg_two_pfree,
    sift_f2pg_two_rel_has_emb_preagg, sift_f2pg_two_rstat_inc, two_preagg_try_granule,
};
use crate::two::fill::derived::two_preagg_bind_granule;
use crate::two::fold::par::two_preagg_batch_flush_rs;
use crate::two::fold::try_gran::two_preagg_try_granule_rs;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_PREAGG;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::shared_coord::{
    SharedStepAction, cov_ht_next_cap, cov_insert_one, cov_rehash, decide_whole_part_step,
    month_plans_equal, months_to_day_bounds,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::c_bridges::CSiftTwoGranCov;
pub(super) use sift_pg_base::abi::consts::SIFT_BUDGET_HASH_MEM;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::scope::unnest::dict_map::{
    sift_f2_unnest_dict_close, sift_rs_unnest_dict_open,
};
use sift_pg_f2_scope::scope::unnest::run::{sift_rs_unnest_batch, sift_rs_unnest_pull_end};
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
#[inline]
fn pull_untouched(ctx: &CTwoPreaggCtx) -> bool {
    !ctx.progress.used_fallback && unsafe { (*(*ctx.u).stats).grans_preagg == ctx.progress.grans0 }
}
#[inline]
fn can_bail(ctx: &CTwoPreaggCtx, include_pair: bool) -> bool {
    if ctx.ext.is_null() {
        return false;
    }
    unsafe {
        if !(*ctx.ext).bail_no_cube || !pull_untouched(ctx) {
            return false;
        }
        if ctx.permanent_no_cube {
            return true;
        }
        if ctx.gran_data_rejected {
            return false;
        }
        ((include_pair && !(*ctx.ext).pair_ok_grans.is_null() && ctx.derived_cubes.is_null())
            || !ctx.stored.is_null())
            && !two_preagg_has_viable_stored(ctx)
    }
}
#[inline]
pub(super) unsafe fn shared_can_bail(
    ctxs: *const CTwoPreaggCtx,
    active: &[bool],
    arms: *const CSiftTwoSharedArm,
    lead_idx: usize,
    cov_bail: bool,
) -> bool {
    unsafe {
        let lead = &*ctxs.add(lead_idx);
        if !(*arms.add(lead_idx)).allow_bail
            || !(lead.permanent_no_cube || (cov_bail && !lead.gran_data_rejected))
            || !pull_untouched(lead)
        {
            return false;
        }
        for (i, &act) in active.iter().enumerate() {
            if act && !pull_untouched(&*ctxs.add(i)) {
                return false;
            }
        }
        true
    }
}
pub(super) unsafe fn probe_one(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    no_emb: bool,
) -> Result<(), SiftError> {
    unsafe {
        let offer = &*o;
        let Some(desc) = offer.desc.cast::<CSiftPartDesc>().as_ref() else {
            ctx.bound = false;
            return Ok(());
        };
        let res = if ctx.stored.is_null()
            && (desc.ext_flags & SIFT_PART_EXT_PREAGG) == 0
            && sift_part_section(offer.part, TWO_SEC_DERIVED_LIST).is_null()
        {
            if no_emb {
                ctx.permanent_no_cube = true;
            }
            Ok(())
        } else {
            two_preagg_bind_granule(ctx, o)
        };
        ctx.bound = false;
        res
    }
}
pub unsafe extern "C" fn sift_rs_two_solo_probe_cb(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            if !arg.is_null()
                && let Some(offer) = crate::views::OfferView::from_raw(o)
                && let Some(desc) = offer.desc()
            {
                let no_emb = desc.level > 0 || !sift_f2pg_two_rel_has_emb_preagg(offer.rel());
                probe_one(&mut *arg.cast::<CTwoPreaggCtx>(), o, no_emb)?;
            }
            Ok(())
        })
    }
}
pub(super) unsafe fn two_preagg_pull(
    ctx: &mut CTwoPreaggCtx,
    snap: *mut sift_abi::HostSnap,
    used_fallback: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let u = ctx.u;
        let grans0 = (*(*u).stats).grans_preagg;
        if !ctx.ext.is_null() && (*ctx.ext).bail_no_cube {
            if !two_preagg_prune_stored_static(ctx, (*u).host.cast()) {
                if !(*ctx.ext).data_bailed.is_null() {
                    *(*ctx.ext).data_bailed = true;
                }
                return Ok(false);
            }
            call_eb(|eb| {
                sift_r3_rs_preagg_probe_first_granule(
                    (*u).vet_heap.cast(),
                    (*u).host,
                    snap,
                    sift_rs_two_solo_probe_cb,
                    core::ptr::from_mut(ctx).cast(),
                    eb,
                );
            })?;
            if ctx.permanent_no_cube {
                if ctx.gran_data_rejected && !(*ctx.ext).data_bailed.is_null() {
                    *(*ctx.ext).data_bailed = true;
                }
                return Ok(false);
            }
        }
        if !ctx.ext.is_null() && (*ctx.ext).dead_left_dim >= 0 {
            ctx.served = two_preagg_gran_set_new(sift_f2pg_two_mcxt_current());
        }
        ctx.progress = CTwoPullProgress {
            grans0,
            used_fallback: false,
            gran_bailed: false,
            _pad: [0; 6],
        };
        if !ctx.stored.is_null()
            && ((*u).star.is_null() || (!ctx.ext.is_null() && (*ctx.ext).dead_left_dim < 0))
        {
            let mut plan = ptr::null();
            call_eb(|eb| {
                sift_r3_rs_preagg_cover_parts(
                    (*u).vet_heap.cast(),
                    (*u).host,
                    snap,
                    (*u).ps.router,
                    ctx.stored,
                    &mut (*u).ps.skip_gens,
                    &mut (*u).ps.nskip_gens,
                    (two_preagg_try_granule as *const u8).cast(),
                    core::ptr::from_mut(ctx).cast(),
                    &mut plan,
                    eb,
                );
            })?;
            (*u).ps.plan = plan;
            two_preagg_batch_flush_rs(ctx)?;
        }
        (*u).ps.gran_bail = if !ctx.ext.is_null() && (*ctx.ext).bail_no_cube {
            &raw mut ctx.progress.gran_bailed
        } else {
            ptr::null_mut()
        };
        loop {
            sift_f2pg_two_rstat_inc(15, 1);
            let mut pull_p = ptr::null_mut();
            sift_pg_base::pg::error::pg_try(|eb| {
                sift_r3_rs_pull_begin(
                    (*u).host.cast(),
                    snap,
                    (&raw const (*u).ps).cast(),
                    &mut pull_p,
                    eb,
                )
            })?;
            (*u).pull = pull_p;
            loop {
                let mut b = ptr::null();
                sift_pg_base::pg::error::pg_try(|eb| sift_r3_rs_pull_next((*u).pull, &mut b, eb))?;
                if b.is_null() {
                    break;
                }
                two_preagg_batch_flush_rs(ctx)?;
                if !ctx.progress.used_fallback {
                    if can_bail(ctx, true) {
                        if ctx.gran_data_rejected && !(*ctx.ext).data_bailed.is_null() {
                            *(*ctx.ext).data_bailed = true;
                        }
                        let _ = sift_pg_base::pg::error::pg_try(|eb| {
                            sift_rs_unnest_pull_end(u.cast(), eb)
                        });
                        return Ok(false);
                    }
                    if !(*u).star.is_null() {
                        sift_pg_base::pg::error::pg_try(|eb| {
                            sift_pg_f2_storage::storage::leaf::custom_scan::agg_star_open_raw(
                                (*u).star,
                                (*u).pipe.cast(),
                                eb,
                            )
                        })?;
                    }
                    ctx.progress.used_fallback = true;
                    *used_fallback = true;
                }
                sift_pg_base::pg::error::pg_try(|eb| sift_rs_unnest_batch(u.cast(), b.cast(), eb))?;
            }
            if ctx.progress.gran_bailed {
                if ctx.gran_data_rejected && !ctx.ext.is_null() && !(*ctx.ext).data_bailed.is_null()
                {
                    *(*ctx.ext).data_bailed = true;
                }
                let _ = sift_pg_base::pg::error::pg_try(|eb| sift_rs_unnest_pull_end(u.cast(), eb));
                return Ok(false);
            }
            two_preagg_batch_flush_rs(ctx)?;
            sift_pg_base::pg::error::pg_try(|eb| sift_rs_unnest_pull_end(u.cast(), eb))?;
            if !ctx.progress.used_fallback || (*u).star.is_null() {
                break;
            }
            let mut matched = false;
            sift_pg_base::pg::error::pg_try(|eb| {
                sift_pg_f2_storage::storage::leaf::custom_scan::agg_star_next_raw(
                    (*u).star,
                    &mut matched,
                    eb,
                )
            })?;
            if !matched {
                break;
            }
            sift_pg_base::pg::error::pg_try(|eb| {
                sift_pg_f2_storage::storage::leaf::custom_scan::agg_star_attach(
                    (*u).star,
                    (*u).pipe.cast(),
                    eb,
                )
            })?;
            sift_f2_unnest_dict_close(u.cast());
            sift_pg_base::pg::error::pg_try(|eb| sift_rs_unnest_dict_open(u.cast(), eb))?;
            (*u).ps.gran_sink = Some(two_preagg_gran_set_skip);
            (*u).ps.gran_flush = None;
            (*u).ps.gran_bail = ptr::null_mut();
            (*u).ps.gran_arg = ctx.served;
        }
        Ok(true)
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_agg_unnest_two_level(
    outer_spec: *const CSiftAggSpec,
    outer_group: *mut sift_abi::handles::SiftAggGroup,
    plan: *const CSiftTwoCellsPlan,
    inner_spec: *const CSiftAggSpec,
    inner_group: *mut sift_abi::handles::SiftAggGroup,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    stats: *mut CSiftAggScanStats,
    star: *mut sift_abi::handles::SiftAggStarRun,
    used_fallback: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let st = unsafe {
        crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            let ext = if !plan.is_null() && (*plan.cast::<CSiftTwoExtPlan>()).magic == TWO_EXT_MAGIC
            {
                plan.cast::<CSiftTwoExtPlan>()
            } else {
                ptr::null()
            };
            sift_pg_base::guard::write_opt(used_fallback, false);
            let mut run = Box::<CTwoUnRun>::new(sift_pg_base::zero::FromZeros::new_zeroed());
            let mut ctx = Box::<CTwoPreaggCtx>::new(sift_pg_base::zero::FromZeros::new_zeroed());
            let mut init_ok = false;
            call_eb(|eb| {
                sift_r3_rs_two_preagg_ctx_init(
                    (&mut *ctx as *mut CTwoPreaggCtx).cast(),
                    (&mut *run as *mut CTwoUnRun).cast(),
                    outer_spec.cast(),
                    outer_group.cast(),
                    plan.cast(),
                    ext.cast(),
                    inner_spec.cast(),
                    inner_group.cast(),
                    heap,
                    index,
                    keys.cast(),
                    nkeys,
                    snap,
                    router.cast(),
                    stats.cast(),
                    star.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut init_ok,
                    eb,
                );
            })?;
            if !init_ok {
                return Ok(());
            }
            let pull_res = two_preagg_pull(&mut ctx, snap, used_fallback);
            let fin_res = call_eb(|eb| {
                sift_r3_rs_two_preagg_ctx_finish((&mut *ctx as *mut CTwoPreaggCtx).cast(), eb);
            });
            ok = pull_res?;
            fin_res
        })
    };
    if st.is_ok() {
        unsafe { finish_out(out, err, ok) }
    } else {
        st
    }
}
pub(super) unsafe fn cov_add(
    cov_p: *mut CSiftTwoCoverage,
    part_gen: u64,
    granule: u32,
    arm_mask: u32,
    whole_granule: bool,
    mp: *const CSiftPreaggMonthPlan,
) -> Result<(), SiftError> {
    if cov_p.is_null() {
        return Ok(());
    }
    unsafe {
        let cov = &mut *cov_p;
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cov.cx);
        if cov.nentries == cov.cap {
            let ncap = (cov.cap * 2).max(16);
            let bytes = (ncap as usize) * size_of::<CSiftTwoGranCov>();
            cov.entries = call_eb(|eb| {
                if !cov.entries.is_null() {
                    sift_pg_f2_storage::storage::leaf::pg_repalloc(
                        cov.entries.cast::<c_void>(),
                        bytes,
                        eb,
                    )
                } else {
                    sift_f2pg_two_mcxt_alloc(ptr::null_mut(), bytes, 0, false, eb)
                }
            })?
            .cast::<CSiftTwoGranCov>();
            cov.cap = ncap;
        }
        if cov.ht.is_null() || ((cov.nentries + 1) as u32) * 2 > cov.hmask + 1 {
            let hcap = cov_ht_next_cap(cov.nentries.max(0) as usize);
            let ht = call_eb(|eb| {
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), hcap * size_of::<u32>(), 0, true, eb)
            })?
            .cast::<u32>();
            let ne = cov.nentries.max(0) as usize;
            let pairs: Vec<_> = sift_pg_base::guard::opt_slice(cov.entries, ne)
                .iter()
                .map(|ent| (ent.part_gen, ent.granule))
                .collect();
            cov_rehash(&pairs, sift_pg_base::guard::opt_slice_mut(ht, hcap));
            if !cov.ht.is_null() {
                sift_f2pg_two_pfree(cov.ht.cast());
            }
            cov.ht = ht;
            cov.hmask = (hcap - 1) as u32;
        }
        let e = &mut *cov.entries.add(cov.nentries as usize);
        *e = CSiftTwoGranCov {
            part_gen,
            granule,
            arm_mask,
            whole_granule,
            nmonths: 0,
            day_lo: ptr::null_mut(),
            day_hi: ptr::null_mut(),
        };
        if !whole_granule && !mp.is_null() && (*mp).nmonths > 0 {
            let nm = (*mp).nmonths as usize;
            e.nmonths = nm as u32;
            e.day_lo = call_eb(|eb| {
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), nm * size_of::<i32>(), 0, false, eb)
            })?
            .cast::<i32>();
            e.day_hi = call_eb(|eb| {
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), nm * size_of::<i32>(), 0, false, eb)
            })?
            .cast::<i32>();
            months_to_day_bounds(
                opt_slice((*mp).months, nm),
                sift_pg_base::guard::opt_slice_mut(e.day_lo, nm),
                sift_pg_base::guard::opt_slice_mut(e.day_hi, nm),
            );
            if cov.date_leaf < 0 {
                cov.date_leaf = (*mp).date_leaf;
            }
        }
        cov.nentries += 1;
        let hts = sift_pg_base::guard::opt_slice_mut(cov.ht, (cov.hmask + 1) as usize);
        cov_insert_one(hts, part_gen, granule, cov.nentries as u32);
        Ok(())
    }
}
pub(super) fn ctx_month_plans_equal(a: &CTwoPreaggCtx, b: &CTwoPreaggCtx) -> bool {
    unsafe {
        month_plans_equal(
            a.gran_partial,
            a.mplan.date_leaf,
            opt_slice(a.mplan.months, a.mplan.nmonths.max(0) as usize),
            b.gran_partial,
            b.mplan.date_leaf,
            opt_slice(b.mplan.months, b.mplan.nmonths.max(0) as usize),
        )
    }
}
pub(super) fn shared_disable_deferred(sh: &mut TwoSharedScanState, any_partial: bool) -> bool {
    sh.deferred_stream = false;
    unsafe {
        for k in 0..sh.narms {
            (*sh.ctxs.add(k)).allow_partial_month = false;
        }
        if any_partial || (!sh.cov.is_null() && (*sh.cov).any_uncovered) {
            sh.bailed_all = true;
            return false;
        }
    }
    true
}
pub(super) fn fill_pair_ptrs(sh: &mut TwoSharedScanState) {
    sh.pok_scratch.resize(sh.narms, 0);
    sh.pchk_scratch.resize(sh.narms, 0);
    unsafe {
        for i in 0..sh.narms {
            let ext = (*sh.ctxs.add(i)).ext;
            if ext.is_null() {
                sh.pok_scratch[i] = 0;
                sh.pchk_scratch[i] = 0;
            } else {
                sh.pok_scratch[i] = (*ext).pair_ok_grans as usize;
                sh.pchk_scratch[i] = (*ext).pair_check_grans as usize;
            }
        }
    }
}
pub(super) unsafe fn shared_record_cov(
    sh: &mut TwoSharedScanState,
    part_gen: u64,
    granule: u32,
    ok_mask: u32,
    first_ok: i32,
) -> Result<(), SiftError> {
    unsafe {
        let first = &*sh.ctxs.add(first_ok as usize);
        let whole = !first.gran_partial;
        cov_add(
            sh.cov,
            part_gen,
            granule,
            ok_mask,
            whole,
            if whole { ptr::null() } else { &first.mplan },
        )?;
        (*sh.cov).any_covered = true;
        if !whole {
            (*sh.cov).any_uncovered = true;
            for i in 0..sh.narms {
                if sh.active[i] {
                    sh.arm_uncovered[i] = true;
                }
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_two_shared_try_whole_cb(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut res = false;
    let st = unsafe {
        crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            if arg.is_null() || o.is_null() {
                return Ok(());
            }
            let sh = &mut *arg.cast::<TwoSharedScanState>();
            if sh.bailed_all {
                return Ok(());
            }
            two_preagg_shared_reset_cache(sh)?;
            let Some(offer) = crate::views::OfferView::from_raw(o) else {
                return Ok(());
            };
            let part_gen = offer.read_gen();
            let mut all_ok = true;
            let mut same_cov = true;
            let mut any_partial = false;
            let mut any_data_rej = false;
            let mut first_ok = -1i32;
            let mut ok_mask = 0u64;
            sh.data_rej_scratch.resize(sh.narms, false);
            sh.data_rej_scratch.fill(false);
            sh.whole_done_scratch.resize(sh.narms, false);
            sh.whole_done_scratch.fill(false);
            for i in 0..sh.narms {
                if !sh.active[i] {
                    continue;
                }
                let ci = &mut *sh.ctxs.add(i);
                ci.gran_data_rejected = false;
                let ok = two_preagg_try_granule_rs(ci, o)?;
                if ok {
                    if i < 64 {
                        ok_mask |= 1u64 << i;
                    }
                    if first_ok < 0 {
                        first_ok = i as i32;
                    } else if !ctx_month_plans_equal(&*sh.ctxs.add(first_ok as usize), ci) {
                        same_cov = false;
                    }
                    any_partial |= ci.gran_partial;
                    sh.whole_sets[i].insert(part_gen);
                    sh.whole_done_scratch[i] = true;
                } else {
                    all_ok = false;
                    sh.data_rej_scratch[i] = ci.gran_data_rejected;
                    any_data_rej |= sh.data_rej_scratch[i];
                }
            }
            fill_pair_ptrs(sh);
            let step = decide_whole_part_step(
                sh.deferred_stream,
                !sh.cov.is_null(),
                !sh.cov.is_null() && (*sh.cov).any_covered,
                sh.allow_bail_all,
                all_ok,
                same_cov,
                any_partial,
                any_data_rej,
                first_ok,
                ok_mask,
                sh.lead_idx,
                &mut sh.active,
                &mut sh.arm_bailed,
                &sh.data_rej_scratch,
                &sh.whole_done_scratch,
                &sh.pok_scratch,
                &sh.pchk_scratch,
            );
            sh.lead_idx = step.new_lead_idx;
            if step.action == SharedStepAction::BailAllReturnFalse {
                sh.bailed_all = true;
                return Ok(());
            }
            two_preagg_shared_flush_all(arg.cast())?;
            match step.action {
                SharedStepAction::RecordCovAndReturnTrue => {
                    shared_record_cov(sh, part_gen, u32::MAX, step.ok_mask as u32, step.first_ok)?;
                }
                SharedStepAction::DisableDeferred => {
                    if !shared_disable_deferred(sh, any_partial) {
                        return Ok(());
                    }
                }
                _ => {}
            }
            res = step.new_lead_ok;
            Ok(())
        })
    };
    if st.is_ok() {
        unsafe { finish_out(out, err, res) }
    } else {
        st
    }
}
