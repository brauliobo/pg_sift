use super::cache::{
    TwoSharedScanState, two_preagg_has_viable_stored, two_preagg_prune_stored_static,
    two_preagg_shared_flush_all, two_preagg_shared_reset_cache,
};
use crate::common::{err_failed, err_status, finish_out};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggMonthPlan};
use crate::sink::core::sift_r3_rs_pull_begin;
use crate::sink::granule::sift_r3_rs_pull_next;
use crate::source::plan_injective::{
    SiftR3RsPreaggCoverPartsArgs, SiftR3RsTwoPreaggCtxInitArgs, sift_r3_rs_preagg_cover_parts,
    sift_r3_rs_two_preagg_ctx_finish, sift_r3_rs_two_preagg_ctx_init,
};
use crate::source::small::sift_r3_rs_preagg_probe_first_granule;
use crate::two::core::abi::{
    CSiftTwoCellsPlan, CSiftTwoCoverage, CSiftTwoExtPlan, CSiftTwoSharedArm, CTwoPreaggCtx,
    CTwoPullProgress, CTwoUnRun, TWO_EXT_MAGIC, TWO_SEC_DERIVED_LIST,
};
use crate::two::core::comp::{two_preagg_gran_set_new, two_preagg_gran_set_skip};
use crate::two::core::pg::{
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_current, sift_f2pg_two_mcxt_switch,
    sift_f2pg_two_misc_op, sift_f2pg_two_pfree, sift_f2pg_two_rel_has_emb_preagg,
    sift_f2pg_two_rstat_inc, sift_f2pg_two_solo_probe_cb, two_preagg_try_granule,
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
    DecideWholePartStepArgs, SharedStepAction, cov_ht_next_cap, cov_insert_one, cov_rehash,
    decide_whole_part_step, month_plans_equal, months_to_day_bounds,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::c_bridges::CSiftTwoGranCov;
pub(super) use sift_pg_base::abi::consts::SIFT_BUDGET_HASH_MEM;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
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
fn can_bail(ctx: &CTwoPreaggCtx, include_data_rejected: bool, include_pair: bool) -> bool {
    if ctx.ext.is_null() {
        return false;
    }
    unsafe {
        if !(*ctx.ext).bail_no_cube || !pull_untouched(ctx) {
            return false;
        }
        if ctx.permanent_no_cube || (include_data_rejected && ctx.gran_data_rejected) {
            return true;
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
            || !(lead.permanent_no_cube || cov_bail)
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
    err: &mut SiftErrBuf,
) {
    unsafe {
        let offer = &*o;
        let desc = &*offer.desc.cast::<CSiftPartDesc>();
        if ctx.stored.is_null()
            && (desc.ext_flags & SIFT_PART_EXT_PREAGG) == 0
            && sift_part_section(offer.part, TWO_SEC_DERIVED_LIST).is_null()
        {
            if no_emb {
                ctx.permanent_no_cube = true;
            }
        } else {
            two_preagg_bind_granule(ctx, o, err);
        }
        ctx.bound = false;
    }
}
pub unsafe extern "C" fn sift_rs_two_solo_probe_cb(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                if !arg.is_null() && !o.is_null() {
                    let desc = &*(*o).desc.cast::<CSiftPartDesc>();
                    let no_emb = desc.level > 0 || !sift_f2pg_two_rel_has_emb_preagg((*o).rel);
                    probe_one(&mut *arg.cast::<CTwoPreaggCtx>(), o, no_emb, &mut *err);
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
pub(super) unsafe fn two_preagg_pull(
    ctx: &mut CTwoPreaggCtx,
    snap: *mut sift_abi::HostSnap,
    used_fallback: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let u = ctx.u;
        let grans0 = (*(*u).stats).grans_preagg;
        if !ctx.ext.is_null() && (*ctx.ext).bail_no_cube {
            if !two_preagg_prune_stored_static(ctx, (*u).host) {
                if !(*ctx.ext).data_bailed.is_null() {
                    *(*ctx.ext).data_bailed = true;
                }
                return false;
            }
            let _ = sift_r3_rs_preagg_probe_first_granule(
                (*u).vet_heap.cast(),
                (*u).host,
                snap,
                sift_f2pg_two_solo_probe_cb as *const c_void,
                core::ptr::from_mut(ctx).cast::<c_void>(),
                err,
            );
            return_on_error!(err, false);
            if ctx.permanent_no_cube {
                if ctx.gran_data_rejected && !(*ctx.ext).data_bailed.is_null() {
                    *(*ctx.ext).data_bailed = true;
                }
                return false;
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
            let _ = sift_r3_rs_preagg_cover_parts(SiftR3RsPreaggCoverPartsArgs {
                heap: (*u).vet_heap.cast(),
                base: (*u).host,
                snap,
                router: (*u).ps.router,
                stored: ctx.stored,
                skip_out: &mut (*u).ps.skip_gens,
                nskip_out: &mut (*u).ps.nskip_gens,
                fold_fn: two_preagg_try_granule as *const c_void,
                arg: core::ptr::from_mut(ctx).cast::<c_void>(),
                out: &mut plan,
                err,
            });
            (*u).ps.plan = plan;
            return_on_error!(err, false);
            two_preagg_batch_flush_rs(ctx, err);
            return_on_error!(err, false);
        }
        (*u).ps.gran_bail = if !ctx.ext.is_null() && (*ctx.ext).bail_no_cube {
            &raw mut ctx.progress.gran_bailed
        } else {
            ptr::null_mut()
        };
        loop {
            sift_f2pg_two_rstat_inc(15, 1);
            let mut pull_p = ptr::null_mut();
            let _ = sift_r3_rs_pull_begin(
                (*u).host.cast(),
                snap,
                (&raw const (*u).ps).cast(),
                &mut pull_p,
                err,
            );
            (*u).pull = pull_p;
            return_on_error!(err, false);
            loop {
                let mut b = ptr::null();
                let _ = sift_r3_rs_pull_next((*u).pull, &mut b, err);
                return_on_error!(err, false);
                if b.is_null() {
                    break;
                }
                two_preagg_batch_flush_rs(ctx, err);
                return_on_error!(err, false);
                if !ctx.progress.used_fallback {
                    if can_bail(ctx, true, true) {
                        if ctx.gran_data_rejected && !(*ctx.ext).data_bailed.is_null() {
                            *(*ctx.ext).data_bailed = true;
                        }
                        let _ = sift_rs_unnest_pull_end(u.cast::<c_void>(), err);
                        return false;
                    }
                    if !(*u).star.is_null() {
                        let _ =
                            sift_f2pg_two_misc_op(7, (*u).star, (*u).pipe.cast::<c_void>(), err);
                        return_on_error!(err, false);
                    }
                    ctx.progress.used_fallback = true;
                    *used_fallback = true;
                }
                let _ = sift_rs_unnest_batch(u.cast::<c_void>(), b.cast::<c_void>(), err);
                return_on_error!(err, false);
            }
            if ctx.progress.gran_bailed {
                if ctx.gran_data_rejected && !ctx.ext.is_null() && !(*ctx.ext).data_bailed.is_null()
                {
                    *(*ctx.ext).data_bailed = true;
                }
                let _ = sift_rs_unnest_pull_end(u.cast::<c_void>(), err);
                return false;
            }
            two_preagg_batch_flush_rs(ctx, err);
            return_on_error!(err, false);
            let _ = sift_rs_unnest_pull_end(u.cast::<c_void>(), err);
            return_on_error!(err, false);
            if !ctx.progress.used_fallback
                || (*u).star.is_null()
                || !sift_f2pg_two_misc_op(8, (*u).star, ptr::null_mut(), err)
                || err_failed(err)
            {
                break;
            }
            let _ = sift_f2pg_two_misc_op(9, (*u).star, (*u).pipe.cast::<c_void>(), err);
            return_on_error!(err, false);
            sift_f2_unnest_dict_close(u.cast::<c_void>());
            let _ = sift_rs_unnest_dict_open(u.cast::<c_void>(), err);
            return_on_error!(err, false);
            (*u).ps.gran_sink = Some(two_preagg_gran_set_skip);
            (*u).ps.gran_flush = None;
            (*u).ps.gran_bail = ptr::null_mut();
            (*u).ps.gran_arg = ctx.served;
        }
        !err_failed(err)
    }
}
pub unsafe extern "C" fn sift_rs_agg_unnest_two_level(
    outer_spec: *const CSiftAggSpec,
    outer_group: *mut c_void,
    plan: *const CSiftTwoCellsPlan,
    inner_spec: *const CSiftAggSpec,
    inner_group: *mut c_void,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut c_void,
    nkeys: c_int,
    snap: *mut sift_abi::HostSnap,
    router: *const c_void,
    stats: *mut CSiftAggScanStats,
    star: *mut c_void,
    used_fallback: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ok = false;
        let _ = {
            let _f = || {
                {
                    let ext = if !plan.is_null()
                        && (*plan.cast::<CSiftTwoExtPlan>()).magic == TWO_EXT_MAGIC
                    {
                        plan.cast::<CSiftTwoExtPlan>()
                    } else {
                        ptr::null()
                    };
                    sift_pg_base::guard::write_opt(used_fallback, false);
                    let mut run = Box::<CTwoUnRun>::new(FromZeros::new_zeroed());
                    let mut ctx = Box::<CTwoPreaggCtx>::new(FromZeros::new_zeroed());
                    let mut init_ok = false;
                    let _ = sift_r3_rs_two_preagg_ctx_init(SiftR3RsTwoPreaggCtxInitArgs {
                        ctx: (&mut *ctx as *mut CTwoPreaggCtx).cast::<c_void>(),
                        u: (&mut *run as *mut CTwoUnRun).cast::<c_void>(),
                        outer_spec: outer_spec.cast::<c_void>(),
                        outer_group,
                        plan: plan.cast::<c_void>(),
                        ext: ext.cast::<c_void>(),
                        inner_spec: inner_spec.cast::<c_void>(),
                        inner_group,
                        heap,
                        index,
                        keys,
                        nkeys,
                        snap,
                        router,
                        stats: stats.cast::<c_void>(),
                        star,
                        shared_stored: ptr::null_mut(),
                        shared: ptr::null_mut(),
                        out: &mut init_ok,
                        err,
                    });
                    if err_failed(err) || !init_ok {
                        return Ok(());
                    }
                    ok = two_preagg_pull(&mut ctx, snap, used_fallback, err);
                    let mut fin_eb = SiftErrBuf::uninit_header();
                    let fin_err = if err_failed(err) {
                        fin_eb.as_mut_ptr()
                    } else {
                        err
                    };
                    let _ = sift_r3_rs_two_preagg_ctx_finish(
                        (&mut *ctx as *mut CTwoPreaggCtx).cast::<c_void>(),
                        fin_err,
                    );
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, ok)
    }
}
pub(super) unsafe fn cov_add(
    cov_p: *mut CSiftTwoCoverage,
    part_gen: u64,
    granule: u32,
    arm_mask: u32,
    whole_granule: bool,
    mp: *const CSiftPreaggMonthPlan,
    err: &mut SiftErrBuf,
) {
    if cov_p.is_null() {
        return;
    }
    unsafe {
        let cov = &mut *cov_p;
        let old = sift_f2pg_two_mcxt_switch(cov.cx);
        if cov.nentries == cov.cap {
            let ncap = (cov.cap * 2).max(16);
            let bytes = (ncap as usize) * size_of::<CSiftTwoGranCov>();
            cov.entries = if !cov.entries.is_null() {
                sift_pg_f2_storage::storage::leaf::pg_repalloc(
                    cov.entries.cast::<c_void>(),
                    bytes,
                    err,
                )
            } else {
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), bytes, 0, false, err)
            }
            .cast::<CSiftTwoGranCov>();
            if err_failed(err) {
                sift_f2pg_two_mcxt_switch(old);
                return;
            }
            cov.cap = ncap;
        }
        if cov.ht.is_null() || ((cov.nentries + 1) as u32) * 2 > cov.hmask + 1 {
            let hcap = cov_ht_next_cap(cov.nentries.max(0) as usize);
            let ht =
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), hcap * size_of::<u32>(), 0, true, err)
                    .cast::<u32>();
            if err_failed(err) {
                sift_f2pg_two_mcxt_switch(old);
                return;
            }
            let ne = cov.nentries.max(0) as usize;
            let pairs: Vec<_> = sift_pg_base::guard::opt_slice(cov.entries, ne)
                .iter()
                .map(|ent| (ent.part_gen, ent.granule))
                .collect();
            let hts = core::slice::from_raw_parts_mut(ht, hcap);
            cov_rehash(&pairs, hts);
            if !cov.ht.is_null() {
                sift_f2pg_two_pfree(cov.ht.cast::<c_void>());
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
            e.day_lo =
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), nm * size_of::<i32>(), 0, false, err)
                    .cast::<i32>();
            e.day_hi =
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), nm * size_of::<i32>(), 0, false, err)
                    .cast::<i32>();
            if err_failed(err) {
                sift_f2pg_two_mcxt_switch(old);
                return;
            }
            months_to_day_bounds(
                opt_slice((*mp).months, nm),
                core::slice::from_raw_parts_mut(e.day_lo, nm),
                core::slice::from_raw_parts_mut(e.day_hi, nm),
            );
            if cov.date_leaf < 0 {
                cov.date_leaf = (*mp).date_leaf;
            }
        }
        cov.nentries += 1;
        let hts = core::slice::from_raw_parts_mut(cov.ht, (cov.hmask + 1) as usize);
        cov_insert_one(hts, part_gen, granule, cov.nentries as u32);
        sift_f2pg_two_mcxt_switch(old);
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
pub(super) fn collect_pair_ptrs(sh: &TwoSharedScanState) -> (Vec<usize>, Vec<usize>) {
    let mut pok = Vec::with_capacity(sh.narms);
    let mut pchk = Vec::with_capacity(sh.narms);
    unsafe {
        for i in 0..sh.narms {
            let ext = (*sh.ctxs.add(i)).ext;
            if ext.is_null() {
                pok.push(0);
                pchk.push(0);
            } else {
                pok.push((*ext).pair_ok_grans as usize);
                pchk.push((*ext).pair_check_grans as usize);
            }
        }
    }
    (pok, pchk)
}
pub(super) unsafe fn shared_record_cov(
    sh: &mut TwoSharedScanState,
    part_gen: u64,
    granule: u32,
    ok_mask: u32,
    first_ok: i32,
    err: *mut SiftErrBuf,
) {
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
            &mut *err,
        );
        return_on_error!(err);
        (*sh.cov).any_covered = true;
        if !whole {
            (*sh.cov).any_uncovered = true;
            for i in 0..sh.narms {
                if sh.active[i] {
                    sh.arm_uncovered[i] = true;
                }
            }
        }
    }
}
pub unsafe extern "C" fn sift_rs_two_shared_try_whole_cb(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut res = false;
        let _ = {
            let _f = || {
                if arg.is_null() || o.is_null() {
                    return Ok(());
                }
                {
                    let sh = &mut *arg.cast::<TwoSharedScanState>();
                    if sh.bailed_all {
                        return Ok(());
                    }
                    two_preagg_shared_reset_cache(sh, err);
                    return_on_error!(err, Ok(()));
                    let part_gen = (*(*o).desc.cast::<CSiftPartDesc>()).part_gen;
                    let (mut all_ok, mut same_cov, mut any_partial) = (true, true, false);
                    let (mut any_data_rej, mut first_ok, mut ok_mask) = (false, -1i32, 0u64);
                    let mut data_rej = vec![false; sh.narms];
                    let mut whole_done = vec![false; sh.narms];
                    for i in 0..sh.narms {
                        if !sh.active[i] {
                            continue;
                        }
                        let ci = &mut *sh.ctxs.add(i);
                        ci.gran_data_rejected = false;
                        let ok = two_preagg_try_granule_rs(ci, o, &mut *err);
                        return_on_error!(err, Ok(()));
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
                            whole_done[i] = true;
                        } else {
                            all_ok = false;
                            data_rej[i] = ci.gran_data_rejected;
                            any_data_rej |= data_rej[i];
                        }
                    }
                    let (pok, pchk) = collect_pair_ptrs(sh);
                    let step = decide_whole_part_step(DecideWholePartStepArgs {
                        deferred_stream: sh.deferred_stream,
                        has_cov: !sh.cov.is_null(),
                        cov_any_covered: !sh.cov.is_null() && (*sh.cov).any_covered,
                        allow_bail_all: sh.allow_bail_all,
                        all_ok_in: all_ok,
                        same_cov,
                        _any_partial: any_partial,
                        any_data_rej,
                        first_ok_in: first_ok,
                        ok_mask_in: ok_mask,
                        lead_idx_in: sh.lead_idx,
                        active: &mut sh.active,
                        arm_bailed: &mut sh.arm_bailed,
                        data_rejected: &data_rej,
                        arm_whole_done: &whole_done,
                        pair_ok: &pok,
                        pair_check: &pchk,
                    });
                    sh.lead_idx = step.new_lead_idx;
                    if step.action == SharedStepAction::BailAllReturnFalse {
                        sh.bailed_all = true;
                        return Ok(());
                    }
                    two_preagg_shared_flush_all(arg, err);
                    return_on_error!(err, Ok(()));
                    match step.action {
                        SharedStepAction::RecordCovAndReturnTrue => {
                            shared_record_cov(
                                sh,
                                part_gen,
                                u32::MAX,
                                step.ok_mask as u32,
                                step.first_ok,
                                err,
                            );
                        }
                        SharedStepAction::DisableDeferred => {
                            if !shared_disable_deferred(sh, any_partial) {
                                return Ok(());
                            }
                        }
                        _ => {}
                    }
                    res = !err_failed(err) && step.new_lead_ok;
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, res)
    }
}
