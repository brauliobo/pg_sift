use super::cache::{
    TwoSharedScanState, two_preagg_ctx_needs_hybrid_month, two_preagg_prune_stored_static,
    two_preagg_shared_flush_all, two_preagg_shared_reset_cache,
};
use super::run::*;
use crate::common::{err_failed, err_status, finish_out, sift_host_pg_mcxt_delete};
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
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_current,
    sift_f2pg_two_rel_has_emb_preagg, sift_f2pg_two_rstat_inc, sift_f2pg_two_shared_flush_all_cb,
    sift_f2pg_two_shared_try_gran_cb, sift_f2pg_two_shared_try_whole_cb,
    sift_f2pg_two_stored_open_shared,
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
use sift_pg_agg_exec::abi::spec::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_f2_scope::scope::unnest::run::{sift_rs_unnest_batch, sift_rs_unnest_pull_end};
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_shared_try_gran_cb(
    arg: *mut c_void,
    o: *const CSiftF2GranOffer,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut res = false;
    let _ = {
        let _f = || {
            if arg.is_null() || o.is_null() {
                return Ok(());
            }
            unsafe {
                let sh = &mut *arg.cast::<TwoSharedScanState>();
                two_preagg_shared_reset_cache(sh, err);
                return_on_error!(err, Ok(()));
                let Some(offer) = crate::views::OfferView::from_raw(o) else {
                    return Ok(());
                };
                let part_gen = offer.read_gen();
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
                    let ci = &mut *sh.ctxs.add(i);
                    let ok = if sh.whole_sets[i].contains(part_gen) {
                        ci.gran_partial = false;
                        true
                    } else {
                        ci.gran_data_rejected = false;
                        let r = two_preagg_try_granule_rs(ci, o, &mut *err);
                        return_on_error!(err, Ok(()));
                        r
                    };
                    if ok {
                        n_ok += 1;
                        if i < 64 {
                            ok_mask |= 1u64 << i;
                        }
                        if first_ok < 0 {
                            first_ok = i as i32;
                        } else if !ctx_month_plans_equal(&*sh.ctxs.add(first_ok as usize), ci) {
                            same_cov = false;
                        }
                        any_partial |= ci.gran_partial;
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
                    cov_any_covered: !sh.cov.is_null() && (*sh.cov).any_covered,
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
                        (*sh.cov).any_uncovered = true;
                        for i in 0..sh.narms {
                            if sh.active[i] {
                                sh.arm_uncovered[i] = true;
                            }
                        }
                        true
                    }
                    SharedStepAction::RecordCovAndReturnTrue => {
                        shared_record_cov(
                            sh,
                            part_gen,
                            (*o).g,
                            step.ok_mask as u32,
                            step.first_ok,
                            err,
                        );
                        !err_failed(err)
                    }
                    SharedStepAction::RecordPartialArmCovReturnTrue => {
                        cov_add(
                            sh.cov,
                            part_gen,
                            (*o).g,
                            step.ok_mask as u32,
                            true,
                            ptr::null(),
                            &mut *err,
                        );
                        if !err_failed(err) {
                            (*sh.cov).any_covered = true;
                            (*sh.cov).any_uncovered = true;
                            for i in 0..sh.narms {
                                if sh.active[i] && ((step.ok_mask >> i) & 1) == 0 {
                                    sh.arm_uncovered[i] = true;
                                }
                            }
                            true
                        } else {
                            false
                        }
                    }
                    SharedStepAction::DisableDeferred => {
                        shared_disable_deferred(sh, any_partial) && step.new_lead_ok
                    }
                    SharedStepAction::ReturnNormal => step.new_lead_ok,
                };
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    unsafe { finish_out(out, err, res) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_shared_flush_all_cb(
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            unsafe { two_preagg_shared_flush_all(arg.cast(), err) };
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    err_status(err)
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
        let _ = {
            let _f = || {
                if arg.is_null() {
                    return Ok(());
                }
                let Some(offer) = crate::views::OfferView::from_raw(o) else {
                    return Ok(());
                };
                let Some(desc) = offer.desc() else {
                    return Ok(());
                };
                {
                    let pa = &*arg.cast::<SharedProbeArg>();
                    let sh = &mut *pa.sh;
                    let arms = pa.arms;
                    let no_emb = desc.level > 0 || !sift_f2pg_two_rel_has_emb_preagg(offer.rel());
                    for i in 0..sh.active.len() {
                        if !sh.active[i] {
                            continue;
                        }
                        let ctx = &mut *sh.ctxs.add(i);
                        probe_one(ctx, o, no_emb, &mut *err);
                        return_on_error!(err, Ok(()));
                        if (*arms.add(i)).allow_bail {
                            sh.active[i] = !ctx.permanent_no_cube;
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
                    for (i, bail) in bailed.into_iter().enumerate() {
                        (*arms.add(i)).bailed = bail;
                        if !bail && sh.lead_idx < 0 {
                            sh.lead_idx = i as i32;
                        }
                    }
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
unsafe fn begin_and_pull_next(
    u: &mut CTwoUnRun,
    snap: *mut HostSnap,
    ps: *const sift_abi::handles::PlanState,
    err: *mut SiftErrBuf,
) -> Option<*const CSiftF2ExtBatch> {
    unsafe {
        if u.pull.is_null() {
            let mut pull_p = ptr::null_mut();
            let _ = sift_r3_rs_pull_begin(u.host.cast(), snap, ps.cast(), &mut pull_p, err);
            u.pull = pull_p;
            return_on_error!(err, None);
        }
        let mut bp = ptr::null();
        let _ = sift_r3_rs_pull_next(u.pull, &mut bp, err);
        if err_failed(err) || bp.is_null() {
            None
        } else {
            Some(bp)
        }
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
    let _ = {
        let _f = || {
            if narms < 1 || arms.is_null() {
                return Ok(());
            }
            unsafe {
                let n = narms as usize;
                let caller_cx = sift_f2pg_two_mcxt_current();
                let sh_cx = sift_f2agg_mcxt_create(caller_cx, c"sift agg two shared".as_ptr(), err);
                return_on_error!(err, Ok(()));
                let runs = sift_f2pg_two_mcxt_alloc(
                    sh_cx,
                    n * size_of::<CTwoUnRun>(),
                    align_of::<CTwoUnRun>(),
                    true,
                    err,
                )
                .cast::<CTwoUnRun>();
                let ctxs = sift_f2pg_two_mcxt_alloc(
                    sh_cx,
                    n * size_of::<CTwoPreaggCtx>(),
                    align_of::<CTwoPreaggCtx>(),
                    true,
                    err,
                )
                .cast::<CTwoPreaggCtx>();
                let cache_cx =
                    sift_f2agg_mcxt_create(sh_cx, c"sift agg two shared payload".as_ptr(), err);
                let span_cx =
                    sift_f2agg_mcxt_create(sh_cx, c"sift agg two shared spans".as_ptr(), err);
                if err_failed(err) {
                    let mut cl_eb = SiftErrBuf::uninit_header();
                    let _ = sift_host_pg_mcxt_delete(sh_cx, cl_eb.as_mut_ptr());
                    return Ok(());
                }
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
                let _ = (crate::host().sift_rs_r3_mem_init)(
                    (&raw mut part_mem).cast(),
                    c"sift agg two shared parts".as_ptr(),
                    sh_cx,
                    true,
                    SIFT_BUDGET_HASH_MEM,
                    1,
                    1,
                    err,
                );
                if err_failed(err) {
                    let mut cl_eb = SiftErrBuf::uninit_header();
                    let _ = sift_host_pg_mcxt_delete(sh_cx, cl_eb.as_mut_ptr());
                    return Ok(());
                }
                let mut allow_bail_all = true;
                let mut served = Vec::with_capacity(n);
                for i in 0..n {
                    allow_bail_all &= (*arms.add(i)).allow_bail;
                    served.push(two_preagg_gran_set_new(sh_cx));
                }
                let mut sh = Box::new(TwoSharedScanState {
                    ctxs,
                    narms: n,
                    lead_idx: -1,
                    active: vec![false; n],
                    missed: vec![false; n],
                    arm_bailed: vec![false; n],
                    arm_uncovered: vec![false; n],
                    served,
                    cov: (*arms).cov.cast(),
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
                let cohort_stored: *mut c_void;
                let mut run_ok = true;
                let _body_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ptr::null_mut());
                'body: {
                    let mut vetos: Vec<*const c_void> = Vec::with_capacity(n);
                    for i in 0..n {
                        vetos.push(
                            ((*(*arms.add(i)).inner_spec.cast::<CSiftAggSpec>()).derived_list_veto
                                as *const u8)
                                .cast(),
                        );
                    }
                    let a0_ispec = &*(*arms).inner_spec.cast::<CSiftAggSpec>();
                    let gleaf = if a0_ispec.ext.is_null() {
                        -1
                    } else {
                        (*a0_ispec.ext).elem.group_leaf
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
                            a0_ispec.fact_quals,
                            gleaf,
                            vetos.as_ptr(),
                            narms,
                            err,
                        )
                    };
                    if err_failed(err) {
                        run_ok = false;
                        break 'body;
                    }
                    let sh_raw = (&mut *sh as *mut TwoSharedScanState).cast();
                    for i in 0..n {
                        let a = &mut *arms.add(i);
                        let ext = if !a.plan.is_null()
                            && (*a.plan.cast::<CSiftTwoExtPlan>()).magic == TWO_EXT_MAGIC
                        {
                            a.plan.cast::<CSiftTwoExtPlan>()
                        } else {
                            ptr::null()
                        };
                        a.used_fallback = false;
                        a.has_l0_overlay = false;
                        a.needs_stream = false;
                        a.handled = false;
                        a.bailed = false;
                        let mut init_ok = false;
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
                            err,
                        );
                        if err_failed(err) || !init_ok {
                            run_ok = false;
                            break 'body;
                        }
                        (*ctxs.add(i)).allow_partial_month = false;
                        n_init = i + 1;
                    }
                    let mut any_viable = false;
                    let mut needs_hybrid = false;
                    for i in 0..n {
                        let a = &mut *arms.add(i);
                        let ci = &mut *ctxs.add(i);
                        ci.allow_partial_month = a.allow_partial;
                        if !two_preagg_prune_stored_static(ci, index.cast()) && a.allow_bail {
                            a.bailed = true;
                        } else {
                            any_viable = true;
                        }
                    }
                    if !any_viable {
                        run_ok = false;
                    } else if !sh.cov.is_null() {
                        for i in 0..n {
                            if !(*arms.add(i)).bailed
                                && two_preagg_ctx_needs_hybrid_month(&*ctxs.add(i))
                            {
                                needs_hybrid = true;
                                break;
                            }
                        }
                        sh.deferred_stream = needs_hybrid || n > 1;
                    }
                    for i in 0..n {
                        (*ctxs.add(i)).allow_partial_month =
                            needs_hybrid && (*arms.add(i)).allow_partial;
                    }
                    if run_ok && n == 1 && !sh.deferred_stream {
                        (*ctxs).shared = ptr::null_mut();
                        let a0 = &mut *arms;
                        run_ok = two_preagg_pull(&mut *ctxs, snap, &mut a0.used_fallback, err);
                        if err_failed(err) {
                            break 'body;
                        }
                        if run_ok {
                            a0.handled = true;
                        } else {
                            a0.bailed = true;
                        }
                    } else if run_ok {
                        sh.lead_idx = -1;
                        let mut any_bail = false;
                        for i in 0..n {
                            sh.active[i] = !(*arms.add(i)).bailed;
                            if sh.active[i] {
                                if sh.lead_idx < 0 {
                                    sh.lead_idx = i as i32;
                                }
                                any_bail |= (*arms.add(i)).allow_bail;
                            }
                        }
                        if any_bail && sh.lead_idx >= 0 {
                            let lead0 = &*(*ctxs).u;
                            let mut pa = SharedProbeArg { sh: &mut *sh, arms };
                            sift_r3_rs_preagg_probe_first_granule(
                                lead0.vet_heap.cast(),
                                lead0.host,
                                snap,
                                sift_rs_two_shared_probe_cb,
                                (&raw mut pa).cast(),
                                err,
                            );
                            if err_failed(err) {
                                break 'body;
                            }
                        }
                        if sh.lead_idx < 0 {
                            run_ok = false;
                            break 'body;
                        }
                        let mut lead = (*ctxs.add(sh.lead_idx as usize)).u;
                        let smap = sift_f2pg_two_mcxt_alloc(
                            sh_cx,
                            n * size_of::<CTwoSlabArmMap>(),
                            0,
                            true,
                            err,
                        )
                        .cast::<CTwoSlabArmMap>();
                        let slab_shared =
                            sift_f2pg_two_mcxt_alloc(sh_cx, n, 0, true, err).cast::<bool>();
                        if err_failed(err) {
                            break 'body;
                        }
                        let mut active_stored: *mut sift_abi::PgList = ptr::null_mut();
                        for i in 0..n {
                            if sh.active[i] {
                                let ci = &mut *ctxs.add(i);
                                ci.progress = CTwoPullProgress {
                                    grans0: (*(*ci.u).stats).grans_preagg,
                                    used_fallback: false,
                                    gran_bailed: false,
                                    _pad: [0; 6],
                                };
                                let mut sbuf = [ptr::null_mut::<u8>(); 64];
                                let ns = sift_f2pg_two_list_copy(
                                    ci.stored,
                                    false,
                                    sbuf.as_mut_ptr().cast(),
                                    64,
                                );
                                for &s in &sbuf[..ns.min(64).max(0) as usize] {
                                    active_stored = sift_f2pg_two_list_lappend(
                                        ptr::null_mut(),
                                        active_stored,
                                        s.cast(),
                                        true,
                                        err,
                                    );
                                    if err_failed(err) {
                                        break 'body;
                                    }
                                }
                            }
                        }
                        if !active_stored.is_null()
                            && ((*lead).star.is_null()
                                || (!(*ctxs.add(sh.lead_idx as usize)).ext.is_null()
                                    && (*(*ctxs.add(sh.lead_idx as usize)).ext).dead_left_dim < 0))
                        {
                            let mut plan = ptr::null();
                            sift_r3_rs_preagg_cover_parts(
                                (*lead).vet_heap.cast(),
                                (*lead).host,
                                snap,
                                (*lead).ps.router,
                                active_stored,
                                &mut (*lead).ps.skip_gens,
                                &mut (*lead).ps.nskip_gens,
                                (sift_f2pg_two_shared_try_whole_cb as *const u8).cast(),
                                sh_raw,
                                &mut plan,
                                err,
                            );
                            (*lead).ps.plan = plan;
                            if err_failed(err) {
                                break 'body;
                            }
                        }
                        if sh.bailed_all {
                            for i in 0..n {
                                (*arms.add(i)).bailed = true;
                            }
                            run_ok = false;
                            break 'body;
                        }
                        let pull_idx = sh.lead_idx;
                        lead = (*ctxs.add(pull_idx as usize)).u;
                        (*lead).ps.gran_sink = Some(sift_f2pg_two_shared_try_gran_cb);
                        (*lead).ps.gran_flush = Some(sift_f2pg_two_shared_flush_all_cb);
                        (*lead).ps.gran_arg = sh_raw;
                        (*lead).ps.gran_bail = if !sh.cov.is_null() && sh.allow_bail_all {
                            &raw mut sh.bailed_all
                        } else {
                            ptr::null_mut()
                        };
                        let mut lead_ps = (*lead).ps;
                        two_preagg_prepare_slab_fanout(
                            ctxs.cast(),
                            sh.active.as_ptr(),
                            narms,
                            pull_idx,
                            sh_cx,
                            (&raw mut lead_ps).cast(),
                            smap,
                            slab_shared,
                        );
                        sift_f2pg_two_rstat_inc(15, 1);
                        while let Some(bp) = begin_and_pull_next(
                            &mut *(lead),
                            snap,
                            (&raw const lead_ps).cast(),
                            err,
                        ) {
                            let b = &*bp;
                            if sh.lead_idx != pull_idx && !sh.cov.is_null() {
                                sh.deferred_stream = true;
                                (*sh.cov).any_uncovered = true;
                                for i in 0..n {
                                    if sh.active[i] {
                                        sh.arm_uncovered[i] = true;
                                    }
                                }
                                continue;
                            }
                            two_preagg_batch_flush_rs(&mut *ctxs.add(sh.lead_idx as usize), err);
                            if err_failed(err) {
                                break 'body;
                            }
                            if shared_can_bail(
                                ctxs,
                                &sh.active,
                                arms,
                                sh.lead_idx as usize,
                                !b.part.is_null() && !sh.cov.is_null() && sh.allow_bail_all,
                            ) {
                                let _ = sift_rs_unnest_pull_end(lead.cast(), err);
                                for i in 0..n {
                                    if sh.active[i] && (*arms.add(i)).allow_bail {
                                        (*arms.add(i)).bailed = true;
                                    }
                                }
                                run_ok = false;
                                break;
                            }
                            let pa = &mut *arms.add(pull_idx as usize);
                            if !pa.used_fallback && !pa.has_l0_overlay && !(*lead).star.is_null() {
                                let _ = sift_pg_f2_storage::storage::leaf::custom_scan::agg_star_open_raw(
                                    (*lead).star,
                                    (*lead).pipe.cast(),
                                    err,
                                );
                                if err_failed(err) {
                                    break 'body;
                                }
                            }
                            if b.part.is_null() {
                                pa.has_l0_overlay = true;
                            } else {
                                (*ctxs.add(pull_idx as usize)).progress.used_fallback = true;
                                pa.used_fallback = true;
                            }
                            let _ = sift_rs_unnest_batch(lead.cast(), bp.cast(), err);
                            if err_failed(err) {
                                break 'body;
                            }
                            if b.part.is_null() {
                                sift_r3_rs_two_fanout_slab_batch(
                                    ctxs.cast(),
                                    narms,
                                    pull_idx,
                                    arms.cast(),
                                    smap,
                                    slab_shared,
                                    b,
                                    &mut *err,
                                );
                                if err_failed(err) {
                                    break 'body;
                                }
                            }
                        }
                        if err_failed(err) {
                            break 'body;
                        }
                        if run_ok && sh.bailed_all {
                            let _ = sift_rs_unnest_pull_end(lead.cast(), err);
                            for i in 0..n {
                                (*arms.add(i)).bailed = true;
                            }
                            run_ok = false;
                        }
                        if run_ok {
                            two_preagg_shared_flush_all(sh_raw.cast(), err);
                            if err_failed(err) {
                                break 'body;
                            }
                            let _ = sift_rs_unnest_pull_end(lead.cast(), err);
                            if err_failed(err) {
                                break 'body;
                            }
                            if sh.deferred_stream {
                                if !(*sh.cov).any_covered && (*sh.cov).any_uncovered {
                                    for i in 0..n {
                                        if sh.active[i] && (*arms.add(i)).allow_bail {
                                            (*arms.add(i)).bailed = true;
                                        }
                                    }
                                    run_ok = false;
                                } else {
                                    for i in 0..n {
                                        let a = &mut *arms.add(i);
                                        if sh.arm_bailed[i] {
                                            a.bailed = true;
                                            a.handled = false;
                                            a.needs_stream = false;
                                        } else if sh.active[i] {
                                            a.handled = true;
                                            a.needs_stream =
                                                (*sh.cov).any_uncovered && sh.arm_uncovered[i];
                                        }
                                    }
                                }
                            } else {
                                (*arms.add(sh.lead_idx as usize)).handled = true;
                            }
                            for i in 0..n {
                                if sh.arm_bailed[i] {
                                    let a = &mut *arms.add(i);
                                    a.bailed = true;
                                    a.handled = false;
                                    a.needs_stream = false;
                                }
                            }
                        }
                        if run_ok && !sh.deferred_stream {
                            for i in 0..n {
                                if !sh.active[i] || (i as i32) == sh.lead_idx {
                                    continue;
                                }
                                if sh.missed[i] {
                                    let u = (*ctxs.add(i)).u;
                                    let wsl = sh.whole_sets[i].slice();
                                    (*u).ps.skip_gens = if wsl.is_empty() {
                                        ptr::null()
                                    } else {
                                        wsl.as_ptr()
                                    };
                                    (*u).ps.nskip_gens = wsl.len() as c_int;
                                    (*u).ps.plan = if !wsl.is_empty() {
                                        (*lead).ps.plan
                                    } else {
                                        ptr::null()
                                    };
                                    (*u).ps.gran_sink = Some(two_preagg_gran_set_skip);
                                    (*u).ps.gran_flush = None;
                                    (*u).ps.gran_arg = sh.served[i];
                                    (*u).ps.skip_slabs = *slab_shared.add(i);
                                    while let Some(bp) = begin_and_pull_next(
                                        &mut *(u),
                                        snap,
                                        (&raw const (*u).ps).cast(),
                                        err,
                                    ) {
                                        let a = &mut *arms.add(i);
                                        if !a.used_fallback && !(*u).star.is_null() {
                                            let _ = sift_pg_f2_storage::storage::leaf::custom_scan::agg_star_open_raw(
                                                (*u).star,
                                                (*u).pipe.cast(),
                                                err,
                                            );
                                            if err_failed(err) {
                                                break 'body;
                                            }
                                        }
                                        a.used_fallback = true;
                                        let _ = sift_rs_unnest_batch(u.cast(), bp.cast(), err);
                                        if err_failed(err) {
                                            break 'body;
                                        }
                                    }
                                    let _ = sift_rs_unnest_pull_end(u.cast(), err);
                                    if err_failed(err) {
                                        break 'body;
                                    }
                                }
                                (*arms.add(i)).handled = true;
                            }
                        }
                    }
                }
                drop(_body_mcxt);
                let mut cl_eb = SiftErrBuf::uninit_header();
                let cl_err = if err_failed(err) {
                    cl_eb.as_mut_ptr()
                } else {
                    err
                };
                for i in (0..n_init).rev() {
                    sift_r3_rs_two_preagg_ctx_finish(ctxs.add(i).cast(), cl_err);
                }
                two_preagg_shared_reset_cache(&mut sh, cl_err);
                sh.caches.drain_part_derived(|p| {
                    let _ = sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_unlock(
                        (p as *mut u8).cast(),
                        cl_err,
                    );
                });
                let _ = sift_r3_rs_derived_list_close_mvcc_cache(sh.mvcc_cache, cl_err);
                if !cohort_stored.is_null() {
                    let _ =
                        sift_pg_f2_storage::storage::leaf::custom_scan::preagg_stored_close_list(
                            cohort_stored.cast(),
                            cl_err,
                        );
                }
                (crate::host().sift_mem_end)((&raw mut sh.part_mem).cast());
                drop(sh);
                let _ = sift_host_pg_mcxt_delete(sh_cx, cl_err);
                ok = run_ok && !err_failed(err);
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    unsafe { finish_out(out, err, ok) }
}
