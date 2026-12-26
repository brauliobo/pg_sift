//! Direct Rust implementations of Top-N tournament (`sift_tourn_*`, `agg/topn/tourn.h`).

use core::ffi::c_void;
use core::ptr;

use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::host::{
    sift_rs_tourn_create, sift_rs_tourn_drop, sift_rs_tourn_expand_end, sift_rs_tourn_finish,
    sift_rs_tourn_merge, sift_rs_tourn_next, sift_rs_tourn_offer, sift_rs_tourn_page_frontier,
    sift_rs_tourn_pop_step, sift_rs_tourn_progress, sift_rs_tourn_push, sift_rs_tourn_rewind,
    sift_rs_tourn_stats, sift_rs_tourn_theta,
};
use crate::shared::plan_order_tournament::SiftRsTournament;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_core::sys::runtime::shm_morsel::CMorselQueue;
use sift_pg_core::sys::runtime::shm_morsel::{sift_morsel_theta_load, sift_morsel_theta_raise};
use sift_planner::tourn_sched::{
    SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournSpec, SiftTournStats,
};

use crate::abi::core_args::{CB_TOURN_OPS_CALL, CB_TOURN_PROGRESS, SiftCoreBArgs, cb_core};
use crate::common::{alloc_owned_wrapper, pg_run_void};
use crate::pg::externs::sift_rs_owned_drop;

// ============================================================================
// 5. Top-N tournament (`agg/topn/tourn.h`)
// ============================================================================

#[repr(C)]
#[derive(Debug)]
pub struct CSiftTournament {
    pub own: *mut c_void,
    pub rs: *mut SiftRsTournament,
    pub queue: *mut CMorselQueue,
}

#[inline]
fn tourn_progress_op(kind: u64, v0: u64, v1: u64) {
    let mut a = SiftCoreBArgs {
        u0: kind,
        u1: v0,
        u2: v1,
        ..SiftCoreBArgs::default()
    };
    let _ = cb_core(CB_TOURN_PROGRESS, &mut a);
}

/// Creates a `SiftTournament` owned by `cxt` (`sift_tourn_create`).
///
/// # Safety
/// `cxt`, `spec`, and optional `queue` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_create(
    cxt: *mut c_void,
    spec: *const SiftTournSpec,
    max_bytes: u64,
    queue: *mut CMorselQueue,
) -> *mut CSiftTournament {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut rs = ptr::null_mut();
        let mut inner_eb = sift_abi::SiftErrBuf::zeroed();
        let st = sift_rs_tourn_create(spec, max_bytes, &mut rs, &mut inner_eb);
        if !st.is_ok() {
            return Err(SiftError::from_err_buf(st, &inner_eb));
        }
        let t =
            alloc_owned_wrapper::<CSiftTournament, SiftRsTournament>(cxt, rs, sift_rs_tourn_drop)?;
        (*t).queue = queue;
        out = t;
        Ok(())
    });
    out
}

/// Drops and frees `t` (`sift_tourn_free`).
///
/// # Safety
/// `t` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_free(t: *mut CSiftTournament) {
    if t.is_null() {
        return;
    }
    // SAFETY: `t` was allocated by `alloc_owned_wrapper`.
    unsafe {
        sift_rs_owned_drop((*t).own);
        sift_host_free(t.cast::<c_void>());
    }
}

/// Returns mutable pointer to `SiftTournStats` (`sift_tourn_stats`).
///
/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_stats(t: *mut CSiftTournament) -> *mut SiftTournStats {
    // SAFETY: `t` is valid.
    unsafe { sift_rs_tourn_stats((*t).rs) }
}

/// Enables paged frontier mode (`sift_tourn_page_frontier`).
///
/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_page_frontier(t: *mut CSiftTournament, capacity: u32) {
    tourn_progress_op(1, 0, 0);
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tourn_page_frontier((*t).rs, capacity, eb)
        });
    }
}

/// Queues a unit token into the tournament frontier (`sift_tourn_push`).
///
/// # Safety
/// `t`, `k0`, and optional `k1` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_push(
    t: *mut CSiftTournament,
    kind: u32,
    part_slot: u32,
    local_g: u32,
    part_idx: u32,
    k0: *const SiftTournBound,
    k1: *const SiftTournBound,
) -> bool {
    // SAFETY: `t` and optional `queue` are valid.
    let shared = unsafe {
        if (*t).queue.is_null() {
            0
        } else {
            sift_morsel_theta_load((*t).queue)
        }
    };
    let mut accepted = false;
    let mut tokens = 0u32;
    tourn_progress_op(2, 0, 0);
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tourn_push(
                (*t).rs,
                kind as u8,
                part_slot,
                local_g,
                part_idx,
                k0,
                k1,
                shared,
                &mut accepted,
                &mut tokens,
                eb,
            )
        });
    }
    if accepted {
        tourn_progress_op(3, u64::from(tokens), 0);
    }
    accepted
}

/// Offers a candidate winner row (`sift_tourn_offer`).
///
/// # Safety
/// `t` and `row` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_offer(
    t: *mut CSiftTournament,
    row: *const SiftTopNWinRow,
) -> bool {
    let mut accepted = false;
    let mut pub_theta = 0u64;
    let mut win_added = false;
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tourn_offer(
                (*t).rs,
                row,
                &mut accepted,
                &mut pub_theta,
                &mut win_added,
                eb,
            )
        });
    }
    if win_added {
        tourn_progress_op(4, 0, 0);
    }
    // SAFETY: `t` and optional `queue` are valid.
    unsafe {
        if pub_theta != 0 && !(*t).queue.is_null() {
            sift_morsel_theta_raise((*t).queue, pub_theta);
        }
    }
    accepted
}

/// Returns current worst-winner threshold (`sift_tourn_theta`).
///
/// # Safety
/// `t`, `key0`, and `null0` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_theta(
    t: *const CSiftTournament,
    key0: *mut i64,
    null0: *mut bool,
) -> bool {
    // SAFETY: `t`, `key0`, and `null0` are valid.
    unsafe { sift_rs_tourn_theta((*t).rs, key0, null0) }
}

/// Merges winners from `src` into `dst` (`sift_tourn_merge`).
///
/// # Safety
/// `dst` and `src` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_merge(dst: *mut CSiftTournament, src: *const CSiftTournament) {
    let mut pub_theta = 0u64;
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tourn_merge((*dst).rs, (*src).rs, &mut pub_theta, eb)
        });
        if pub_theta != 0 && !(*dst).queue.is_null() {
            sift_morsel_theta_raise((*dst).queue, pub_theta);
        }
    }
}

/// Rewinds output cursor by `skip` rows (`sift_tourn_rewind`).
///
/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_rewind(t: *mut CSiftTournament, skip: u64) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tourn_rewind((*t).rs, skip, eb)
        })
    };
}

/// Finalizes winners for emission (`sift_tourn_finish`).
///
/// # Safety
/// `t` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_finish(t: *mut CSiftTournament) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_tourn_finish((*t).rs, eb)) };
}

/// Reads next winning row (`sift_tourn_next`).
///
/// # Safety
/// `t` and `row` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_next(
    t: *mut CSiftTournament,
    row: *mut SiftTopNWinRow,
) -> bool {
    let mut has_row = false;
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_tourn_next((*t).rs, row, &mut has_row, eb)
        });
    }
    has_row
}

unsafe fn tourn_step_inner(
    t: *mut CSiftTournament,
    ops: *const c_void,
    src: *mut c_void,
) -> Result<bool, SiftError> {
    // SAFETY: `t` and optional `queue` are valid.
    let shared = unsafe {
        if (*t).queue.is_null() {
            0
        } else {
            sift_morsel_theta_load((*t).queue)
        }
    };
    let mut tok = SiftTopNSchedTok {
        best_val: 0,
        best_tie: 0,
        part_slot: 0,
        local_g: 0,
        part_idx: 0,
        kind: 0,
        null_prio: 0,
        tie_prio: 0,
        pad: 0,
    };
    let mut saved_base = 0u32;
    // SAFETY: `t` is valid.
    let act = unsafe { sift_rs_tourn_pop_step((*t).rs, shared, &mut tok, &mut saved_base) };
    match act {
        0 => Ok(false),
        1 => Ok(true),
        2 => {
            let mut a = SiftCoreBArgs {
                p0: ops.cast_mut(),
                p1: src,
                p2: t.cast::<c_void>(),
                p3: (&raw mut tok).cast::<c_void>(),
                u0: 1,
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_TOURN_OPS_CALL, &mut a)?;
            // SAFETY: `t` is valid.
            unsafe { sift_rs_tourn_expand_end((*t).rs, saved_base) };
            Ok(true)
        }
        _ => {
            if act == 3 {
                let mut a = SiftCoreBArgs {
                    p0: ops.cast_mut(),
                    p1: src,
                    p2: t.cast::<c_void>(),
                    p3: (&raw mut tok).cast::<c_void>(),
                    u0: 2,
                    ..SiftCoreBArgs::default()
                };
                cb_core(CB_TOURN_OPS_CALL, &mut a)?;
            }
            let mut a = SiftCoreBArgs {
                p0: ops.cast_mut(),
                p1: src,
                p2: t.cast::<c_void>(),
                p3: (&raw mut tok).cast::<c_void>(),
                u0: 3,
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_TOURN_OPS_CALL, &mut a)?;
            Ok(true)
        }
    }
}

/// Pops and executes one tournament step (`sift_tourn_step`).
///
/// # Safety
/// `t`, `ops`, and `src` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_step(
    t: *mut CSiftTournament,
    ops: *const c_void,
    src: *mut c_void,
) -> bool {
    let mut more = false;
    // SAFETY: runs under `pg_rs_call`; ops callbacks run inside `SIFT_HOST_TRY`.
    pg_run_void(|| unsafe {
        more = tourn_step_inner(t, ops, src)?;
        Ok(())
    });
    more
}

/// Runs the tournament loop to completion (`sift_tourn_run`).
///
/// # Safety
/// `t`, `ops`, and `src` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tourn_run(
    t: *mut CSiftTournament,
    ops: *const c_void,
    src: *mut c_void,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut tokens = 0u32;
        let mut winners = 0u32;
        sift_rs_tourn_progress((*t).rs, &mut tokens, &mut winners);
        tourn_progress_op(5, u64::from(winners), 0);
        while tourn_step_inner(t, ops, src)? {
            sift_rs_tourn_progress((*t).rs, &mut tokens, &mut winners);
            tourn_progress_op(6, u64::from(tokens), u64::from(winners));
        }
        sift_rs_tourn_progress((*t).rs, &mut tokens, &mut winners);
        tourn_progress_op(3, u64::from(tokens), 0);
        Ok(())
    });
}
