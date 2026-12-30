use super::cache::{
    TwoSharedScanState, two_preagg_ctx_needs_hybrid_month, two_preagg_prune_stored_static,
    two_preagg_shared_flush_all, two_preagg_shared_reset_cache,
};
use super::run::*;
use crate::common::{call_eb, finish_out, sift_host_pg_mcxt_delete};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::sink::core::sift_r3_rs_pull_begin;
use crate::sink::granule::sift_r3_rs_pull_next;
use crate::source::plan_injective::{
    sift_r3_rs_preagg_cover_parts, sift_r3_rs_two_preagg_ctx_finish, sift_r3_rs_two_preagg_ctx_init,
};
use crate::source::small::{
    CSiftF2ExtBatch, CTwoSlabArmMap, sift_r3_rs_derived_list_close_mvcc_cache,
    sift_r3_rs_preagg_probe_first_granule, sift_r3_rs_two_fanout_slab_batch,
    two_preagg_prepare_slab_fanout,
};
use crate::two::core::abi::{
    CSiftTwoExtPlan, CSiftTwoSharedArm, CTwoPreaggCtx, CTwoPullProgress, CTwoUnRun, TWO_EXT_MAGIC,
};
use crate::two::core::comp::{
    two_preagg_gran_set_add, two_preagg_gran_set_new, two_preagg_gran_set_skip,
};
use crate::two::core::pg::{
    sift_f2agg_mcxt_create, sift_f2pg_two_list_copy, sift_f2pg_two_list_lappend,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_current, sift_f2pg_two_rel_has_emb_preagg,
    sift_f2pg_two_rstat_inc, sift_f2pg_two_shared_flush_all_cb, sift_f2pg_two_shared_try_gran_cb,
    sift_f2pg_two_shared_try_whole_cb, sift_f2pg_two_stored_open_shared,
};
use crate::two::fold::par::two_preagg_batch_flush_rs;
use crate::two::fold::try_gran::two_preagg_try_granule_rs;
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::cohort::WholeGenSet;
use sift_f2_agg::two_preagg::shared_coord::{
    GranuleStepInput, SharedStepAction, TwoSharedCacheState, bail_paired_arms, decide_granule_step,
};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::scope::unnest::run::{sift_rs_unnest_batch, sift_rs_unnest_pull_end};
use sift_pg_f2_storage::storage::leaf::custom_scan::{
    agg_star_open_raw, derived_list_unlock, preagg_stored_close_list,
};
#[inline]
fn mark_active_uncovered(sh: &mut TwoSharedScanState) {
    for (u, &act) in sh.arm_uncovered.iter_mut().zip(&sh.active) {
        if act {
            *u = true;
        }
    }
}
#[inline]
fn set_arm_bailed(a: &mut CSiftTwoSharedArm) {
    a.bailed = true;
    a.handled = false;
    a.needs_stream = false;
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_shared_try_gran_cb(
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
            two_preagg_shared_reset_cache(sh)?;
            let Some(offer) = crate::views::OfferView::from_raw(o) else {
                return Ok(());
            };
            let part_gen = offer.read_gen();
            let o_g = (&*o).g;
            let mut lead_ok = false;
            let mut same_cov = true;
            let mut any_partial = false;
            let mut any_data_rej = false;
            let mut n_active = 0usize;
            let mut n_ok = 0usize;
            let mut first_ok = -1i32;
            let mut ok_mask = 0u64;
            sh.data_rej_scratch.resize(sh.narms, false);
            sh.data_rej_scratch.fill(false);
            for i in 0..sh.narms {
                if !sh.active[i] {
                    continue;
                }
                n_active += 1;
                let ok = {
                    let Some(ci) = opt_slice_mut(sh.ctxs, sh.narms).get_mut(i) else {
                        break;
                    };
                    if sh.whole_sets[i].contains(part_gen) {
                        ci.gran_partial = false;
                        true
                    } else {
                        ci.gran_data_rejected = false;
                        two_preagg_try_granule_rs(ci, o)?
                    }
                };
                let ctx_sl = opt_slice(sh.ctxs, sh.narms);
                let Some(ci) = ctx_sl.get(i) else {
                    break;
                };
                if ok {
                    n_ok += 1;
                    super::run::record_ok_ctx(
                        ctx_sl,
                        i,
                        ci,
                        &mut ok_mask,
                        &mut first_ok,
                        &mut same_cov,
                        &mut any_partial,
                    );
                } else {
                    sh.data_rej_scratch[i] = ci.gran_data_rejected;
                    any_data_rej |= sh.data_rej_scratch[i];
                }
                if (i as i32) == sh.lead_idx {
                    lead_ok = ok;
                } else if ok {
                    two_preagg_gran_set_add(sh.served[i].cast(), o);
                } else {
                    sh.missed[i] = true;
                }
            }
            fill_pair_ptrs(sh);
            let inp = GranuleStepInput {
                deferred_stream: sh.deferred_stream,
                has_cov: !sh.cov.is_null(),
                cov_any_covered: sh.cov.as_ref().is_some_and(|c| c.any_covered),
                allow_bail_all: sh.allow_bail_all,
                any_partial,
                any_data_rej,
                same_cov,
                n_active,
                n_ok,
                first_ok,
                ok_mask,
                lead_idx: sh.lead_idx,
                lead_ok,
            };
            let step = decide_granule_step(
                inp,
                &mut sh.active,
                &mut sh.arm_bailed,
                &mut sh.missed,
                &sh.data_rej_scratch,
                &sh.pok_scratch,
                &sh.pchk_scratch,
            );
            sh.lead_idx = step.new_lead_idx;
            res = match step.action {
                SharedStepAction::BailAllReturnFalse => {
                    sh.bailed_all = true;
                    false
                }
                SharedStepAction::MarkAllUncoveredReturnTrue => {
                    if let Some(cov) = sh.cov.as_mut() {
                        cov.any_uncovered = true;
                    }
                    mark_active_uncovered(sh);
                    true
                }
                SharedStepAction::RecordCovAndReturnTrue => {
                    shared_record_cov(sh, part_gen, o_g, step.ok_mask as u32, step.first_ok)?;
                    true
                }
                SharedStepAction::RecordPartialArmCovReturnTrue => {
                    cov_add(
                        sh.cov,
                        part_gen,
                        o_g,
                        step.ok_mask as u32,
                        true,
                        ptr::null(),
                    )?;
                    if let Some(cov) = sh.cov.as_mut() {
                        cov.any_covered = true;
                        cov.any_uncovered = true;
                    }
                    for i in 0..sh.narms {
                        if sh.active[i] && ((step.ok_mask >> i) & 1) == 0 {
                            sh.arm_uncovered[i] = true;
                        }
                    }
                    true
                }
                SharedStepAction::DisableDeferred => {
                    shared_disable_deferred(sh, any_partial) && step.new_lead_ok
                }
                SharedStepAction::ReturnNormal => step.new_lead_ok,
            };
            Ok(())
        })
    };
    if st.is_ok() {
        unsafe { finish_out(out, err, res) }
    } else {
        st
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_shared_flush_all_cb(
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(err, || two_preagg_shared_flush_all(arg.cast())) }
}
struct SharedProbeArg {
    sh: *mut TwoSharedScanState,
    arms: *mut CSiftTwoSharedArm,
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_shared_probe_cb(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            if arg.is_null() {
                return Ok(());
            }
            let Some(offer) = crate::views::OfferView::from_raw(o) else {
                return Ok(());
            };
            let Some(desc) = offer.desc() else {
                return Ok(());
            };
            let pa = &*arg.cast::<SharedProbeArg>();
            let sh = &mut *pa.sh;
            let no_emb = desc.level > 0 || !sift_f2pg_two_rel_has_emb_preagg(offer.rel());
            let n_act = sh.active.len();
            for i in 0..n_act {
                if !sh.active[i] {
                    continue;
                }
                let perm_no_cube = {
                    let Some(ctx) = opt_slice_mut(sh.ctxs, n_act).get_mut(i) else {
                        break;
                    };
                    probe_one(ctx, o, no_emb)?;
                    ctx.permanent_no_cube
                };
                if opt_slice(pa.arms, n_act).get(i).is_some_and(|a| a.allow_bail) {
                    sh.active[i] = !perm_no_cube;
                }
            }
            fill_pair_ptrs(sh);
            let mut bailed: Vec<_> = sh.active.iter().map(|active| !active).collect();
            bail_paired_arms(
                &mut bailed,
                &mut sh.active,
                &sh.pok_scratch,
                &sh.pchk_scratch,
            );
            sh.lead_idx = -1;
            for (i, (bail, arm)) in bailed
                .into_iter()
                .zip(opt_slice_mut(pa.arms, n_act))
                .enumerate()
            {
                arm.bailed = bail;
                if !bail && sh.lead_idx < 0 {
                    sh.lead_idx = i as i32;
                }
            }
            Ok(())
        })
    }
}
unsafe fn begin_and_pull_next(
    u: *mut CTwoUnRun,
    snap: *mut HostSnap,
    ps: *const sift_abi::handles::PlanState,
) -> Result<Option<*const CSiftF2ExtBatch>, SiftError> {
    unsafe {
        let ur = &mut *u;
        if ur.pull.is_null() {
            let mut pull_p = ptr::null_mut();
            pg_try(|eb| sift_r3_rs_pull_begin(ur.host.cast(), snap, ps.cast(), &mut pull_p, eb))?;
            ur.pull = pull_p;
        }
        let mut bp = ptr::null();
        pg_try(|eb| sift_r3_rs_pull_next(ur.pull, &mut bp, eb))?;
        Ok((!bp.is_null()).then_some(bp))
    }
}
#[inline]
unsafe fn alloc_zeroed<T>(
    cx: *mut sift_abi::HostMemCtx,
    count: usize,
) -> Result<*mut T, SiftError> {
    let bytes = count
        .checked_mul(size_of::<T>())
        .ok_or_else(|| SiftError::oom("allocation size overflow", ""))?;
    unsafe {
        Ok(
            call_eb(|eb| sift_f2pg_two_mcxt_alloc(cx, bytes, align_of::<T>(), true, eb))?
                .cast::<T>(),
        )
    }
}
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_unnest_two_level_multi(
    arms: *mut CSiftTwoSharedArm,
    narms: c_int,
    heap: *mut HostRel,
    index: *mut HostRel,
    keys: *mut sift_abi::handles::ScanKeyData,
    nkeys: c_int,
    snap: *mut HostSnap,
    router: *const sift_abi::handles::SiftScopeRouter,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let st = unsafe {
        crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            if narms < 1 || arms.is_null() {
                return Ok(());
            }
            let n = narms as usize;
            let caller_cx = sift_f2pg_two_mcxt_current();
            let sh_cx = call_eb(|eb| {
                sift_f2agg_mcxt_create(caller_cx, c"sift agg two shared".as_ptr(), eb)
            })?;
            let (runs, ctxs, cache_cx, span_cx, part_mem) = match (|| -> Result<_, SiftError> {
                let runs = alloc_zeroed::<CTwoUnRun>(sh_cx, n)?;
                let ctxs = alloc_zeroed::<CTwoPreaggCtx>(sh_cx, n)?;
                let cache_cx = call_eb(|eb| {
                    sift_f2agg_mcxt_create(sh_cx, c"sift agg two shared payload".as_ptr(), eb)
                })?;
                let span_cx = call_eb(|eb| {
                    sift_f2agg_mcxt_create(sh_cx, c"sift agg two shared spans".as_ptr(), eb)
                })?;
                let mut part_mem = CSiftMemTracker {
                    name: ptr::null(),
                    root_cx: ptr::null_mut(),
                    cls: 0,
                    budget: 0,
                    soft_limit: 0,
                    hard_limit: 0,
                    peak_bytes: 0,
                    checks: 0,
                    sample_mask: 0,
                    sample_cnt: 0,
                    last_used: 0,
                    admitted_bytes: 0,
                    admit_denied: false,
                    owns_cx: false,
                    parent: ptr::null_mut(),
                    base: 0,
                };
                pg_try(|eb| {
                    (crate::host().sift_rs_r3_mem_init)(
                        (&raw mut part_mem).cast(),
                        c"sift agg two shared parts".as_ptr(),
                        sh_cx,
                        true,
                        SIFT_BUDGET_HASH_MEM,
                        1,
                        1,
                        eb,
                    )
                })?;
                Ok((runs, ctxs, cache_cx, span_cx, part_mem))
            })() {
                Ok(v) => v,
                Err(e) => {
                    let _ = pg_try(|eb| sift_host_pg_mcxt_delete(sh_cx, eb));
                    return Err(e);
                }
            };
            let mut allow_bail_all = true;
            let mut served = Vec::with_capacity(n);
            let init_arms = opt_slice(arms, n);
            for a in init_arms {
                allow_bail_all &= a.allow_bail;
                served.push(two_preagg_gran_set_new(sh_cx));
            }
            let cov_ptr = init_arms.first().map_or(ptr::null_mut(), |a| a.cov.cast());
            let mut sh = Box::new(TwoSharedScanState {
                ctxs,
                narms: n,
                lead_idx: -1,
                active: vec![false; n],
                missed: vec![false; n],
                arm_bailed: vec![false; n],
                arm_uncovered: vec![false; n],
                served,
                cov: cov_ptr,
                deferred_stream: false,
                allow_bail_all,
                bailed_all: false,
                whole_sets: (0..n).map(|_| WholeGenSet::new()).collect(),
                caches: TwoSharedCacheState::new(),
                mvcc_cache: ptr::null_mut(),
                cache_cx,
                span_cx,
                part_mem,
                part_cx: part_mem.root_cx,
                pok_scratch: vec![0; n],
                pchk_scratch: vec![0; n],
                data_rej_scratch: vec![false; n],
                whole_done_scratch: vec![false; n],
            });
            let mut n_init = 0usize;
            let mut cohort_stored: *mut c_void = ptr::null_mut();
            let body_res = (|| -> Result<bool, SiftError> {
                let _body_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
                let (vetos, fact_quals, gleaf) = {
                    let arm_sl = opt_slice(arms, n);
                    let Some(a0) = arm_sl.first() else {
                        return Ok(false);
                    };
                    let vetos: Vec<*const c_void> = arm_sl
                        .iter()
                        .map(|a| {
                            let sp = &*a.inner_spec.cast::<CSiftAggSpec>();
                            (sp.derived_list_veto as *const u8).cast()
                        })
                        .collect();
                    let a0_ispec = &*a0.inner_spec.cast::<CSiftAggSpec>();
                    let gleaf = a0_ispec.ext.as_ref().map_or(-1, |e| e.elem.group_leaf);
                    (vetos, a0_ispec.fact_quals, gleaf)
                };
                cohort_stored = {
                    let _sh_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh_cx);
                    sift_f2pg_two_stored_open_shared(
                        heap.cast(),
                        if !index.is_null() {
                            index.cast()
                        } else {
                            heap.cast()
                        },
                        fact_quals,
                        gleaf,
                        vetos.as_ptr(),
                        narms,
                    )?
                };
                let sh_raw = (&mut *sh as *mut TwoSharedScanState).cast();
                for (i, a) in opt_slice_mut(arms, n).iter_mut().enumerate() {
                    let ext = a
                        .plan
                        .cast::<CSiftTwoExtPlan>()
                        .as_ref()
                        .filter(|e| e.magic == TWO_EXT_MAGIC)
                        .map_or(ptr::null(), core::ptr::from_ref);
                    a.used_fallback = false;
                    a.has_l0_overlay = false;
                    a.needs_stream = false;
                    a.handled = false;
                    a.bailed = false;
                    let mut init_ok = false;
                    call_eb(|eb| {
                        sift_r3_rs_two_preagg_ctx_init(
                            ctxs.add(i).cast(),
                            runs.add(i).cast(),
                            a.outer_spec,
                            a.outer_group,
                            a.plan.cast(),
                            ext.cast(),
                            a.inner_spec,
                            a.inner_group,
                            heap,
                            index,
                            keys.cast(),
                            nkeys,
                            snap,
                            router.cast(),
                            a.stats.cast(),
                            a.star,
                            cohort_stored,
                            sh_raw,
                            &mut init_ok,
                            eb,
                        );
                    })?;
                    if !init_ok {
                        return Ok(false);
                    }
                    if let Some(ci) = opt_slice_mut(ctxs, n).get_mut(i) {
                        ci.allow_partial_month = false;
                    }
                    n_init = i + 1;
                }
                let mut any_viable = false;
                let mut needs_hybrid = false;
                for (a, ci) in opt_slice_mut(arms, n).iter_mut().zip(opt_slice_mut(ctxs, n)) {
                    ci.allow_partial_month = a.allow_partial;
                    if !two_preagg_prune_stored_static(ci, index.cast()) && a.allow_bail {
                        a.bailed = true;
                    } else {
                        any_viable = true;
                    }
                }
                if !any_viable {
                    return Ok(false);
                }
                if !sh.cov.is_null() {
                    for (a, ci) in opt_slice(arms, n).iter().zip(opt_slice(ctxs, n)) {
                        if !a.bailed && two_preagg_ctx_needs_hybrid_month(ci) {
                            needs_hybrid = true;
                            break;
                        }
                    }
                    sh.deferred_stream = needs_hybrid || n > 1;
                }
                for (a, ci) in opt_slice(arms, n).iter().zip(opt_slice_mut(ctxs, n)) {
                    ci.allow_partial_month = needs_hybrid && a.allow_partial;
                }
                if n == 1 && !sh.deferred_stream {
                    let (Some(c0), Some(a0)) = (
                        opt_slice_mut(ctxs, n).first_mut(),
                        opt_slice_mut(arms, n).first_mut(),
                    ) else {
                        return Ok(false);
                    };
                    c0.shared = ptr::null_mut();
                    let run_ok = two_preagg_pull(c0, snap, &mut a0.used_fallback)?;
                    if run_ok { a0.handled = true; } else { a0.bailed = true; }
                    return Ok(run_ok);
                }
                sh.lead_idx = -1;
                let mut any_bail = false;
                for (i, (act, a)) in sh.active.iter_mut().zip(opt_slice(arms, n)).enumerate() {
                    *act = !a.bailed;
                    if *act {
                        if sh.lead_idx < 0 {
                            sh.lead_idx = i as i32;
                        }
                        any_bail |= a.allow_bail;
                    }
                }
                if any_bail && sh.lead_idx >= 0 {
                    let lead0 = &*opt_slice(ctxs, n).first().map_or(ptr::null_mut(), |c| c.u);
                    let (vet_heap, host) = (lead0.vet_heap, lead0.host);
                    let mut pa = SharedProbeArg { sh: &mut *sh, arms };
                    call_eb(|eb| {
                        sift_r3_rs_preagg_probe_first_granule(
                            vet_heap.cast(), host, snap, sift_rs_two_shared_probe_cb,
                            (&raw mut pa).cast(), eb,
                        );
                    })?;
                }
                if sh.lead_idx < 0 {
                    return Ok(false);
                }
                let mut lead = opt_slice(ctxs, n).get(sh.lead_idx as usize).map_or(ptr::null_mut(), |c| c.u);
                let smap = call_eb(|eb| {
                    sift_f2pg_two_mcxt_alloc(sh_cx, n * size_of::<CTwoSlabArmMap>(), 0, true, eb)
                })?
                .cast::<CTwoSlabArmMap>();
                let slab_shared =
                    call_eb(|eb| sift_f2pg_two_mcxt_alloc(sh_cx, n, 0, true, eb))?.cast::<bool>();
                let mut active_stored: *mut sift_abi::PgList = ptr::null_mut();
                for (&act, ci) in sh.active.iter().zip(opt_slice_mut(ctxs, n)) {
                    if act {
                        let grans0 = (&*(&*ci.u).stats).grans_preagg;
                        ci.progress = CTwoPullProgress { grans0, used_fallback: false, gran_bailed: false, _pad: [0; 6] };
                        let mut sbuf = [ptr::null_mut::<u8>(); 64];
                        let ns =
                            sift_f2pg_two_list_copy(ci.stored, false, sbuf.as_mut_ptr().cast(), 64);
                        for &s in &sbuf[..ns.min(64).max(0) as usize] {
                            active_stored = sift_f2pg_two_list_lappend(
                                ptr::null_mut(),
                                active_stored,
                                s.cast(),
                                true,
                            )?;
                        }
                    }
                }
                let lead_ext_ok = opt_slice(ctxs, n)
                    .get(sh.lead_idx as usize)
                    .is_some_and(|c| c.ext.as_ref().is_some_and(|e| e.dead_left_dim < 0));
                if !active_stored.is_null() && ((&*lead).star.is_null() || lead_ext_ok) {
                    let (vet_heap, host, router, skip_p, nskip_p) = {
                        let lm = &mut *lead;
                        (lm.vet_heap, lm.host, lm.ps.router, &raw mut lm.ps.skip_gens, &raw mut lm.ps.nskip_gens)
                    };
                    let mut plan = ptr::null();
                    call_eb(|eb| {
                        sift_r3_rs_preagg_cover_parts(
                            vet_heap.cast(), host, snap, router, active_stored, skip_p, nskip_p,
                            (sift_f2pg_two_shared_try_whole_cb as *const u8).cast(),
                            sh_raw, &mut plan, eb,
                        );
                    })?;
                    (&mut *lead).ps.plan = plan;
                }
                if sh.bailed_all {
                    for a in opt_slice_mut(arms, n) {
                        a.bailed = true;
                    }
                    return Ok(false);
                }
                let pull_idx = sh.lead_idx;
                lead = opt_slice(ctxs, n).get(pull_idx as usize).map_or(ptr::null_mut(), |c| c.u);
                let mut lead_ps = {
                    let lm = &mut *lead;
                    lm.ps.gran_sink = Some(sift_f2pg_two_shared_try_gran_cb);
                    lm.ps.gran_flush = Some(sift_f2pg_two_shared_flush_all_cb);
                    lm.ps.gran_arg = sh_raw;
                    lm.ps.gran_bail = if !sh.cov.is_null() && sh.allow_bail_all {
                        &raw mut sh.bailed_all
                    } else {
                        ptr::null_mut()
                    };
                    lm.ps
                };
                two_preagg_prepare_slab_fanout(
                    ctxs.cast(), sh.active.as_ptr(), narms, pull_idx, sh_cx,
                    (&raw mut lead_ps).cast(), smap, slab_shared,
                );
                sift_f2pg_two_rstat_inc(15, 1);
                let mut run_ok = true;
                while let Some(bp) = begin_and_pull_next(lead, snap, (&raw const lead_ps).cast())? {
                    let b = &*bp;
                    if sh.lead_idx != pull_idx && let Some(cov) = sh.cov.as_mut() {
                        sh.deferred_stream = true;
                        cov.any_uncovered = true;
                        mark_active_uncovered(&mut sh);
                        continue;
                    }
                    if let Some(lead_ctx) = opt_slice_mut(ctxs, n).get_mut(sh.lead_idx as usize) {
                        two_preagg_batch_flush_rs(lead_ctx)?;
                    }
                    if shared_can_bail(
                        ctxs, &sh.active, arms, sh.lead_idx as usize,
                        !b.part.is_null() && !sh.cov.is_null() && sh.allow_bail_all,
                    ) {
                        let _ = pg_try(|eb| sift_rs_unnest_pull_end(lead.cast(), eb));
                        for (&act, a) in sh.active.iter().zip(opt_slice_mut(arms, n)) {
                            if act && a.allow_bail {
                                a.bailed = true;
                            }
                        }
                        run_ok = false;
                        break;
                    }
                    let need_star = opt_slice(arms, n)
                        .get(pull_idx as usize)
                        .is_some_and(|pa| !pa.used_fallback && !pa.has_l0_overlay);
                    let (lead_star, lead_pipe) = { let lr = &*lead; (lr.star, lr.pipe) };
                    if need_star && !lead_star.is_null() {
                        pg_try(|eb| agg_star_open_raw(lead_star, lead_pipe.cast(), eb))?;
                    }
                    if let Some(pa) = opt_slice_mut(arms, n).get_mut(pull_idx as usize) {
                        if b.part.is_null() {
                            pa.has_l0_overlay = true;
                        } else {
                            if let Some(pc) = opt_slice_mut(ctxs, n).get_mut(pull_idx as usize) {
                                pc.progress.used_fallback = true;
                            }
                            pa.used_fallback = true;
                        }
                    }
                    pg_try(|eb| sift_rs_unnest_batch(lead.cast(), bp.cast(), eb))?;
                    if b.part.is_null() {
                        call_eb(|eb| {
                            sift_r3_rs_two_fanout_slab_batch(
                                ctxs.cast(), narms, pull_idx, arms.cast(), smap, slab_shared, b,
                                &mut *eb,
                            );
                        })?;
                    }
                }
                if run_ok && sh.bailed_all {
                    let _ = pg_try(|eb| sift_rs_unnest_pull_end(lead.cast(), eb));
                    for a in opt_slice_mut(arms, n) {
                        a.bailed = true;
                    }
                    run_ok = false;
                }
                if run_ok {
                    two_preagg_shared_flush_all(sh_raw.cast())?;
                    pg_try(|eb| sift_rs_unnest_pull_end(lead.cast(), eb))?;
                    let arm_sl = opt_slice_mut(arms, n);
                    if sh.deferred_stream {
                        let (any_cov, any_uncov) = sh
                            .cov
                            .as_ref()
                            .map_or((false, false), |c| (c.any_covered, c.any_uncovered));
                        if !any_cov && any_uncov {
                            for (&act, a) in sh.active.iter().zip(arm_sl.iter_mut()) {
                                if act && a.allow_bail {
                                    a.bailed = true;
                                }
                            }
                            run_ok = false;
                        } else {
                            for (i, a) in arm_sl.iter_mut().enumerate() {
                                if sh.arm_bailed[i] {
                                    set_arm_bailed(a);
                                } else if sh.active[i] {
                                    a.handled = true;
                                    a.needs_stream = any_uncov && sh.arm_uncovered[i];
                                }
                            }
                        }
                    } else if let Some(la) = arm_sl.get_mut(sh.lead_idx as usize) {
                        la.handled = true;
                    }
                    for (&bailed, a) in sh.arm_bailed.iter().zip(arm_sl.iter_mut()) {
                        if bailed {
                            set_arm_bailed(a);
                        }
                    }
                }
                if run_ok && !sh.deferred_stream {
                    let slab_sl = opt_slice(slab_shared, n);
                    let lead_plan = (&*lead).ps.plan;
                    for (i, a) in opt_slice_mut(arms, n).iter_mut().enumerate() {
                        if !sh.active[i] || (i as i32) == sh.lead_idx {
                            continue;
                        }
                        if sh.missed[i] {
                            let Some(u) = opt_slice(ctxs, n).get(i).map(|c| c.u) else {
                                continue;
                            };
                            let wsl = sh.whole_sets[i].slice();
                            let (ps_p, u_star, u_pipe) = {
                                let um = &mut *u;
                                um.ps.skip_gens = if wsl.is_empty() { ptr::null() } else { wsl.as_ptr() };
                                um.ps.nskip_gens = wsl.len() as c_int;
                                um.ps.plan = if !wsl.is_empty() { lead_plan } else { ptr::null() };
                                um.ps.gran_sink = Some(two_preagg_gran_set_skip);
                                um.ps.gran_flush = None;
                                um.ps.gran_arg = sh.served[i];
                                um.ps.skip_slabs = slab_sl.get(i).copied().unwrap_or(false);
                                (&raw const um.ps, um.star, um.pipe)
                            };
                            while let Some(bp) = begin_and_pull_next(u, snap, ps_p.cast())? {
                                if !a.used_fallback && !u_star.is_null() {
                                    pg_try(|eb| agg_star_open_raw(u_star, u_pipe.cast(), eb))?;
                                }
                                a.used_fallback = true;
                                pg_try(|eb| sift_rs_unnest_batch(u.cast(), bp.cast(), eb))?;
                            }
                            pg_try(|eb| sift_rs_unnest_pull_end(u.cast(), eb))?;
                        }
                        a.handled = true;
                    }
                }
                Ok(run_ok)
            })();
            let mut cl_res: Result<(), SiftError> = Ok(());
            for i in (0..n_init).rev() {
                let r = call_eb(|eb| sift_r3_rs_two_preagg_ctx_finish(ctxs.add(i).cast(), eb));
                if cl_res.is_ok() { cl_res = r; }
            }
            if let Err(e) = two_preagg_shared_reset_cache(&mut sh) && cl_res.is_ok() {
                cl_res = Err(e);
            }
            sh.caches.drain_part_derived(|p| {
                let r = pg_try(|eb| derived_list_unlock((p as *mut u8).cast(), eb));
                if cl_res.is_ok() { cl_res = r; }
            });
            let _ = call_eb(|eb| sift_r3_rs_derived_list_close_mvcc_cache(sh.mvcc_cache, eb));
            if !cohort_stored.is_null() {
                let r = pg_try(|eb| preagg_stored_close_list(cohort_stored.cast(), eb));
                if cl_res.is_ok() { cl_res = r; }
            }
            (crate::host().sift_mem_end)((&raw mut sh.part_mem).cast());
            drop(sh);
            if let Err(e) = pg_try(|eb| sift_host_pg_mcxt_delete(sh_cx, eb)) && cl_res.is_ok() {
                cl_res = Err(e);
            }
            ok = body_res?;
            cl_res
        })
    };
    if st.is_ok() {
        unsafe { finish_out(out, err, ok) }
    } else {
        st
    }
}
