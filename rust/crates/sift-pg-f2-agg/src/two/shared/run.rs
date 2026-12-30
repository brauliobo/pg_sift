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
use sift_pg_base::guard::{opt_slice, opt_slice_mut, write_opt};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::scope::unnest::dict_map::{
    sift_f2_unnest_dict_close, sift_rs_unnest_dict_open,
};
use sift_pg_f2_scope::scope::unnest::run::{sift_rs_unnest_batch, sift_rs_unnest_pull_end};
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::leaf::custom_scan::{
    agg_star_attach, agg_star_next_raw, agg_star_open_raw,
};
use sift_pg_f2_storage::storage::part::base::read::sift_part_section;
#[inline]
unsafe fn note_data_bailed(ext: Option<&CSiftTwoExtPlan>) {
    if let Some(e) = ext {
        unsafe { write_opt(e.data_bailed, true) };
    }
}
#[inline]
fn pull_untouched(ctx: &CTwoPreaggCtx) -> bool {
    !ctx.progress.used_fallback
        && unsafe {
            let u = &*ctx.u;
            (&*u.stats).grans_preagg == ctx.progress.grans0
        }
}
#[inline]
fn can_bail(ctx: &CTwoPreaggCtx, include_pair: bool) -> bool {
    unsafe {
        let Some(ext) = ctx.ext.as_ref() else {
            return false;
        };
        if !ext.bail_no_cube || !pull_untouched(ctx) {
            return false;
        }
        if ctx.permanent_no_cube {
            return true;
        }
        if ctx.gran_data_rejected {
            return false;
        }
        ((include_pair && !ext.pair_ok_grans.is_null() && ctx.derived_cubes.is_null())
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
        let n = active.len();
        let ctx_sl = opt_slice(ctxs, n);
        let arm_sl = opt_slice(arms, n);
        let (Some(lead), Some(lead_arm)) = (ctx_sl.get(lead_idx), arm_sl.get(lead_idx)) else {
            return false;
        };
        if !lead_arm.allow_bail
            || !(lead.permanent_no_cube || (cov_bail && !lead.gran_data_rejected))
            || !pull_untouched(lead)
        {
            return false;
        }
        ctx_sl
            .iter()
            .zip(active)
            .all(|(c, &act)| !act || pull_untouched(c))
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
        let ext = { let p = ctx.ext; p.as_ref() };
        let (vet_heap, host, star, pipe, grans0) = {
            let ur = &*u;
            (ur.vet_heap, ur.host, ur.star, ur.pipe, (&*ur.stats).grans_preagg)
        };
        if let Some(e) = ext && e.bail_no_cube {
            if !two_preagg_prune_stored_static(ctx, host.cast()) {
                write_opt(e.data_bailed, true);
                return Ok(false);
            }
            call_eb(|eb| {
                sift_r3_rs_preagg_probe_first_granule(
                    vet_heap.cast(), host, snap, sift_rs_two_solo_probe_cb,
                    core::ptr::from_mut(ctx).cast(), eb,
                );
            })?;
            if ctx.permanent_no_cube {
                if ctx.gran_data_rejected {
                    write_opt(e.data_bailed, true);
                }
                return Ok(false);
            }
        }
        if ext.is_some_and(|e| e.dead_left_dim >= 0) {
            ctx.served = two_preagg_gran_set_new(sift_f2pg_two_mcxt_current());
        }
        ctx.progress = CTwoPullProgress { grans0, used_fallback: false, gran_bailed: false, _pad: [0; 6] };
        if !ctx.stored.is_null() && (star.is_null() || ext.is_some_and(|e| e.dead_left_dim < 0)) {
            let (router, skip_p, nskip_p) = {
                let um = &mut *u;
                (um.ps.router, &raw mut um.ps.skip_gens, &raw mut um.ps.nskip_gens)
            };
            let mut plan = ptr::null();
            call_eb(|eb| {
                sift_r3_rs_preagg_cover_parts(
                    vet_heap.cast(), host, snap, router, ctx.stored, skip_p, nskip_p,
                    (two_preagg_try_granule as *const u8).cast(),
                    core::ptr::from_mut(ctx).cast(), &mut plan, eb,
                );
            })?;
            (&mut *u).ps.plan = plan;
            two_preagg_batch_flush_rs(ctx)?;
        }
        (&mut *u).ps.gran_bail = if ext.is_some_and(|e| e.bail_no_cube) {
            &raw mut ctx.progress.gran_bailed
        } else {
            ptr::null_mut()
        };
        loop {
            sift_f2pg_two_rstat_inc(15, 1);
            let ps_p = &raw const (&*u).ps;
            let mut pull_p = ptr::null_mut();
            pg_try(|eb| sift_r3_rs_pull_begin(host.cast(), snap, ps_p.cast(), &mut pull_p, eb))?;
            (&mut *u).pull = pull_p;
            loop {
                let mut b = ptr::null();
                pg_try(|eb| sift_r3_rs_pull_next(pull_p, &mut b, eb))?;
                if b.is_null() {
                    break;
                }
                two_preagg_batch_flush_rs(ctx)?;
                if !ctx.progress.used_fallback {
                    if can_bail(ctx, true) {
                        if ctx.gran_data_rejected {
                            note_data_bailed(ext);
                        }
                        let _ = pg_try(|eb| sift_rs_unnest_pull_end(u.cast(), eb));
                        return Ok(false);
                    }
                    if !star.is_null() {
                        pg_try(|eb| agg_star_open_raw(star, pipe.cast(), eb))?;
                    }
                    ctx.progress.used_fallback = true;
                    *used_fallback = true;
                }
                pg_try(|eb| sift_rs_unnest_batch(u.cast(), b.cast(), eb))?;
            }
            if ctx.progress.gran_bailed {
                if ctx.gran_data_rejected {
                    note_data_bailed(ext);
                }
                let _ = pg_try(|eb| sift_rs_unnest_pull_end(u.cast(), eb));
                return Ok(false);
            }
            two_preagg_batch_flush_rs(ctx)?;
            pg_try(|eb| sift_rs_unnest_pull_end(u.cast(), eb))?;
            if !ctx.progress.used_fallback || star.is_null() {
                break;
            }
            let mut matched = false;
            pg_try(|eb| agg_star_next_raw(star, &mut matched, eb))?;
            if !matched {
                break;
            }
            pg_try(|eb| agg_star_attach(star, pipe.cast(), eb))?;
            sift_f2_unnest_dict_close(u.cast());
            pg_try(|eb| sift_rs_unnest_dict_open(u.cast(), eb))?;
            let um = &mut *u;
            um.ps.gran_sink = Some(two_preagg_gran_set_skip);
            um.ps.gran_flush = None;
            um.ps.gran_bail = ptr::null_mut();
            um.ps.gran_arg = ctx.served;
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
            let ext = plan
                .cast::<CSiftTwoExtPlan>()
                .as_ref()
                .filter(|e| e.magic == TWO_EXT_MAGIC)
                .map_or(ptr::null(), core::ptr::from_ref);
            write_opt(used_fallback, false);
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
            let pairs: Vec<_> = opt_slice(cov.entries, ne)
                .iter()
                .map(|ent| (ent.part_gen, ent.granule))
                .collect();
            cov_rehash(&pairs, opt_slice_mut(ht, hcap));
            if !cov.ht.is_null() {
                sift_f2pg_two_pfree(cov.ht.cast());
            }
            cov.ht = ht;
            cov.hmask = (hcap - 1) as u32;
        }
        let entries_sl = opt_slice_mut(cov.entries, cov.cap as usize);
        let Some(e) = entries_sl.get_mut(cov.nentries as usize) else {
            return Ok(());
        };
        *e = CSiftTwoGranCov {
            part_gen,
            granule,
            arm_mask,
            whole_granule,
            nmonths: 0,
            day_lo: ptr::null_mut(),
            day_hi: ptr::null_mut(),
        };
        if !whole_granule
            && let Some(mpr) = mp.as_ref()
            && mpr.nmonths > 0
        {
            let nm = mpr.nmonths as usize;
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
                opt_slice(mpr.months, nm),
                opt_slice_mut(e.day_lo, nm),
                opt_slice_mut(e.day_hi, nm),
            );
            if cov.date_leaf < 0 {
                cov.date_leaf = mpr.date_leaf;
            }
        }
        cov.nentries += 1;
        let hts = opt_slice_mut(cov.ht, (cov.hmask + 1) as usize);
        cov_insert_one(hts, part_gen, granule, cov.nentries as u32);
        Ok(())
    }
}
pub(super) fn record_ok_ctx(
    ctx_sl: &[CTwoPreaggCtx],
    i: usize,
    ci: &CTwoPreaggCtx,
    ok_mask: &mut u64,
    first_ok: &mut i32,
    same_cov: &mut bool,
    any_partial: &mut bool,
) {
    if i < 64 {
        *ok_mask |= 1u64 << i;
    }
    if *first_ok < 0 {
        *first_ok = i as i32;
    } else if let Some(fc) = ctx_sl.get(*first_ok as usize)
        && !ctx_month_plans_equal(fc, ci)
    {
        *same_cov = false;
    }
    *any_partial |= ci.gran_partial;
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
        for c in opt_slice_mut(sh.ctxs, sh.narms) {
            c.allow_partial_month = false;
        }
        if any_partial || sh.cov.as_ref().is_some_and(|c| c.any_uncovered) {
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
        for ((pok, pchk), c) in sh
            .pok_scratch
            .iter_mut()
            .zip(&mut sh.pchk_scratch)
            .zip(opt_slice(sh.ctxs, sh.narms))
        {
            if let Some(ext) = c.ext.as_ref() {
                *pok = ext.pair_ok_grans as usize;
                *pchk = ext.pair_check_grans as usize;
            } else {
                *pok = 0;
                *pchk = 0;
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
        let Some(first) = opt_slice(sh.ctxs, sh.narms).get(first_ok as usize) else {
            return Ok(());
        };
        let whole = !first.gran_partial;
        cov_add(
            sh.cov,
            part_gen,
            granule,
            ok_mask,
            whole,
            if whole { ptr::null() } else { &first.mplan },
        )?;
        if let Some(cov) = sh.cov.as_mut() {
            cov.any_covered = true;
            if !whole {
                cov.any_uncovered = true;
                for i in 0..sh.narms {
                    if sh.active[i] {
                        sh.arm_uncovered[i] = true;
                    }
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
                let ok = {
                    let Some(ci) = opt_slice_mut(sh.ctxs, sh.narms).get_mut(i) else {
                        break;
                    };
                    ci.gran_data_rejected = false;
                    two_preagg_try_granule_rs(ci, o)?
                };
                let ctx_sl = opt_slice(sh.ctxs, sh.narms);
                let Some(ci) = ctx_sl.get(i) else {
                    break;
                };
                if ok {
                    record_ok_ctx(
                        ctx_sl,
                        i,
                        ci,
                        &mut ok_mask,
                        &mut first_ok,
                        &mut same_cov,
                        &mut any_partial,
                    );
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
                sh.cov.as_ref().is_some_and(|c| c.any_covered),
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
