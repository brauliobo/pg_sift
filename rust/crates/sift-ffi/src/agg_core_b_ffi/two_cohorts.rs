//! Direct Rust implementations replacing `sift_two_run_preagg_cohorts`
//! (`src/host_pg/agg_exec_pg.c`) and `sift_two_{bind_plan_hash,arm_star_open,arm_star_close}`
//! (`src/host_pg/agg_exec_shells_ext.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use crate::agg1_exec_ffi::two_cohort_ffi::{
    sift_rs_two_cohort_fold_action, sift_rs_two_cohort_plan_stream,
    sift_rs_two_cohort_star_route_ok, sift_rs_two_effective_dead_dim,
};
use crate::r3_aex_ffi::agg_abi::CSiftAggScanStats;
use crate::r3_aex_ffi::c_bridges::{CSiftTwoGranCov, sift_rs_two_remap_cov_masks};
use crate::r3_aex_ffi::two_plan_ffi::{
    sift_rs_two_cohort_xdims_match, sift_rs_two_guard_blocks_dim,
};

use super::{SiftCoreBArgs, cb_two, pg_alloc_in, pg_bms_add, pg_list_free, pg_run_void};

/// C-ABI mirror of `SiftTwoCoverage` (`src/agg/unnest/cells_two.h`).
#[repr(C)]
pub struct CSiftTwoCoverage {
    pub cx: *mut c_void,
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

/// C-ABI mirror of `SiftTwoSharedArm` (`src/agg/unnest/cells_two.h`).
#[repr(C)]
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

// `sift_cb_two_op` opcodes
pub(crate) const TWO_OP_BIND_PLAN_HASH: u32 = 1;
pub(crate) const TWO_OP_ARM_STAR_INFO: u32 = 2;
pub(crate) const TWO_OP_ARM_LOOKUP_SKIP_UNSAFE: u32 = 3;
pub(crate) const TWO_OP_ARM_STAR_OPEN_FINISH: u32 = 4;
pub(crate) const TWO_OP_ARM_STAR_CLOSE: u32 = 5;
pub(crate) const TWO_OP_PARTITION_COHORTS: u32 = 6;
pub(crate) const TWO_OP_COHORT_ROUTE_INFO: u32 = 7;
pub(crate) const TWO_OP_COHORT_SINGLE_SKIP: u32 = 8;
pub(crate) const TWO_OP_TWO_LOOKUP_DIST_OK: u32 = 9;
pub(crate) const TWO_OP_ROUTERS_EQUAL: u32 = 10;
pub(crate) const TWO_OP_CLEAR_STAR_AND_CLOSE: u32 = 11;
pub(crate) const TWO_OP_SET_FALLBACK_REASON: u32 = 12;
pub(crate) const TWO_OP_STREAM_CAN_ADD: u32 = 13;
pub(crate) const TWO_OP_ALLOC_COV: u32 = 14;
pub(crate) const TWO_OP_PREPARE_SHARED_ARM: u32 = 15;
pub(crate) const TWO_OP_RUN_MULTI: u32 = 16;
pub(crate) const TWO_OP_FINISH_STREAM_ARM: u32 = 17;
pub(crate) const TWO_OP_COV_ENTRIES: u32 = 18;
pub(crate) const TWO_OP_STREAM_COV: u32 = 19;
pub(crate) const TWO_OP_DROP_FOLD: u32 = 20;
pub(crate) const TWO_OP_FINISH_NONSTREAM_ARM: u32 = 21;
pub(crate) const TWO_OP_COMMIT_MAIN_FOLD: u32 = 22;
pub(crate) const TWO_OP_BMS_ADD: u32 = 23;
pub(crate) const TWO_OP_LIST_FREE: u32 = 24;
pub(crate) const TWO_OP_FREE_ARM_ALLOCS: u32 = 25;
pub(crate) const TWO_OP_ALLOC_SARM_ARRAY: u32 = 26;
pub(crate) const TWO_OP_READ_SARM_FLAGS: u32 = 27;
pub(crate) const TWO_OP_SET_SARM_BAILED: u32 = 28;
pub(crate) const TWO_OP_NOTE_PREAGG_STATS: u32 = 29;
pub(crate) const TWO_OP_READ_ARM_GRANS: u32 = 30;
pub(crate) const TWO_OP_ARM_IS_DISJ_STORED: u32 = 31;

/// Binds spine hash & arm tuple descriptor to `plan` (`sift_two_bind_plan_hash`).
///
/// # Safety
/// `st`, `hash`, and `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_bind_plan_hash(
    st: *const c_void,
    a_idx: c_int,
    hash: *mut c_void,
    plan: *mut c_void,
) {
    if hash.is_null() {
        return;
    }
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut args = SiftCoreBArgs {
            p0: st.cast_mut(),
            p1: hash,
            p2: plan,
            i0: i64::from(a_idx),
            ..SiftCoreBArgs::default()
        };
        cb_two(TWO_OP_BIND_PLAN_HASH, &mut args)
    });
}

unsafe fn arm_star_open_inner(ist: *mut c_void, plan: *const c_void) -> Result<bool, SiftError> {
    let mut info = SiftCoreBArgs {
        p0: ist,
        p1: plan.cast_mut(),
        ..SiftCoreBArgs::default()
    };
    cb_two(TWO_OP_ARM_STAR_INFO, &mut info)?;
    // b0 = ist->star != NULL; p2 = x; i0 = dead_left_dim; b1 = lookup_valid
    if !info.b0 {
        return Ok(true);
    }
    let x = info.p2.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggExt>();
    let dead_left = info.i0 as c_int;
    let lookup_valid = info.b1;
    // SAFETY: `x` is a valid `CSiftAggExt` pointer (or null).
    let guard_blocks = unsafe { sift_rs_two_guard_blocks_dim(x, dead_left) };
    let mut skip_unsafe = false;
    if dead_left >= 0 && !guard_blocks && !lookup_valid {
        let mut sk = SiftCoreBArgs {
            p0: ist,
            i0: i64::from(dead_left),
            ..SiftCoreBArgs::default()
        };
        cb_two(TWO_OP_ARM_LOOKUP_SKIP_UNSAFE, &mut sk)?;
        skip_unsafe = sk.b0;
    }
    let eff_d = sift_rs_two_effective_dead_dim(dead_left, guard_blocks, lookup_valid, skip_unsafe);
    let mut fin = SiftCoreBArgs {
        p0: ist,
        p1: plan.cast_mut(),
        i0: i64::from(eff_d),
        ..SiftCoreBArgs::default()
    };
    cb_two(TWO_OP_ARM_STAR_OPEN_FINISH, &mut fin)?;
    Ok(fin.b0)
}

/// Opens a two-level arm's star join dimensions (`sift_two_arm_star_open`).
///
/// # Safety
/// `ist` and `plan` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_arm_star_open(ist: *mut c_void, plan: *const c_void) -> bool {
    let mut ok = false;
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        ok = arm_star_open_inner(ist, plan)?;
        Ok(())
    });
    ok
}

unsafe fn arm_star_close_inner(ist: *mut c_void) -> Result<(), SiftError> {
    let mut args = SiftCoreBArgs {
        p0: ist,
        ..SiftCoreBArgs::default()
    };
    cb_two(TWO_OP_ARM_STAR_CLOSE, &mut args)
}

/// Closes a two-level arm's star join dimensions (`sift_two_arm_star_close`).
///
/// # Safety
/// `ist` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_arm_star_close(ist: *mut c_void) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe { arm_star_close_inner(ist) });
}

unsafe fn cohort_star_shareable(lead: *mut c_void, cand: *mut c_void) -> Result<bool, SiftError> {
    let mut a = SiftCoreBArgs {
        p0: lead,
        ..SiftCoreBArgs::default()
    };
    let mut b = SiftCoreBArgs {
        p0: cand,
        ..SiftCoreBArgs::default()
    };
    cb_two(TWO_OP_COHORT_ROUTE_INFO, &mut a)?;
    cb_two(TWO_OP_COHORT_ROUTE_INFO, &mut b)?;
    let x = a.p1.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggExt>();
    let y = b.p1.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggExt>();
    if x.is_null() || y.is_null() {
        return Ok(false);
    }
    let route_ok = sift_rs_two_cohort_star_route_ok(
        a.b0,
        b.b0,
        a.u0 as c_int,
        b.u0 as c_int,
        a.b1,
        a.u1 != 0,
        a.i0 as c_int,
        b.b1,
        b.u1 != 0,
        b.i0 as c_int,
    );
    if !route_ok {
        return Ok(false);
    }
    // SAFETY: `x` and `y` are valid non-null `CSiftAggExt`.
    Ok(unsafe { sift_rs_two_cohort_xdims_match(x, y) })
}

fn set_fallback_reason(st: *mut c_void, reason: &core::ffi::CStr) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        p0: st,
        p1: reason.as_ptr().cast_mut().cast::<c_void>(),
        ..SiftCoreBArgs::default()
    };
    cb_two(TWO_OP_SET_FALLBACK_REASON, &mut a)
}

fn bms_add(bms: *mut c_void, member: c_int) -> Result<*mut c_void, SiftError> {
    pg_bms_add(bms, member)
}

fn list_free_ptr(list: *mut c_void) -> Result<(), SiftError> {
    pg_list_free(list)
}

#[allow(clippy::too_many_arguments)]
unsafe fn make_fin_req(
    ctx: &CohortCtx,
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
        st: ctx.st,
        sarms,
        // SAFETY: `arm` is a valid arm index.
        sub_a: unsafe { *ctx.subs.add(arm as usize) },
        css_a: unsafe { *ctx.csss.add(arm as usize) },
        ist_a: unsafe { *ctx.ists.add(arm as usize) },
        hash: ctx.hash,
        afold,
        icx,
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

struct CohortCtx {
    st: *mut c_void,
    estate: *mut c_void,
    subs: *mut *mut c_void,
    csss: *mut *mut c_void,
    ists: *mut *mut c_void,
    plans: *mut c_void,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    hash: *mut c_void,
}

#[allow(clippy::too_many_arguments)]
unsafe fn run_cohorts_inner(
    ctx: &CohortCtx,
    order: &[c_int],
    narms: c_int,
    eligible: *const c_void,
    fold: &mut *mut c_void,
    shared_done: &mut *mut c_void,
    shared_bailed: &mut *mut c_void,
) -> Result<(), SiftError> {
    let narms_u = narms.max(0) as usize;
    let mut cohort_of = vec![-1i32; narms_u];
    let mut cohort_sz = vec![0i32; narms_u];
    let mut part_a = SiftCoreBArgs {
        p0: order.as_ptr().cast_mut().cast::<c_void>(),
        p1: eligible.cast_mut(),
        p2: ctx.csss.cast::<c_void>(),
        p3: ctx.ists.cast::<c_void>(),
        p4: cohort_of.as_mut_ptr().cast::<c_void>(),
        i0: ((order.len() as i64) << 32) | (i64::from(narms) & 0xFFFF_FFFF),
        i1: ((i64::from(ctx.pair_a0)) << 32) | (i64::from(ctx.pair_a1) & 0xFFFF_FFFF),
        u0: cohort_sz.as_mut_ptr() as usize as u64,
        b0: ctx.has_pair,
        ..SiftCoreBArgs::default()
    };
    cb_two(TWO_OP_PARTITION_COHORTS, &mut part_a)?;
    let ncohorts = part_a.i0.max(0) as usize;

    let min_sz: c_int = if narms > 1 { 2 } else { 1 };
    for &sz in cohort_sz.iter().take(ncohorts) {
        let _ = sz;
    }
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
        // SAFETY: `cohort[0]` is a valid arm index in `ists`.
        let ist0 = unsafe { *ctx.ists.add(cohort[0] as usize) };
        if ncohort == 1 {
            let mut sk = SiftCoreBArgs {
                p0: ist0,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_COHORT_SINGLE_SKIP, &mut sk)?;
            if sk.b0 {
                continue;
            }
        }
        // SAFETY: runs one cohort.
        unsafe {
            run_one_cohort(ctx, &cohort, fold, shared_done, shared_bailed)?;
        }
    }
    Ok(())
}

unsafe fn run_one_cohort(
    ctx: &CohortCtx,
    cohort: &[c_int],
    fold: &mut *mut c_void,
    shared_done: &mut *mut c_void,
    shared_bailed: &mut *mut c_void,
) -> Result<(), SiftError> {
    let ncohort = cohort.len();
    let fold_was_null = (*fold).is_null();
    // SAFETY: `cohort[0]` is a valid arm index.
    let ist0 = unsafe { *ctx.ists.add(cohort[0] as usize) };

    let mut r0 = SiftCoreBArgs {
        p0: ist0,
        ..SiftCoreBArgs::default()
    };
    cb_two(TWO_OP_COHORT_ROUTE_INFO, &mut r0)?;
    let mut share_star = r0.b0;
    for &arm in &cohort[1..] {
        if !share_star {
            break;
        }
        // SAFETY: `arm` is a valid arm index.
        let cand = unsafe { *ctx.ists.add(arm as usize) };
        share_star = unsafe { cohort_star_shareable(ist0, cand)? };
    }

    let mut n_opened = 0usize;
    let mut stars_ok = true;
    if share_star {
        n_opened = 1;
        let mut p0_a = SiftCoreBArgs {
            p0: ctx.plans,
            i0: i64::from(cohort[0]),
            ..SiftCoreBArgs::default()
        };
        cb_two(TWO_OP_READ_ARM_GRANS, &mut p0_a)?;
        // p1 = &plans[cohort[0]]
        stars_ok = unsafe { arm_star_open_inner(ist0, p0_a.p1)? };
        for &arm in &cohort[1..] {
            if !stars_ok {
                break;
            }
            // SAFETY: `arm` is valid.
            let ist_i = unsafe { *ctx.ists.add(arm as usize) };
            let mut chk = SiftCoreBArgs {
                p0: ist0,
                p1: ist_i,
                p2: ctx.plans,
                i0: i64::from(arm),
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_TWO_LOOKUP_DIST_OK, &mut chk)?;
            if !chk.b0 {
                stars_ok = false;
            }
        }
    } else {
        for (i, &arm) in cohort.iter().enumerate() {
            // SAFETY: `arm` is valid.
            let ist_a = unsafe { *ctx.ists.add(arm as usize) };
            n_opened = i + 1;
            let mut pa = SiftCoreBArgs {
                p0: ctx.plans,
                i0: i64::from(arm),
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_READ_ARM_GRANS, &mut pa)?;
            let opened = unsafe { arm_star_open_inner(ist_a, pa.p1)? };
            if !opened {
                stars_ok = false;
                break;
            }
            if i > 0 {
                let mut eq = SiftCoreBArgs {
                    p0: ist0,
                    p1: ist_a,
                    ..SiftCoreBArgs::default()
                };
                cb_two(TWO_OP_ROUTERS_EQUAL, &mut eq)?;
                if !eq.b0 {
                    stars_ok = false;
                    break;
                }
            }
        }
    }

    if !stars_ok {
        set_fallback_reason(ctx.st, c"cohort star open or scope router mismatch")?;
        for &arm in cohort[..n_opened].iter().rev() {
            // SAFETY: `arm` is valid.
            let ist_a = unsafe { *ctx.ists.add(arm as usize) };
            let mut cl = SiftCoreBArgs {
                p0: ist_a,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_CLEAR_STAR_AND_CLOSE, &mut cl)?;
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
            let mut ca = SiftCoreBArgs {
                p0: ctx.st,
                p1: cohort_arms,
                p2: cohort_ids,
                i0: i64::from(arm),
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_STREAM_CAN_ADD, &mut ca)?;
            if ca.b0 {
                cohort_arms = ca.p1;
                cohort_ids = ca.p2;
            } else {
                can = false;
            }
        }
        if can {
            let mut ca = SiftCoreBArgs {
                p0: ctx.st,
                p1: cohort_arms,
                i0: ncohort as i64,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_ALLOC_COV, &mut ca)?;
            if ca.b0 {
                cohort_stream_ok = true;
                cov = ca.p2;
            }
        }
        if !cohort_stream_ok {
            list_free_ptr(cohort_arms)?;
            list_free_ptr(cohort_ids)?;
            cohort_arms = ptr::null_mut();
            cohort_ids = ptr::null_mut();
        }
    }

    let sarms = unsafe { pg_alloc_in::<CSiftTwoSharedArm>(ptr::null_mut(), ncohort, 0, true)? };
    let sarms_void = sarms.cast::<c_void>();

    let mut afolds = vec![ptr::null_mut::<c_void>(); ncohort];
    let mut icxs = vec![ptr::null_mut::<c_void>(); ncohort];
    let mut grans0 = vec![0u64; ncohort];
    let mut any_stored = false;

    for (i, &arm) in cohort.iter().enumerate() {
        // SAFETY: `arm` is valid.
        let ist_a = unsafe { *ctx.ists.add(arm as usize) };
        let css_a = unsafe { *ctx.csss.add(arm as usize) };
        let mut ds = SiftCoreBArgs {
            p0: ctx.st,
            i0: i64::from(arm),
            b0: cohort_stream_ok,
            ..SiftCoreBArgs::default()
        };
        cb_two(TWO_OP_ARM_IS_DISJ_STORED, &mut ds)?;
        let disj = ds.b0;
        any_stored |= ds.b1;

        let mut req = CohortPrepReq {
            st: ctx.st,
            sarms: sarms_void,
            fold: *fold,
            hash: ctx.hash,
            cov,
            plans: ctx.plans,
            ist0,
            ist_a,
            css_a,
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
        let mut pa = SiftCoreBArgs {
            p0: (&raw mut req).cast::<c_void>(),
            ..SiftCoreBArgs::default()
        };
        cb_two(TWO_OP_PREPARE_SHARED_ARM, &mut pa)?;
        *fold = req.fold;
        afolds[i] = pa.p0;
        icxs[i] = pa.p1;
        grans0[i] = pa.u0;
    }

    let mut ok_multi = false;
    if !any_stored {
        set_fallback_reason(ctx.st, c"no stored preaggregate arm in cohort")?;
        for i in 0..ncohort {
            // SAFETY: `i < ncohort`.
            unsafe { (*sarms.add(i)).bailed = true };
        }
        for &arm in cohort[..n_opened].iter().rev() {
            // SAFETY: `arm` is valid.
            unsafe { arm_star_close_inner(*ctx.ists.add(arm as usize))? };
        }
    } else {
        let mut rm = SiftCoreBArgs {
            p0: sarms_void,
            p1: ist0,
            p2: ctx.estate,
            i0: ncohort as i64,
            ..SiftCoreBArgs::default()
        };
        let run_res = cb_two(TWO_OP_RUN_MULTI, &mut rm);
        for &arm in cohort[..n_opened].iter().rev() {
            // SAFETY: `arm` is valid; matches PG_FINALLY cleanup on both Ok and Err.
            let _ = unsafe { arm_star_close_inner(*ctx.ists.add(arm as usize)) };
        }
        run_res?;
        ok_multi = rm.b0;
        if !ok_multi && ncohort > 1 {
            set_fallback_reason(ctx.st, c"cohort multi-arm execution returned false")?;
        }
    }

    let mut handled_arr = vec![false; ncohort];
    let mut nstream_arr = vec![false; ncohort];
    let mut bailed_arr = vec![false; ncohort];
    let mut used_fb_arr = vec![false; ncohort];
    let mut has_l0_arr = vec![false; ncohort];
    for i in 0..ncohort {
        // SAFETY: `i < ncohort`.
        let sa = unsafe { &*sarms.add(i) };
        handled_arr[i] = sa.handled;
        nstream_arr[i] = sa.needs_stream;
        bailed_arr[i] = sa.bailed;
        used_fb_arr[i] = sa.used_fallback;
        has_l0_arr[i] = sa.has_l0_overlay;
    }

    let mut stream_pos = [0i32; 32];
    let mut nstream: c_int = 0;
    // SAFETY: slice bounds match `ncohort` and `32`.
    let do_stream = unsafe {
        sift_rs_two_cohort_plan_stream(
            ok_multi,
            cohort_stream_ok,
            ncohort as c_int,
            handled_arr.as_ptr(),
            nstream_arr.as_ptr(),
            stream_pos.as_mut_ptr(),
            32,
            &mut nstream,
        )
    };

    if do_stream {
        let mut added_grans = 0u64;
        let mut added_stored_arms = 0i64;
        let mut stream_arms = ptr::null_mut();
        let mut stream_ids = ptr::null_mut();
        for (i, &arm) in cohort.iter().enumerate() {
            if handled_arr[i] && used_fb_arr[i] {
                set_fallback_reason(ctx.st, c"cohort arm used fallback")?;
            }
            let mut f_req = unsafe {
                make_fin_req(
                    ctx,
                    sarms_void,
                    arm,
                    i,
                    afolds[i],
                    icxs[i],
                    grans0[i],
                    handled_arr[i],
                    has_l0_arr[i],
                    used_fb_arr[i],
                )
            };
            f_req.cohort_arms = cohort_arms;
            f_req.cohort_ids = cohort_ids;
            f_req.stream_arms = stream_arms;
            f_req.stream_ids = stream_ids;
            f_req.needs_stream = nstream_arr[i];
            let mut fa = SiftCoreBArgs {
                p0: (&raw mut f_req).cast::<c_void>(),
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_FINISH_STREAM_ARM, &mut fa)?;
            stream_arms = f_req.stream_arms;
            stream_ids = f_req.stream_ids;
            if handled_arr[i] {
                added_grans += fa.u0;
                added_stored_arms += fa.i0;
            }
        }
        if !cov.is_null() && nstream > 0 && nstream <= 32 {
            // SAFETY: `cov` is a valid `CSiftTwoCoverage`.
            let c = unsafe { &mut *cov.cast::<CSiftTwoCoverage>() };
            let _ = unsafe {
                sift_rs_two_remap_cov_masks(
                    c.entries,
                    c.nentries,
                    stream_pos.as_ptr(),
                    ncohort as c_int,
                    nstream,
                    &mut c.all_arms_mask,
                    &mut c.partial_arms,
                )
            };
        }
        let mut sc = SiftCoreBArgs {
            p0: ctx.st,
            p1: stream_arms,
            p2: stream_ids,
            p3: ctx.hash,
            p4: *fold,
            u0: cov as usize as u64,
            ..SiftCoreBArgs::default()
        };
        cb_two(TWO_OP_STREAM_COV, &mut sc)?;
        let sf = sc.p0;
        if !sf.is_null() {
            *fold = sf;
            let mut ns = SiftCoreBArgs {
                p0: ctx.st,
                u0: added_grans,
                i0: added_stored_arms,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_NOTE_PREAGG_STATS, &mut ns)?;
            for (i, &arm) in cohort.iter().enumerate() {
                if handled_arr[i] {
                    *shared_done = bms_add(*shared_done, arm)?;
                } else if bailed_arr[i] {
                    *shared_bailed = bms_add(*shared_bailed, arm)?;
                }
            }
        } else {
            set_fallback_reason(ctx.st, c"cohort coverage stream failed")?;
            let mut df = SiftCoreBArgs {
                p0: ctx.st,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_DROP_FOLD, &mut df)?;
            *fold = df.p0;
            for &arm in cohort {
                *shared_bailed = bms_add(*shared_bailed, arm)?;
            }
        }
        list_free_ptr(stream_arms)?;
        list_free_ptr(stream_ids)?;
    } else {
        let mut all_handled_disj = true;
        let mut any_bailed = false;
        let mut any_non_disj_ok = false;
        let mut n_handled: c_int = 0;
        for (i, &arm) in cohort.iter().enumerate() {
            let mut ds = SiftCoreBArgs {
                p0: ctx.st,
                i0: i64::from(arm),
                b0: cohort_stream_ok,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_ARM_IS_DISJ_STORED, &mut ds)?;
            let disj = ds.b0;
            let is_disj_member = ds.u0 != 0;
            let arm_ok = ok_multi && handled_arr[i];
            if arm_ok {
                if used_fb_arr[i] {
                    set_fallback_reason(ctx.st, c"cohort arm used fallback")?;
                }
                n_handled += 1;
                all_handled_disj &= is_disj_member;
                if !disj {
                    any_non_disj_ok = true;
                }
                *shared_done = bms_add(*shared_done, arm)?;
            } else if bailed_arr[i] {
                any_bailed = true;
                set_fallback_reason(ctx.st, c"cohort arm bailed in shared run")?;
                *shared_bailed = bms_add(*shared_bailed, arm)?;
            }
            let mut f_req = unsafe {
                make_fin_req(
                    ctx,
                    sarms_void,
                    arm,
                    i,
                    afolds[i],
                    icxs[i],
                    grans0[i],
                    arm_ok,
                    has_l0_arr[i],
                    used_fb_arr[i],
                )
            };
            f_req.disj = disj;
            let mut fa = SiftCoreBArgs {
                p0: (&raw mut f_req).cast::<c_void>(),
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_FINISH_NONSTREAM_ARM, &mut fa)?;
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
            let mut df = SiftCoreBArgs {
                p0: ctx.st,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_DROP_FOLD, &mut df)?;
            *fold = df.p0;
        } else if act == 2 {
            let mut cf = SiftCoreBArgs {
                p0: ctx.st,
                p1: *fold,
                ..SiftCoreBArgs::default()
            };
            cb_two(TWO_OP_COMMIT_MAIN_FOLD, &mut cf)?;
            *fold = ptr::null_mut();
        }
    }

    list_free_ptr(cohort_arms)?;
    list_free_ptr(cohort_ids)?;
    // SAFETY: `sarms` was allocated by `pg_alloc_in`.
    unsafe { crate::c_host::sift_host_free(sarms_void) };
    Ok(())
}

/// Request block passed to `TWO_OP_PREPARE_SHARED_ARM`.
#[repr(C)]
pub(crate) struct CohortPrepReq {
    pub st: *mut c_void,
    pub sarms: *mut c_void,
    pub fold: *mut c_void,
    pub hash: *mut c_void,
    pub cov: *mut c_void,
    pub plans: *mut c_void,
    pub ist0: *mut c_void,
    pub ist_a: *mut c_void,
    pub css_a: *mut c_void,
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

/// Request block passed to `TWO_OP_FINISH_{STREAM,NONSTREAM}_ARM`.
#[repr(C)]
pub(crate) struct CohortFinReq {
    pub st: *mut c_void,
    pub sarms: *mut c_void,
    pub sub_a: *mut c_void,
    pub css_a: *mut c_void,
    pub ist_a: *mut c_void,
    pub hash: *mut c_void,
    pub afold: *mut c_void,
    pub icx: *mut c_void,
    pub cohort_arms: *mut c_void,
    pub cohort_ids: *mut c_void,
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

/// Executes shared preaggregate cohorts for a two-level aggregate (`sift_two_run_preagg_cohorts`).
///
/// # Safety
/// All pointers and slice lengths must satisfy `agg/two/exec_int.h`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_two_run_preagg_cohorts(
    st: *mut c_void,
    estate: *mut c_void,
    order: *const c_int,
    nord: c_int,
    narms: c_int,
    eligible: *const c_void,
    subs: *mut *mut c_void,
    csss: *mut *mut c_void,
    ists: *mut *mut c_void,
    plans: *mut c_void,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    hash: *mut c_void,
    fold_io: *mut *mut c_void,
    shared_done_io: *mut *mut c_void,
    shared_bailed_io: *mut *mut c_void,
) {
    // SAFETY: runs under `pg_rs_call`; all PG calls execute inside `SIFT_HOST_TRY`.
    pg_run_void(|| unsafe {
        let ord_slice = crate::guard::opt_slice(order, nord.max(0) as usize);
        let mut fold = *fold_io;
        let mut done = *shared_done_io;
        let mut bailed = *shared_bailed_io;
        let ctx = CohortCtx {
            st,
            estate,
            subs,
            csss,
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
