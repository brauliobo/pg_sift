use crate::abi::bridges::{CSiftTwoGranCov, sift_rs_two_remap_cov_masks};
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
use sift_abi::PgList;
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
unsafe fn sift_cohort_bind(
    st: *const sift_abi::handles::TwoState,
    arm: c_int,
    hash: *mut sift_abi::handles::TwoHash,
    plan: *mut sift_abi::handles::SiftTwoExtPlan,
) {
    // SAFETY: `st` is a live `TwoState`, `arm` is a valid index into `ts->arms`, and `plan` is a live `SiftTwoExtPlan`.
    unsafe {
        let Some(ts) = sift_pg_base::pg::borrow::PgRef::from_raw(st.cast_mut().cast()) else {
            return;
        };
        let arm_ps = list_nth_ptr(state_tail(ts).arms.as_ref(), arm).cast::<sift_pg_sys::pg::PlanState>();
        let arm_desc = sift_pg_sys::pg::ExecGetResultType(arm_ps).cast();
        let p = &mut *plan.cast::<super::window_pg::CSiftTwoExtPlan>();
        p.spine_hash = hash.cast();
        p.arm_desc = arm_desc;
    }
}

unsafe fn sift_cohort_plan(
    plans: *const sift_abi::handles::SiftTwoExtPlan,
    arm: c_int,
) -> *const sift_abi::handles::SiftTwoExtPlan {
    // SAFETY: `arm` is a valid index into the `plans` array.
    unsafe { plans.cast::<super::window_pg::CSiftTwoExtPlan>().add(arm as usize).cast() }
}

unsafe fn sift_cohort_dead_dim(plan: *const sift_abi::handles::SiftTwoExtPlan, lookup: *mut bool) -> c_int {
    // SAFETY: `plan` and `lookup` are valid non-null pointers.
    unsafe {
        let p = &*plan.cast::<super::window_pg::CSiftTwoExtPlan>();
        *lookup = p.dead_lookup.plan.lookup_relid != 0;
        p.dead_left_dim
    }
}

unsafe fn sift_cohort_skip(state: *const sift_abi::handles::SiftAggState, dim: c_int) -> bool {
    // SAFETY: `state` is a live `SiftAggState` and `dim` is a valid dimension index.
    unsafe {
        let css = state.cast::<sift_pg_sys::pg::CustomScanState>();
        let ps = list_nth_ptr((*css).custom_ps.cast::<PgList>().as_ref(), dim);
        let st = agg_state_tail(state.cast_mut().cast());
        let probed = (*(*st.spec).ext).dim[dim as usize].probed;
        crate::host::agg_lookup_skip_unsafe(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()), probed, None)
    }
}

unsafe fn sift_cohort_distinct(
    lead: *const sift_abi::handles::SiftAggState,
    state: *const sift_abi::handles::SiftAggState,
    plan: *const sift_abi::handles::SiftTwoExtPlan,
) -> bool {
    // SAFETY: `lead`, `state`, and `plan` are live handles with initialized store ops.
    unsafe {
        let lead_st = agg_state_tail(lead.cast_mut().cast());
        let st = agg_state_tail(state.cast_mut().cast());
        let f: unsafe extern "C" fn(*const c_void, *const c_void) -> bool =
            crate::abi::pg_leaves::fn_ptr((*(*(*st.sources).ops).jsonb).two_lookup_distinct_ok.cast());
        f(lead_st.star, plan.cast())
    }
}

unsafe fn sift_cohort_append(
    st: *mut sift_abi::PgCustomScanState,
    index: c_int,
    arms: *mut *mut PgList,
    ids: *mut *mut PgList,
) -> bool {
    // SAFETY: `st` is a live `TwoState`, and `arms`/`ids` point to caller list slots.
    unsafe {
        let Some(ts) = sift_pg_base::pg::borrow::PgRef::from_raw(st) else {
            return false;
        };
        let tail = state_tail(ts);
        let arm = list_nth_ptr(tail.arms.as_ref(), index).cast::<sift_pg_base::sys::pg::PlanState>();
        let id = if index >= 0 && index < list_len(tail.arm_id_attnos.as_ref()) {
            crate::abi::pg_leaves::list_nth_i32(tail.arm_id_attnos.as_ref(), index)
        } else {
            0
        };
        if id <= 0 || crate::two::direct::sift_two_fold_arm_projection_raises(arm.as_ref()) {
            return false;
        }
        if !(*arms).is_null() && !super::ops_exec::sift_two_stream_can_add(*arms, *ids, arm, id, tail.gcx) {
            return false;
        }
        *arms = lappend((*arms).cast(), arm.cast()).cast();
        *ids = crate::abi::pg_sys::lappend_int((*ids).cast(), id).cast();
        true
    }
}

unsafe fn sift_cohort_prepare(
    r: *mut CohortPrepReq,
    inner: *mut *mut sift_abi::HostMemCtx,
    grans: *mut u64,
) -> *mut sift_abi::handles::TwoFold {
    // SAFETY: `r` holds live two-level execution handles and output pointers.
    unsafe {
        let r = &mut *r;
        let Some(ts) = sift_pg_base::pg::borrow::PgRef::from_raw(r.st) else {
            return ptr::null_mut();
        };
        let tail = state_tail(ts);
        let plan_arm = sift_cohort_plan(r.plans.cast(), r.arm);
        let os = if r.disj {
            let left_spine = tail.ndims == 1 && *tail.dim_kind == super::abi::TWO_DIM_SPINE_LEFT;
            crate::abi::entry::sift_two_fold_outer_spec(
                tail.spec.cast::<sift_abi::handles::SiftAggSpec>().as_ref(),
                plan_arm.as_ref(),
                left_spine,
                tail.gcx.as_mut(),
            )
            .cast::<crate::abi::spec::CSiftAggSpec>()
        } else {
            tail.spec
        };
        if !r.hash.is_null() {
            sift_cohort_bind(r.st.cast(), r.arm, r.hash.cast(), plan_arm.cast_mut());
        }
        let scan_desc = (*(*r.st.cast::<sift_pg_sys::pg::CustomScanState>()).ss.ss_ScanTupleSlot).tts_tupleDescriptor;
        let af: *mut super::fold::TwoFold = if r.disj {
            crate::two::direct::sift_two_fold_new(
                os.as_ref(),
                tail.inputs.as_mut(),
                tail.fold_cx.as_mut(),
                tail.gcx.as_mut(),
                scan_desc.cast::<sift_abi::PgTupleDesc>().as_mut(),
            )
        } else {
            if r.fold.is_null() {
                r.fold = crate::two::exec::sift_two_open_fold(r.st.as_mut()).cast();
            }
            let fold_mut = r.fold.cast::<super::fold::TwoFold>().as_mut();
            let dist_id = |p: *const sift_abi::handles::SiftTwoExtPlan| {
                (*p.cast::<super::window_pg::CSiftTwoExtPlan>()).base.rewrite_dist_id
            };
            let arm_dist = dist_id(plan_arm);
            if r.cohort_stream_ok && arm_dist != 0 {
                crate::two::fold::sift_two_fold_add_dist_pieces(fold_mut, arm_dist);
            } else if r.has_pair && (r.arm == r.pair_a0 || r.arm == r.pair_a1) {
                let d0 = dist_id(sift_cohort_plan(r.plans.cast(), r.pair_a0));
                let d1 = dist_id(sift_cohort_plan(r.plans.cast(), r.pair_a1));
                crate::two::fold::sift_two_fold_add_dist_pieces(fold_mut, d0 | d1);
            }
            r.fold.cast()
        };
        let icx = crate::host::sift_mem_allocset_create(tail.gcx, c"sift agg two shared inner".as_ptr());
        let ist_a = agg_state_tail(r.ist_a);
        let ist0 = agg_state_tail(r.ist0);
        let inner_spec = (*ist_a.sources).spec;
        let css_a_desc =
            (*(*r.css_a.cast::<sift_pg_sys::pg::CustomScanState>()).ss.ss_ScanTupleSlot).tts_tupleDescriptor;
        let inner_group = crate::host::sift_agg_group_new(inner_spec, icx, css_a_desc.cast());
        let sarm = &mut *r.sarms.cast::<CSiftTwoSharedArm>().add(r.idx as usize);
        *sarm = CSiftTwoSharedArm {
            outer_spec: os.cast(),
            outer_group: crate::two::fold::sift_two_fold_group(af.cast()).cast(),
            plan: plan_arm.cast(),
            inner_spec: inner_spec.cast(),
            inner_group: inner_group.cast(),
            stats: &raw mut ist_a.stats,
            star: if r.share_star { ist0.star } else { ist_a.star },
            cov: r.cov.cast(),
            allow_bail: r.fold_was_null,
            allow_partial: r.cohort_stream_ok,
            bailed: false,
            used_fallback: false,
            has_l0_overlay: false,
            needs_stream: false,
            handled: false,
        };
        *inner = icx;
        *grans = ist_a.stats.grans_preagg;
        af.cast()
    }
}

unsafe fn sift_cohort_stream(
    st: *mut sift_abi::PgCustomScanState,
    arms: *mut PgList,
    ids: *mut PgList,
    hash: *mut sift_abi::handles::TwoHash,
    fold: *mut sift_abi::handles::TwoFold,
    cov: *const SiftTwoCoverage,
) -> *mut sift_abi::handles::TwoFold {
    // SAFETY: `st` is a live `TwoState` and list/fold/cov handles are valid for streaming.
    unsafe {
        let Some(ts) = sift_pg_base::pg::borrow::PgRef::from_raw(st) else {
            return ptr::null_mut();
        };
        let tail = state_tail(ts);
        let dim = if !hash.is_null() { list_nth_ptr(tail.dims.as_ref(), 0).cast() } else { ptr::null_mut() };
        let scan_desc = (*(*st.cast::<sift_pg_sys::pg::CustomScanState>()).ss.ss_ScanTupleSlot).tts_tupleDescriptor;
        super::ops_exec::sift_two_stream_cov(
            tail.spec,
            tail.inputs,
            arms,
            ids,
            dim,
            ptr::null_mut(),
            tail.fold_cx,
            tail.hash_cx,
            tail.gcx,
            scan_desc.cast(),
            hash,
            fold,
            cov.cast_mut(),
            &raw mut tail.streamed,
        )
    }
}
fn commit_arm_fold(st: super::abi::TwoState<'_>, afold: &mut super::fold::TwoFold) -> Result<(), SiftError> {
    unsafe {
        super::fold::sift_rs_two_fold_finish(afold)?;
        let tail = state_tail(st);
        tail.cells += afold.cells;
        *tail.arm_groups.add(tail.n_arm_groups as usize) = afold.group;
        tail.n_arm_groups += 1;
        Ok(())
    }
}
fn run_multi(
    ist: &mut sift_abi::handles::SiftAggState,
    estate: &mut sift_abi::PgExecutorState,
    arms: &mut [CSiftTwoSharedArm],
) -> Result<bool, SiftError> {
    unsafe {
        let st = agg_state_tail(ptr::from_mut(ist).cast());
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
        let es_info = crate::abi::pg_leaves::fast_estate(&*ptr::from_mut(estate).cast());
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
                arms.as_mut_ptr().cast(),
                arms.len() as c_int,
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
        let scan = super::abi::two_state(&*r.st)?;
        let st_a = agg_state_tail(r.ist_a);
        let sarm = &*r.sarms.cast::<crate::two::cohorts::CSiftTwoSharedArm>().add(r.idx as usize);
        if r.handled {
            let dg = st_a.stats.grans_preagg.wrapping_sub(r.grans0);
            let sp_used = i32::from(st_a.stats.derived_preagg_used);
            counts = (dg, i64::from(sp_used));
            if stream && r.needs_stream {
                let arm = list_nth_ptr(r.cohort_arms.cast::<PgList>().as_ref(), r.idx);
                let id = crate::abi::pg_leaves::list_nth_i32(r.cohort_ids.cast::<PgList>().as_ref(), r.idx);
                r.stream_arms = c_try(|| lappend(r.stream_arms.cast(), arm.cast()))?.cast();
                r.stream_ids = c_try(|| crate::abi::pg_sys::lappend_int(r.stream_ids.cast(), id))?.cast();
            } else {
                if r.has_l0 || (!stream && r.used_fallback) {
                    c_try(|| {
                        crate::two::exec::sift_two_drain_inner_group(
                            scan,
                            r.sub_a.cast::<sift_pg_base::sys::pg::SubqueryScanState>().as_mut(),
                            &mut *r.css_a.cast(),
                            &mut *sarm.inner_group.cast(),
                            r.hash.cast::<super::hash::CTwoHash>().as_mut(),
                            &mut *r.afold.cast(),
                        );
                    })?;
                }
                c_try(|| {
                    crate::host::sift_agg_fuse_detach(&mut st_a.arm);
                })?;
                if !stream {
                    let tail = state_tail(scan);
                    tail.preagg_grans += dg;
                    tail.stored_preagg_arms += sp_used;
                    if r.disj {
                        commit_arm_fold(scan, &mut *r.afold.cast())?;
                    }
                }
            }
        } else if !stream && r.disj {
            let fg = crate::two::fold::sift_two_fold_group(r.afold.cast());
            c_try(|| crate::host::sift_agg_group_free(fg.cast()))?;
        }
        c_try(|| {
            crate::two::exec::sift_two_note_inner_group(
                scan,
                sarm.inner_group.cast::<crate::group::abi::CSiftAggGroup>().as_ref(),
            );
            crate::host::sift_agg_group_free(sarm.inner_group.cast());
            MemoryContextDelete(r.icx.cast());
        })?;
    }
    Ok(counts)
}
pub extern "C" fn sift_two_bind_plan_hash(
    st: Option<&sift_abi::handles::TwoState>,
    a_idx: c_int,
    hash: Option<&mut sift_abi::handles::TwoHash>,
    plan: Option<&mut sift_abi::handles::SiftTwoExtPlan>,
) {
    let (Some(st), Some(hash), Some(plan)) = (st, hash, plan) else {
        return;
    };
    unsafe { sift_cohort_bind(st, a_idx, hash, plan) };
}
fn arm_star_open_inner(
    ist: &mut sift_abi::handles::SiftAggState,
    plan: &sift_abi::handles::SiftTwoExtPlan,
) -> Result<bool, SiftError> {
    let ist_p = ptr::from_mut(ist);
    let plan_p = ptr::from_ref(plan);
    unsafe {
        let st = agg_state_tail(ist_p.cast());
        if st.star.is_null() {
            return Ok(true);
        }
        if st.star_preopened {
            return Ok(false);
        }
        let mut lookup_valid = false;
        let dead_left = sift_cohort_dead_dim(plan_p, &mut lookup_valid);
        let guard_blocks = sift_rs_two_guard_blocks_dim((*st.spec).ext.as_ref(), dead_left);
        let skip_unsafe =
            dead_left >= 0 && !guard_blocks && !lookup_valid && c_try(|| sift_cohort_skip(ist_p.cast(), dead_left))?;
        let eff_d =
            sift_agg_two::cohort_exec::cohort_effective_dead_dim(dead_left, guard_blocks, lookup_valid, skip_unsafe);
        let star = sift_pg_base::pg::planner::live(st.star)?;
        if c_try(|| crate::host::sift_agg_star_open_deferred(star, st.nsources as u32, eff_d))? == 2 {
            st.star_preopened = true;
            let one = c_try(|| crate::host::sift_agg_star_one_pass(star))?;
            if one {
                let f: unsafe extern "C" fn(*const c_void, *const c_void) -> bool =
                    crate::abi::pg_leaves::fn_ptr((*(*(*st.sources).ops).jsonb).two_lookup_distinct_ok.cast());
                if c_try(|| f(st.star, plan_p.cast()))? {
                    let info = crate::abi::pg_leaves::fast_scan(&*ist_p.cast());
                    c_try(|| {
                        crate::host::sift_agg_scope_route_bind_star(
                            st.spec.cast(),
                            st.sources,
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
pub extern "C" fn sift_two_arm_star_open(
    ist: Option<&mut sift_abi::handles::SiftAggState>,
    plan: Option<&sift_abi::handles::SiftTwoExtPlan>,
) -> bool {
    let (Some(ist), Some(plan)) = (ist, plan) else {
        return false;
    };
    let mut ok = false;
    pg_run_void(|| {
        ok = arm_star_open_inner(ist, plan)?;
        Ok(())
    });
    ok
}
fn arm_star_close_inner(ist: &mut sift_abi::handles::SiftAggState) -> Result<(), SiftError> {
    unsafe {
        let st = agg_state_tail(ptr::from_mut(ist).cast());
        if let Some(star) = sift_pg_base::pg::borrow::PgRef::from_raw(st.star.cast()) {
            st.star_preopened = false;
            c_try(|| crate::host::sift_agg_star_close(star))?;
        }
    }
    Ok(())
}
pub fn sift_two_arm_star_close(ist: &mut sift_abi::handles::SiftAggState) {
    pg_run_void(|| arm_star_close_inner(ist));
}
fn cohort_star_shareable(
    lead: &sift_abi::handles::SiftAggState,
    cand: &sift_abi::handles::SiftAggState,
) -> Result<bool, SiftError> {
    unsafe {
        let a = agg_state_tail(ptr::from_ref(lead).cast_mut().cast());
        let b = agg_state_tail(ptr::from_ref(cand).cast_mut().cast());
        let x = (*a.spec).ext;
        let y = (*b.spec).ext;
        if x.is_null() || y.is_null() {
            return Ok(false);
        }
        let route = |p: *const crate::shared::plan::scope_route_cache::CSiftAggScopeRoute| {
            p.as_ref().map_or((false, false, -1), |r| (true, !r.keys.is_null(), r.dim))
        };
        let (ar, ak, ad) = route((*a.spec).route.cast());
        let (br, bk, bd) = route((*b.spec).route.cast());
        Ok(sift_agg_two::cohort_exec::cohort_star_route_shareable(
            !a.star.is_null(),
            !b.star.is_null(),
            (*x).ndims,
            (*y).ndims,
            ar,
            ak,
            ad,
            br,
            bk,
            bd,
        ) && sift_rs_two_cohort_xdims_match(&*x, &*y))
    }
}
fn set_fallback_reason(st: super::abi::TwoState<'_>, reason: &'static core::ffi::CStr) {
    let tail = state_tail(st);
    if tail.fallback_reason.is_null() {
        tail.fallback_reason = reason.as_ptr().cast_mut();
    }
}
fn bms_add(bms: *mut sift_abi::PgBitmapset, member: c_int) -> Result<*mut sift_abi::PgBitmapset, SiftError> {
    pg_bms_add(bms, member)
}
fn list_free_ptr(list: *mut PgList) -> Result<(), SiftError> {
    pg_list_free(list.cast())
}
fn make_fin_req(
    ctx: &CohortCtx<'_>,
    sarms: *mut c_void,
    arm: c_int,
    idx: usize,
    afold: *mut c_void,
    icx: *mut c_void,
    grans0: u64,
    handled: bool,
    has_l0: bool,
    used_fallback: bool,
) -> CohortFinReq {
    CohortFinReq {
        st: ctx.st.as_ptr(),
        sarms,
        sub_a: (ctx.subs[arm as usize]).cast(),
        css_a: (ctx.csss[arm as usize]).cast(),
        ist_a: ctx.ists[arm as usize],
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
pub(super) struct CohortCtx<'a> {
    pub(super) st: super::abi::TwoState<'a>,
    pub(super) estate: *mut sift_abi::PgExecutorState,
    pub(super) subs: &'a [*mut c_void],
    pub(super) csss: &'a [*mut c_void],
    pub(super) ists: &'a [*mut c_void],
    pub(super) plans: *mut c_void,
    pub(super) has_pair: bool,
    pub(super) pair_a0: c_int,
    pub(super) pair_a1: c_int,
    pub(super) hash: *mut c_void,
}
pub(super) fn run_cohorts(
    ctx: &CohortCtx<'_>,
    order: &[c_int],
    narms: c_int,
    eligible: Option<&sift_abi::PgBitmapset>,
    fold: &mut *mut c_void,
    shared_done: &mut *mut sift_abi::PgBitmapset,
    shared_bailed: &mut *mut sift_abi::PgBitmapset,
) -> Result<(), SiftError> {
    unsafe {
        let narms_u = narms.max(0) as usize;
        let mut cohort_of = vec![-1i32; narms_u];
        let mut cohort_sz = vec![0i32; narms_u];
        let ncohorts = super::join_plan::partition_cohorts(
            order,
            eligible,
            ctx.csss,
            ctx.ists,
            ctx.has_pair,
            ctx.pair_a0,
            ctx.pair_a1,
            &mut cohort_of,
            &mut cohort_sz,
        )?;
        let min_sz = if narms > 1 { 2 } else { 1 };
        for c in 0..ncohorts {
            if cohort_sz[c] < min_sz {
                continue;
            }
            let mut cohort = Vec::with_capacity(cohort_sz[c] as usize);
            for &oi_arm in order {
                if oi_arm >= 0 && (oi_arm as usize) < narms_u && cohort_of[oi_arm as usize] == c as c_int {
                    cohort.push(oi_arm);
                }
            }
            let ncohort = cohort.len();
            if ncohort == 0 {
                continue;
            }
            let ist0 = ctx.ists[cohort[0] as usize];
            if ncohort == 1 {
                let st = agg_state_tail(ist0);
                if !(*st.spec).route.is_null() && !(*(*(*st.sources).ops).jsonb).two_scope_level.is_null() {
                    continue;
                }
            }
            run_one_cohort(ctx, &cohort, fold, shared_done, shared_bailed)?;
        }
        Ok(())
    }
}
fn run_one_cohort(
    ctx: &CohortCtx<'_>,
    cohort: &[c_int],
    fold: &mut *mut c_void,
    shared_done: &mut *mut sift_abi::PgBitmapset,
    shared_bailed: &mut *mut sift_abi::PgBitmapset,
) -> Result<(), SiftError> {
    unsafe {
        let ncohort = cohort.len();
        let fold_was_null = (*fold).is_null();
        let ist0 = ctx.ists[cohort[0] as usize];
        let mut share_star = !agg_state_tail(ist0).star.is_null();
        for &arm in &cohort[1..] {
            if !share_star {
                break;
            }
            let cand = ctx.ists[arm as usize];
            share_star = cohort_star_shareable(&*ist0.cast(), &*cand.cast())?;
        }
        let mut n_opened = 0usize;
        let mut stars_ok = true;
        if share_star {
            n_opened = 1;
            stars_ok = arm_star_open_inner(&mut *ist0.cast(), &*sift_cohort_plan(ctx.plans.cast(), cohort[0]))?;
            for &arm in &cohort[1..] {
                if !stars_ok {
                    break;
                }
                let ist_i = ctx.ists[arm as usize];
                stars_ok =
                    c_try(|| sift_cohort_distinct(ist0.cast(), ist_i.cast(), sift_cohort_plan(ctx.plans.cast(), arm)))?;
            }
        } else {
            for (i, &arm) in cohort.iter().enumerate() {
                let ist_a = ctx.ists[arm as usize];
                n_opened = i + 1;
                let opened = arm_star_open_inner(&mut *ist_a.cast(), &*sift_cohort_plan(ctx.plans.cast(), arm))?;
                if !opened {
                    stars_ok = false;
                    break;
                }
                if i > 0 {
                    let equal = c_try(|| {
                        crate::host::sift_agg_scope_routers_equal(
                            sift_pg_base::pg::borrow::PgRef::from_raw(agg_state_tail(ist0).sources.cast()),
                            sift_pg_base::pg::borrow::PgRef::from_raw(agg_state_tail(ist_a).sources.cast()),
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
                let ist_a = ctx.ists[arm as usize];
                {
                    let st = agg_state_tail(ist_a);
                    c_try(|| {
                        crate::host::sift_agg_scope_route_clear_star(st.spec.cast(), st.sources, st.nsources);
                        if !st.star_preopened
                            && let Some(star) = sift_pg_base::pg::borrow::PgRef::from_raw(st.star.cast())
                        {
                            st.star_preopened = false;
                            crate::host::sift_agg_star_close(star);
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
                can = c_try(|| sift_cohort_append(ctx.st.as_ptr(), arm, &mut cohort_arms, &mut cohort_ids))?;
            }
            if can && list_len(cohort_arms.cast::<PgList>().as_ref()) == ncohort as c_int {
                cohort_stream_ok = true;
                let tail = state_tail(ctx.st);
                cov = mcxt_alloc0(&*tail.gcx.cast(), size_of::<CSiftTwoCoverage>())?;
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
            let (ist_a, css_a) = (ctx.ists[arm as usize], ctx.csss[arm as usize]);
            let tail = state_tail(ctx.st);
            let disj = !cohort_stream_ok && bms_is_member(arm, tail.disjoint_arms);
            any_stored |= bms_is_member(arm, tail.stored_arms.cast());
            let mut req = CohortPrepReq {
                st: ctx.st.as_ptr(),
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
            afolds[i] = c_try(|| sift_cohort_prepare(&mut req, (&raw mut icxs[i]).cast(), &mut grans0[i]))?.cast();
            *fold = req.fold;
        }
        let mut ok_multi = false;
        if !any_stored {
            set_fallback_reason(ctx.st, c"no stored preaggregate arm in cohort");
            for i in 0..ncohort {
                (*sarms.add(i)).bailed = true;
            }
            for &arm in cohort[..n_opened].iter().rev() {
                arm_star_close_inner(&mut *ctx.ists[arm as usize].cast())?;
            }
        } else {
            let mut run_res =
                run_multi(&mut *ist0.cast(), &mut *ctx.estate, sift_pg_base::guard::opt_slice_mut(sarms, ncohort));
            for &arm in cohort[..n_opened].iter().rev() {
                let close_res = arm_star_close_inner(&mut *ctx.ists[arm as usize].cast());
                run_res = run_res.and_then(|ok| close_res.map(|()| ok));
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
                let mut f_req = make_fin_req(
                    ctx,
                    sarms_void,
                    arm,
                    i,
                    afolds[i],
                    icxs[i].cast(),
                    grans0[i],
                    handled_arr[i],
                    has_l0_arr[i],
                    used_fb_arr[i],
                );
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
                let ents = crate::guard::opt_slice_mut(c.entries, c.nentries.max(0) as usize);
                if let Some((all_mask, partial)) = sift_rs_two_remap_cov_masks(
                    ents,
                    opt_slice(stream_pos.as_ptr(), (ncohort as c_int).max(0) as usize),
                    ncohort as c_int,
                    nstream,
                ) {
                    c.all_arms_mask = all_mask;
                    c.partial_arms = partial;
                }
            }
            let sf = c_try(|| {
                sift_cohort_stream(
                    ctx.st.as_ptr(),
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
                crate::two::exec::sift_two_drop_fold(ctx.st)?;
                *fold = ptr::null_mut();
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
                let mut f_req = make_fin_req(
                    ctx,
                    sarms_void,
                    arm,
                    i,
                    afolds[i],
                    icxs[i].cast(),
                    grans0[i],
                    arm_ok,
                    has_l0_arr[i],
                    used_fb_arr[i],
                );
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
                crate::two::exec::sift_two_drop_fold(ctx.st)?;
                *fold = ptr::null_mut();
            } else if act == 2 {
                {
                    commit_arm_fold(ctx.st, &mut *(*fold).cast())?;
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
    pub sub_a: *mut sift_pg_base::sys::pg::SubqueryScanState,
    pub css_a: *mut sift_abi::PgCustomScanState,
    pub ist_a: *mut c_void,
    pub hash: *mut c_void,
    pub afold: *mut c_void,
    pub icx: *mut sift_abi::HostMemCtx,
    pub cohort_arms: *mut c_void,
    pub cohort_ids: *mut PgList,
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
