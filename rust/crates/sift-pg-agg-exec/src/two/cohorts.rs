use crate::abi::bridges::{CSiftTwoGranCov, sift_rs_two_remap_cov_masks};
use crate::abi::pg_leaves::u64_p;
use crate::abi::pg_leaves::{c_try, list_len, list_nth_ptr, mcxt_alloc0};
use crate::abi::pg_sys::lappend;
use crate::abi::spec::CSiftAggScanStats;
use crate::abi::state::agg_state_tail;
use crate::common::{pg_alloc_in, pg_bms_add, pg_list_free, pg_run_void};
use crate::pg::externs::bms_is_member;
use crate::two::abi::state_tail;
use crate::two::cohort::{sift_rs_two_cohort_fold_action, sift_rs_two_cohort_plan_stream};
use crate::two::plan_bridges::{sift_rs_two_cohort_xdims_match, sift_rs_two_guard_blocks_dim};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::handles::SiftTwoCoverage;
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::opt_slice;
/// C-ABI mirror of `SiftTwoCoverage` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTwoCoverage {
    pub cx: *mut sift_abi::HostMemCtx,
    pub date_leaf: c_int,
    pub any_covered: bool,
    pub any_uncovered: bool,
    pub all_arms_mask: u32,
    pub partial_arms: bool,
    pub entries: *mut CSiftTwoGranCov,
    pub nentries: c_int,
    pub cap: c_int,
    pub ht: *mut u32,
    pub hmask: u32,
}
/// C-ABI mirror of `SiftTwoSharedArm` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftTwoSharedArm {
    pub outer_spec: *const c_void,
    pub outer_group: *mut c_void,
    pub plan: *const c_void,
    pub inner_spec: *const c_void,
    pub inner_group: *mut c_void,
    pub stats: *mut CSiftAggScanStats,
    pub star: *mut c_void,
    pub cov: *mut CSiftTwoCoverage,
    pub allow_bail: bool,
    pub allow_partial: bool,
    pub bailed: bool,
    pub used_fallback: bool,
    pub has_l0_overlay: bool,
    pub needs_stream: bool,
    pub handled: bool,
}
unsafe extern "C" {
    fn sift_cohort_bind(
        st: *const sift_abi::handles::TwoState,
        arm: c_int,
        hash: *mut sift_abi::handles::TwoHash,
        plan: *mut sift_abi::handles::SiftTwoExtPlan,
    );
    fn sift_cohort_plan(
        plans: *const sift_abi::handles::SiftTwoExtPlan,
        arm: c_int,
    ) -> *const sift_abi::handles::SiftTwoExtPlan;
    fn sift_cohort_dead_dim(
        plan: *const sift_abi::handles::SiftTwoExtPlan,
        lookup: *mut bool,
    ) -> c_int;
    fn sift_cohort_skip(state: *const sift_abi::handles::SiftAggState, dim: c_int) -> bool;
    fn sift_cohort_distinct(
        lead: *const sift_abi::handles::SiftAggState,
        state: *const sift_abi::handles::SiftAggState,
        plan: *const sift_abi::handles::SiftTwoExtPlan,
    ) -> bool;
    fn sift_cohort_append(
        st: *mut sift_abi::PgCustomScanState,
        arm: c_int,
        arms: *mut *mut sift_abi::PgList,
        ids: *mut *mut sift_abi::PgList,
    ) -> bool;
    fn sift_cohort_prepare(
        req: *mut CohortPrepReq,
        inner: *mut *mut sift_abi::HostMemCtx,
        grans: *mut u64,
    ) -> *mut sift_abi::handles::TwoFold;
    fn sift_cohort_stream(
        st: *mut sift_abi::PgCustomScanState,
        arms: *mut sift_abi::PgList,
        ids: *mut sift_abi::PgList,
        hash: *mut sift_abi::handles::TwoHash,
        fold: *mut sift_abi::handles::TwoFold,
        cov: *const SiftTwoCoverage,
    ) -> *mut sift_abi::handles::TwoFold;
}
unsafe fn commit_arm_fold(
    st: *mut sift_abi::PgCustomScanState,
    afold: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let tail = state_tail(st);
        let cells = crate::two::fold::sift_two_fold_cells(afold.cast());
        let g = c_try(|| crate::abi::entry::sift_two_fold_finish(afold.cast()))?;
        tail.cells += cells;
        *tail.arm_groups.add(tail.n_arm_groups as usize) = g;
        tail.n_arm_groups += 1;
        Ok(())
    }
}
unsafe fn run_multi(
    ist: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    arms: *mut c_void,
    count: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(ist);
        let s0 = &*st.sources;
        let mut nk = s0.nkeys;
        let ks = if !st.star.is_null() && !s0.index.is_null() {
            let in_max = (*(*s0.ops).zone).in_keys_max;
            c_try(|| {
                crate::host::sift_agg_star_scan_keys(
                    st.star.cast(),
                    s0.index.cast(),
                    s0.keys.cast(),
                    0,
                    in_max,
                    (&raw mut nk).cast(),
                )
            })?
        } else {
            s0.keys.cast()
        };
        let mut es_info = [0u64; 2];
        let _ = crate::abi::pg_leaves::fast_estate(
            u64_p(crate::abi::pg_leaves::p_u64(estate)),
            u64_p(crate::abi::pg_leaves::p_u64(es_info.as_mut_ptr())),
        );
        let f: unsafe extern "C" fn(
            *mut c_void,
            c_int,
            *mut sift_abi::HostRel,
            *mut sift_abi::HostRel,
            *mut c_void,
            c_int,
            *mut c_void,
            *const c_void,
        ) -> bool = crate::abi::pg_leaves::fn_ptr((*(*s0.ops).jsonb).unnest_two_level_multi.cast());
        c_try(|| {
            f(
                arms,
                count,
                s0.heap,
                s0.index,
                ks.cast(),
                nk,
                crate::abi::pg_leaves::u64_p(es_info[0]),
                s0.router.cast(),
            )
        })
    }
}
fn finish_arm(r: &mut CohortFinReq, stream: bool) -> Result<(u64, i64), SiftError> {
    let mut counts = (0, 0);
    unsafe {
        let st_a = agg_state_tail(r.ist_a);
        let sarm = &*r
            .sarms
            .cast::<crate::two::cohorts::CSiftTwoSharedArm>()
            .add(r.idx as usize);
        if r.handled {
            let dg = st_a.stats.grans_preagg.wrapping_sub(r.grans0);
            let sp_used = i32::from(st_a.stats.derived_preagg_used);
            counts = (dg, i64::from(sp_used));
            if stream && r.needs_stream {
                let arm = list_nth_ptr(r.cohort_arms.cast(), r.idx);
                let id = crate::abi::pg_leaves::list_nth_i32(r.cohort_ids, r.idx);
                r.stream_arms = c_try(|| lappend(r.stream_arms.cast(), arm.cast()))?.cast();
                r.stream_ids =
                    c_try(|| crate::abi::pg_sys::lappend_int(r.stream_ids.cast(), id))?.cast();
            } else {
                if r.has_l0 || (!stream && r.used_fallback) {
                    c_try(|| {
                        crate::two::exec::sift_two_drain_inner_group(
                            r.st,
                            r.sub_a,
                            r.css_a,
                            sarm.inner_group,
                            r.hash.cast(),
                            r.afold.cast(),
                        );
                    })?;
                }
                c_try(|| {
                    crate::host::sift_agg_fuse_detach(&raw mut st_a.arm);
                })?;
                if !stream {
                    let tail = state_tail(r.st);
                    tail.preagg_grans += dg;
                    tail.stored_preagg_arms += sp_used;
                    if r.disj {
                        commit_arm_fold(r.st, r.afold)?;
                    }
                }
            }
        } else if !stream && r.disj {
            let fg = crate::two::fold::sift_two_fold_group(r.afold.cast());
            c_try(|| crate::host::sift_agg_group_free(fg.cast()))?;
        }
        c_try(|| {
            crate::two::exec::sift_two_note_inner_group(r.st, sarm.inner_group);
            crate::host::sift_agg_group_free(sarm.inner_group.cast());
            MemoryContextDelete(r.icx.cast());
        })?;
    }
    Ok(counts)
}
pub unsafe extern "C" fn sift_two_bind_plan_hash(
    st: *const sift_abi::handles::TwoState,
    a_idx: c_int,
    hash: *mut sift_abi::handles::TwoHash,
    plan: *mut sift_abi::handles::SiftTwoExtPlan,
) {
    if hash.is_null() {
        return;
    }
    unsafe { sift_cohort_bind(st, a_idx, hash, plan.cast()) };
}
unsafe fn arm_star_open_inner(
    ist: *mut c_void,
    plan: *const sift_abi::handles::Plan,
) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(ist);
        if st.star.is_null() {
            return Ok(true);
        }
        if st.star_preopened {
            return Ok(false);
        }
        let mut lookup_valid = false;
        let dead_left = sift_cohort_dead_dim(plan.cast(), &mut lookup_valid);
        let guard_blocks = sift_rs_two_guard_blocks_dim((*st.spec).ext, dead_left);
        let skip_unsafe = dead_left >= 0
            && !guard_blocks
            && !lookup_valid
            && c_try(|| sift_cohort_skip(ist.cast(), dead_left))?;
        let eff_d = sift_agg_two::cohort_exec::cohort_effective_dead_dim(
            dead_left,
            guard_blocks,
            lookup_valid,
            skip_unsafe,
        );
        if c_try(|| crate::host::sift_agg_star_open_deferred(st.star, st.nsources as u32, eff_d))?
            == 2
        {
            st.star_preopened = true;
            let one = c_try(|| crate::host::sift_agg_star_one_pass(st.star.cast()))?;
            if one {
                let f: unsafe extern "C" fn(*const c_void, *const c_void) -> bool =
                    crate::abi::pg_leaves::fn_ptr(
                        (*(*(*st.sources).ops).jsonb).two_lookup_distinct_ok.cast(),
                    );
                if c_try(|| f(st.star, plan.cast()))? {
                    let mut info = [0u64; 9];
                    let _ = crate::abi::pg_leaves::fast_scan(
                        u64_p(crate::abi::pg_leaves::p_u64(ist)),
                        u64_p(crate::abi::pg_leaves::p_u64(info.as_mut_ptr())),
                    );
                    c_try(|| {
                        crate::host::sift_agg_scope_route_bind_star(
                            st.spec.cast(),
                            st.sources.cast(),
                            st.nsources,
                            st.star.cast(),
                            crate::abi::pg_leaves::u64_p(info[6]),
                            crate::abi::pg_leaves::u64_p(info[5]),
                        );
                    })?;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
pub unsafe extern "C" fn sift_two_arm_star_open(
    ist: *mut sift_abi::handles::SiftAggState,
    plan: *const sift_abi::handles::SiftTwoExtPlan,
) -> bool {
    let mut ok = false;
    pg_run_void(|| unsafe {
        ok = arm_star_open_inner(ist.cast(), plan.cast())?;
        Ok(())
    });
    ok
}
unsafe fn arm_star_close_inner(ist: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(ist);
        if !st.star.is_null() {
            st.star_preopened = false;
            c_try(|| crate::host::sift_agg_star_close(st.star))?;
        }
    }
    Ok(())
}
pub unsafe fn sift_two_arm_star_close(ist: *mut c_void) {
    pg_run_void(|| unsafe { arm_star_close_inner(ist) });
}
unsafe fn cohort_star_shareable(lead: *mut c_void, cand: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        let a = agg_state_tail(lead);
        let b = agg_state_tail(cand);
        let x = (*a.spec).ext;
        let y = (*b.spec).ext;
        if x.is_null() || y.is_null() {
            return Ok(false);
        }
        let route = |p: *const crate::shared::plan::scope_route_cache::CSiftAggScopeRoute| {
            p.as_ref()
                .map_or((false, false, -1), |r| (true, !r.keys.is_null(), r.dim))
        };
        let (ar, ak, ad) = route((*a.spec).route.cast());
        let (br, bk, bd) = route((*b.spec).route.cast());
        Ok(sift_agg_two::cohort_exec::cohort_star_route_shareable(
            sift_agg_two::cohort_exec::CohortStarRouteShareableArgs {
                lead_has_star: !a.star.is_null(),
                cand_has_star: !b.star.is_null(),
                lead_ndims: (*x).ndims,
                cand_ndims: (*y).ndims,
                lead_has_route: ar,
                lead_route_has_keys: ak,
                lead_route_dim: ad,
                cand_has_route: br,
                cand_route_has_keys: bk,
                cand_route_dim: bd,
            },
        ) && sift_rs_two_cohort_xdims_match(x, y))
    }
}
fn set_fallback_reason(st: *mut sift_abi::PgCustomScanState, reason: &'static core::ffi::CStr) {
    let tail = unsafe { state_tail(st) };
    if tail.fallback_reason.is_null() {
        tail.fallback_reason = reason.as_ptr().cast_mut();
    }
}
fn bms_add(
    bms: *mut sift_abi::PgBitmapset,
    member: c_int,
) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    pg_bms_add(bms, member)
}
fn list_free_ptr(list: *mut sift_abi::PgList) -> Result<(), SiftError> {
    pg_list_free(list.cast())
}
struct MakeFinReqArgs<'a0> {
    ctx: &'a0 CohortCtx,
    sarms: *mut c_void,
    arm: c_int,
    idx: usize,
    afold: *mut c_void,
    icx: *mut c_void,
    grans0: u64,
    handled: bool,
    has_l0: bool,
    used_fallback: bool,
}
unsafe fn make_fin_req(
    MakeFinReqArgs {
        ctx,
        sarms,
        arm,
        idx,
        afold,
        icx,
        grans0,
        handled,
        has_l0,
        used_fallback,
    }: MakeFinReqArgs<'_>,
) -> CohortFinReq {
    unsafe {
        CohortFinReq {
            st: ctx.st,
            sarms,
            sub_a: (*ctx.subs.add(arm as usize)).cast(),
            css_a: (*ctx.csss.add(arm as usize)).cast(),
            ist_a: *ctx.ists.add(arm as usize),
            hash: ctx.hash,
            afold,
            icx: icx.cast(),
            cohort_arms: ptr::null_mut(),
            cohort_ids: ptr::null_mut(),
            stream_arms: ptr::null_mut(),
            stream_ids: ptr::null_mut(),
            idx: idx as c_int,
            grans0,
            handled,
            needs_stream: false,
            has_l0,
            used_fallback,
            disj: false,
        }
    }
}
struct CohortCtx {
    st: *mut sift_abi::PgCustomScanState,
    estate: *mut sift_abi::PgExecutorState,
    subs: *mut *mut c_void,
    csss: *mut *mut c_void,
    ists: *mut *mut c_void,
    plans: *mut c_void,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    hash: *mut c_void,
}
unsafe fn run_cohorts_inner(
    ctx: &CohortCtx,
    order: &[c_int],
    narms: c_int,
    eligible: *const sift_abi::PgBitmapset,
    fold: &mut *mut c_void,
    shared_done: &mut *mut sift_abi::PgBitmapset,
    shared_bailed: &mut *mut sift_abi::PgBitmapset,
) -> Result<(), SiftError> {
    unsafe {
        let narms_u = narms.max(0) as usize;
        let mut cohort_of = vec![-1i32; narms_u];
        let mut cohort_sz = vec![0i32; narms_u];
        let ncohorts = c_try(|| {
            crate::two::join_plan::sift_two_partition_cohorts(
                crate::two::join_plan::SiftTwoPartitionCohortsArgs {
                    order: order.as_ptr(),
                    nord: order.len() as c_int,
                    narms,
                    eligible,
                    csss: ctx.csss.cast(),
                    ists: ctx.ists,
                    has_pair: ctx.has_pair,
                    pair_a0: ctx.pair_a0,
                    pair_a1: ctx.pair_a1,
                    cohort_of: cohort_of.as_mut_ptr(),
                    cohort_sz: cohort_sz.as_mut_ptr(),
                },
            )
        })?
        .max(0) as usize;
        let min_sz = if narms > 1 { 2 } else { 1 };
        for c in 0..ncohorts {
            if cohort_sz[c] < min_sz {
                continue;
            }
            let mut cohort = Vec::with_capacity(cohort_sz[c] as usize);
            for &oi_arm in order {
                if oi_arm >= 0
                    && (oi_arm as usize) < narms_u
                    && cohort_of[oi_arm as usize] == c as c_int
                {
                    cohort.push(oi_arm);
                }
            }
            let ncohort = cohort.len();
            if ncohort == 0 {
                continue;
            }
            let ist0 = *ctx.ists.add(cohort[0] as usize);
            if ncohort == 1 {
                let st = agg_state_tail(ist0);
                if !(*st.spec).route.is_null()
                    && !(*(*(*st.sources).ops).jsonb).two_scope_level.is_null()
                {
                    continue;
                }
            }
            run_one_cohort(ctx, &cohort, fold, shared_done, shared_bailed)?;
        }
        Ok(())
    }
}
unsafe fn run_one_cohort(
    ctx: &CohortCtx,
    cohort: &[c_int],
    fold: &mut *mut c_void,
    shared_done: &mut *mut sift_abi::PgBitmapset,
    shared_bailed: &mut *mut sift_abi::PgBitmapset,
) -> Result<(), SiftError> {
    unsafe {
        let ncohort = cohort.len();
        let fold_was_null = (*fold).is_null();
        let ist0 = *ctx.ists.add(cohort[0] as usize);
        let mut share_star = !agg_state_tail(ist0).star.is_null();
        for &arm in &cohort[1..] {
            if !share_star {
                break;
            }
            let cand = *ctx.ists.add(arm as usize);
            share_star = cohort_star_shareable(ist0, cand)?;
        }
        let mut n_opened = 0usize;
        let mut stars_ok = true;
        if share_star {
            n_opened = 1;
            stars_ok =
                arm_star_open_inner(ist0, sift_cohort_plan(ctx.plans.cast(), cohort[0]).cast())?;
            for &arm in &cohort[1..] {
                if !stars_ok {
                    break;
                }
                let ist_i = *ctx.ists.add(arm as usize);
                stars_ok = c_try(|| {
                    sift_cohort_distinct(
                        ist0.cast(),
                        ist_i.cast(),
                        sift_cohort_plan(ctx.plans.cast(), arm),
                    )
                })?;
            }
        } else {
            for (i, &arm) in cohort.iter().enumerate() {
                let ist_a = *ctx.ists.add(arm as usize);
                n_opened = i + 1;
                let opened =
                    arm_star_open_inner(ist_a, sift_cohort_plan(ctx.plans.cast(), arm).cast())?;
                if !opened {
                    stars_ok = false;
                    break;
                }
                if i > 0 {
                    let equal = c_try(|| {
                        crate::host::sift_agg_scope_routers_equal(
                            agg_state_tail(ist0).sources.cast(),
                            agg_state_tail(ist_a).sources.cast(),
                        )
                    })?;
                    if !equal {
                        stars_ok = false;
                        break;
                    }
                }
            }
        }
        if !stars_ok {
            set_fallback_reason(ctx.st, c"cohort star open or scope router mismatch");
            for &arm in cohort[..n_opened].iter().rev() {
                let ist_a = *ctx.ists.add(arm as usize);
                {
                    let st = agg_state_tail(ist_a);
                    c_try(|| {
                        crate::host::sift_agg_scope_route_clear_star(
                            st.spec.cast(),
                            st.sources.cast(),
                            st.nsources,
                        );
                        if !st.star_preopened && !st.star.is_null() {
                            st.star_preopened = false;
                            crate::host::sift_agg_star_close(st.star);
                        }
                    })?;
                }
                *shared_bailed = bms_add(*shared_bailed, arm)?;
            }
            return Ok(());
        }
        let mut cohort_stream_ok = false;
        let mut cohort_arms = ptr::null_mut();
        let mut cohort_ids = ptr::null_mut();
        let mut cov = ptr::null_mut();
        if fold_was_null {
            let mut can = true;
            for &arm in cohort {
                if !can {
                    break;
                }
                can = c_try(|| sift_cohort_append(ctx.st, arm, &mut cohort_arms, &mut cohort_ids))?;
            }
            if can && list_len(cohort_arms) == ncohort as c_int {
                cohort_stream_ok = true;
                let tail = state_tail(ctx.st);
                cov = mcxt_alloc0(tail.gcx, size_of::<CSiftTwoCoverage>())?;
                let coverage = &mut *cov.cast::<CSiftTwoCoverage>();
                coverage.cx = tail.gcx.cast();
                coverage.date_leaf = -1;
            }
            if !cohort_stream_ok {
                list_free_ptr(cohort_arms.cast())?;
                list_free_ptr(cohort_ids.cast())?;
                cohort_arms = ptr::null_mut();
                cohort_ids = ptr::null_mut();
            }
        }
        let sarms = pg_alloc_in::<CSiftTwoSharedArm>(ptr::null_mut(), ncohort, 0, true)?;
        let sarms_void = sarms.cast();
        let mut afolds = vec![ptr::null_mut(); ncohort];
        let mut icxs = vec![ptr::null_mut::<u8>(); ncohort];
        let mut grans0 = vec![0u64; ncohort];
        let mut any_stored = false;
        for (i, &arm) in cohort.iter().enumerate() {
            let (ist_a, css_a) = (*ctx.ists.add(arm as usize), *ctx.csss.add(arm as usize));
            let tail = state_tail(ctx.st);
            let disj = !cohort_stream_ok && bms_is_member(arm, tail.disjoint_arms);
            any_stored |= bms_is_member(arm, tail.stored_arms.cast());
            let mut req = CohortPrepReq {
                st: ctx.st,
                sarms: sarms_void,
                fold: *fold,
                hash: ctx.hash,
                cov: cov.cast(),
                plans: ctx.plans,
                ist0,
                ist_a,
                css_a: css_a.cast(),
                arm,
                idx: i as c_int,
                pair_a0: ctx.pair_a0,
                pair_a1: ctx.pair_a1,
                disj,
                cohort_stream_ok,
                has_pair: ctx.has_pair,
                share_star,
                fold_was_null,
            };
            afolds[i] =
                c_try(|| sift_cohort_prepare(&mut req, (&raw mut icxs[i]).cast(), &mut grans0[i]))?
                    .cast();
            *fold = req.fold;
        }
        let mut ok_multi = false;
        if !any_stored {
            set_fallback_reason(ctx.st, c"no stored preaggregate arm in cohort");
            for i in 0..ncohort {
                (*sarms.add(i)).bailed = true;
            }
            for &arm in cohort[..n_opened].iter().rev() {
                arm_star_close_inner(*ctx.ists.add(arm as usize))?;
            }
        } else {
            let run_res = run_multi(ist0, ctx.estate, sarms_void, ncohort as c_int);
            for &arm in cohort[..n_opened].iter().rev() {
                let _ = arm_star_close_inner(*ctx.ists.add(arm as usize));
            }
            ok_multi = run_res?;
            if !ok_multi && ncohort > 1 {
                set_fallback_reason(ctx.st, c"cohort multi-arm execution returned false");
            }
        }
        let mut handled_arr = vec![false; ncohort];
        let mut nstream_arr = vec![false; ncohort];
        let mut bailed_arr = vec![false; ncohort];
        let mut used_fb_arr = vec![false; ncohort];
        let mut has_l0_arr = vec![false; ncohort];
        for (i, sa) in opt_slice(sarms, ncohort).iter().enumerate() {
            handled_arr[i] = sa.handled;
            nstream_arr[i] = sa.needs_stream;
            bailed_arr[i] = sa.bailed;
            used_fb_arr[i] = sa.used_fallback;
            has_l0_arr[i] = sa.has_l0_overlay;
        }
        let mut stream_pos = [0i32; 32];
        let mut nstream: c_int = 0;
        let do_stream = sift_rs_two_cohort_plan_stream(
            ok_multi,
            cohort_stream_ok,
            &handled_arr[..ncohort],
            &nstream_arr[..ncohort],
            &mut stream_pos,
            &mut nstream,
        );
        if do_stream {
            let mut added_grans = 0u64;
            let mut added_stored_arms = 0i64;
            let mut stream_arms = ptr::null_mut();
            let mut stream_ids = ptr::null_mut();
            for (i, &arm) in cohort.iter().enumerate() {
                if handled_arr[i] && used_fb_arr[i] {
                    set_fallback_reason(ctx.st, c"cohort arm used fallback");
                }
                let mut f_req = make_fin_req(MakeFinReqArgs {
                    ctx,
                    sarms: sarms_void,
                    arm,
                    idx: i,
                    afold: afolds[i],
                    icx: icxs[i].cast(),
                    grans0: grans0[i],
                    handled: handled_arr[i],
                    has_l0: has_l0_arr[i],
                    used_fallback: used_fb_arr[i],
                });
                f_req.cohort_arms = cohort_arms.cast();
                f_req.cohort_ids = cohort_ids;
                f_req.stream_arms = stream_arms;
                f_req.stream_ids = stream_ids;
                f_req.needs_stream = nstream_arr[i];
                let (grans, stored) = finish_arm(&mut f_req, true)?;
                stream_arms = f_req.stream_arms;
                stream_ids = f_req.stream_ids;
                if handled_arr[i] {
                    added_grans += grans;
                    added_stored_arms += stored;
                }
            }
            if !cov.is_null() && nstream > 0 && nstream <= 32 {
                let c = &mut *cov.cast::<CSiftTwoCoverage>();
                let _ = sift_rs_two_remap_cov_masks(
                    c.entries,
                    c.nentries,
                    opt_slice(stream_pos.as_ptr(), (ncohort as c_int) as usize),
                    ncohort as c_int,
                    nstream,
                    &mut c.all_arms_mask,
                    &mut c.partial_arms,
                );
            }
            let sf = c_try(|| {
                sift_cohort_stream(
                    ctx.st,
                    stream_arms.cast(),
                    stream_ids.cast(),
                    ctx.hash.cast(),
                    (*fold).cast(),
                    cov.cast(),
                )
            })?;
            if !sf.is_null() {
                *fold = sf.cast();
                let tail = state_tail(ctx.st);
                tail.preagg_grans += added_grans;
                tail.stored_preagg_arms += added_stored_arms as c_int;
                for (i, &arm) in cohort.iter().enumerate() {
                    if handled_arr[i] {
                        *shared_done = bms_add(*shared_done, arm)?;
                    } else if bailed_arr[i] {
                        *shared_bailed = bms_add(*shared_bailed, arm)?;
                    }
                }
            } else {
                set_fallback_reason(ctx.st, c"cohort coverage stream failed");
                *fold = c_try(|| crate::two::exec::sift_two_drop_fold(ctx.st))?.cast();
                for &arm in cohort {
                    *shared_bailed = bms_add(*shared_bailed, arm)?;
                }
            }
            list_free_ptr(stream_arms.cast())?;
            list_free_ptr(stream_ids.cast())?;
        } else {
            let mut all_handled_disj = true;
            let mut any_bailed = false;
            let mut any_non_disj_ok = false;
            let mut n_handled: c_int = 0;
            for (i, &arm) in cohort.iter().enumerate() {
                let is_disj_member = bms_is_member(arm, state_tail(ctx.st).disjoint_arms);
                let disj = !cohort_stream_ok && is_disj_member;
                let arm_ok = ok_multi && handled_arr[i];
                if arm_ok {
                    if used_fb_arr[i] {
                        set_fallback_reason(ctx.st, c"cohort arm used fallback");
                    }
                    n_handled += 1;
                    all_handled_disj &= is_disj_member;
                    if !disj {
                        any_non_disj_ok = true;
                    }
                    *shared_done = bms_add(*shared_done, arm)?;
                } else if bailed_arr[i] {
                    any_bailed = true;
                    set_fallback_reason(ctx.st, c"cohort arm bailed in shared run");
                    *shared_bailed = bms_add(*shared_bailed, arm)?;
                }
                let mut f_req = make_fin_req(MakeFinReqArgs {
                    ctx,
                    sarms: sarms_void,
                    arm,
                    idx: i,
                    afold: afolds[i],
                    icx: icxs[i].cast(),
                    grans0: grans0[i],
                    handled: arm_ok,
                    has_l0: has_l0_arr[i],
                    used_fallback: used_fb_arr[i],
                });
                f_req.disj = disj;
                finish_arm(&mut f_req, false)?;
            }
            let act = sift_rs_two_cohort_fold_action(
                fold_was_null,
                !(*fold).is_null(),
                any_non_disj_ok,
                n_handled,
                all_handled_disj,
                any_bailed,
            );
            if act == 1 {
                *fold = c_try(|| crate::two::exec::sift_two_drop_fold(ctx.st))?.cast();
            } else if act == 2 {
                {
                    commit_arm_fold(ctx.st, *fold)?;
                    state_tail(ctx.st).group = ptr::null_mut();
                }
                *fold = ptr::null_mut();
            }
        }
        list_free_ptr(cohort_arms.cast())?;
        list_free_ptr(cohort_ids.cast())?;
        crate::c::sift_host_free(sarms_void);
        Ok(())
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct CohortPrepReq {
    pub st: *mut sift_abi::PgCustomScanState,
    pub sarms: *mut c_void,
    pub fold: *mut c_void,
    pub hash: *mut c_void,
    pub cov: *mut c_void,
    pub plans: *mut c_void,
    pub ist0: *mut c_void,
    pub ist_a: *mut c_void,
    pub css_a: *mut sift_abi::PgCustomScanState,
    pub arm: c_int,
    pub idx: c_int,
    pub pair_a0: c_int,
    pub pair_a1: c_int,
    pub disj: bool,
    pub cohort_stream_ok: bool,
    pub has_pair: bool,
    pub share_star: bool,
    pub fold_was_null: bool,
}
#[derive(Debug)]
pub struct CohortFinReq {
    pub st: *mut sift_abi::PgCustomScanState,
    pub sarms: *mut c_void,
    pub sub_a: *mut sift_abi::handles::SubqueryScanState,
    pub css_a: *mut sift_abi::PgCustomScanState,
    pub ist_a: *mut c_void,
    pub hash: *mut c_void,
    pub afold: *mut c_void,
    pub icx: *mut sift_abi::HostMemCtx,
    pub cohort_arms: *mut c_void,
    pub cohort_ids: *mut sift_abi::PgList,
    pub stream_arms: *mut c_void,
    pub stream_ids: *mut c_void,
    pub idx: c_int,
    pub grans0: u64,
    pub handled: bool,
    pub needs_stream: bool,
    pub has_l0: bool,
    pub used_fallback: bool,
    pub disj: bool,
}
#[derive(Debug)]
pub struct SiftTwoRunPreaggCohortsArgs {
    pub st: *mut sift_abi::PgCustomScanState,
    pub estate: *mut sift_abi::PgExecutorState,
    pub order: *const c_int,
    pub nord: c_int,
    pub narms: c_int,
    pub eligible: *const sift_abi::PgBitmapset,
    pub subs: *mut *mut sift_abi::handles::SubqueryScanState,
    pub csss: *mut *mut sift_abi::PgCustomScanState,
    pub ists: *mut *mut c_void,
    pub plans: *mut c_void,
    pub has_pair: bool,
    pub pair_a0: c_int,
    pub pair_a1: c_int,
    pub hash: *mut c_void,
    pub fold_io: *mut *mut c_void,
    pub shared_done_io: *mut *mut sift_abi::PgBitmapset,
    pub shared_bailed_io: *mut *mut sift_abi::PgBitmapset,
}
pub unsafe fn sift_two_run_preagg_cohorts(
    SiftTwoRunPreaggCohortsArgs {
        st,
        estate,
        order,
        nord,
        narms,
        eligible,
        subs,
        csss,
        ists,
        plans,
        has_pair,
        pair_a0,
        pair_a1,
        hash,
        fold_io,
        shared_done_io,
        shared_bailed_io,
    }: SiftTwoRunPreaggCohortsArgs,
) {
    pg_run_void(|| unsafe {
        let ord_slice = crate::guard::opt_slice(order, nord.max(0) as usize);
        let (mut fold, mut done, mut bailed) = (*fold_io, *shared_done_io, *shared_bailed_io);
        let ctx = CohortCtx {
            st,
            estate,
            subs: subs.cast(),
            csss: csss.cast(),
            ists,
            plans,
            has_pair,
            pair_a0,
            pair_a1,
            hash,
        };
        let res = run_cohorts_inner(
            &ctx,
            ord_slice,
            narms,
            eligible,
            &mut fold,
            &mut done,
            &mut bailed,
        );
        *fold_io = fold;
        *shared_done_io = done;
        *shared_bailed_io = bailed;
        res
    });
}
