//! C-ABI FFI bridge for `sift_f2_manifest::plan_cache::PlanCardLifecycle`.
//!
//! Exposes a single-threaded per-backend `PlanCardLifecycle` state machine to
//! `src/col/f2/cache.c` and `src/col/f2/cache_views.c`. Every transition drops
//! its `RefCell` borrow BEFORE returning explicit `CPlanCtxAction` operations,
//! so host `sift_cache_adopt_in` / `sift_cache_delete_context` calls (and any
//! re-entrant `MemoryContextCallback` or PG `ERROR` longjmp) never observe an
//! active Rust borrow.

use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;

use sift_f2_manifest::plan_cache::{CtxAction, CtxId, PlanCardLifecycle, SnapId, SnapViewState};

/// Action kind matching `SIFT_PLAN_ACT_ADOPT_IN` in `src/col/f2/cache_int.h`.
pub const SIFT_PLAN_ACT_ADOPT_IN: u8 = 1;
/// Action kind matching `SIFT_PLAN_ACT_DELETE_CX` in `src/col/f2/cache_int.h`.
pub const SIFT_PLAN_ACT_DELETE_CX: u8 = 2;

/// C-ABI host allocator action mirroring `SiftPlanCtxAction` (`src/col/f2/cache_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CPlanCtxAction {
    pub kind: u8,
    pub child: *mut c_void,
    pub parent: *mut c_void,
}

impl From<CtxAction> for CPlanCtxAction {
    fn from(act: CtxAction) -> Self {
        match act {
            CtxAction::AdoptInto { child, parent } => Self {
                kind: SIFT_PLAN_ACT_ADOPT_IN,
                child: child.0 as *mut c_void,
                parent: parent.0 as *mut c_void,
            },
            CtxAction::DeleteContext(id) => Self {
                kind: SIFT_PLAN_ACT_DELETE_CX,
                child: id.0 as *mut c_void,
                parent: ptr::null_mut(),
            },
        }
    }
}

/// C-ABI mirrored snapshot state matching `SiftPlanViewState` (`src/col/f2/cache_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CPlanViewState {
    pub pins: u32,
    pub retired: bool,
    pub card_cx: *mut c_void,
    pub first_retired_card: *mut c_void,
}

impl From<SnapViewState> for CPlanViewState {
    fn from(st: SnapViewState) -> Self {
        Self {
            pins: st.pins,
            retired: st.retired,
            card_cx: st.card_cx.map_or(ptr::null_mut(), |c| c.0 as *mut c_void),
            first_retired_card: st
                .first_retired_card
                .map_or(ptr::null_mut(), |c| c.0 as *mut c_void),
        }
    }
}

thread_local! {
    static PLAN_LIFECYCLE: RefCell<PlanCardLifecycle> = RefCell::new(PlanCardLifecycle::new());
    static OVERFLOW_ACTIONS: RefCell<Vec<CtxAction>> = const { RefCell::new(Vec::new()) };
}

fn ptr_to_ctx(p: *mut c_void) -> Option<CtxId> {
    if p.is_null() {
        None
    } else {
        Some(CtxId(p as usize))
    }
}

/// # Safety
/// `out` must be null or a valid writable pointer.
unsafe fn write_bool(out: *mut bool, val: bool) {
    if !out.is_null() {
        // SAFETY: caller guarantees `out` is a valid writable `bool` pointer when non-null.
        unsafe {
            *out = val;
        }
    }
}

/// # Safety
/// `out` must be null or a valid writable pointer.
unsafe fn write_state(out: *mut CPlanViewState, st: SnapViewState) {
    if !out.is_null() {
        // SAFETY: caller guarantees `out` is a valid writable `CPlanViewState` pointer when non-null.
        unsafe {
            *out = CPlanViewState::from(st);
        }
    }
}

/// # Safety
/// `out` must be null or point to `cap` writable `CPlanCtxAction` elements;
/// `more_out` must be null or a valid writable `bool` pointer.
unsafe fn write_actions(
    actions: Vec<CtxAction>,
    out: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    let take = if out.is_null() {
        0
    } else {
        actions.len().min(cap)
    };
    for (i, act) in actions.iter().take(take).enumerate() {
        // SAFETY: caller guarantees `out` points to `cap` writable elements and `i < take <= cap`.
        unsafe {
            out.add(i).write(CPlanCtxAction::from(*act));
        }
    }
    let has_more = actions.len() > take;
    if has_more {
        OVERFLOW_ACTIONS.with(|cell| {
            let mut stack = cell.borrow_mut();
            for act in actions.into_iter().skip(take).rev() {
                stack.push(act);
            }
        });
    }
    // SAFETY: `more_out` validity is guaranteed by caller precondition.
    unsafe {
        write_bool(more_out, has_more);
    }
    take
}

/// # Safety
/// `state_out` must be null or a valid writable `CPlanViewState` pointer.
unsafe fn apply_state_op(
    state_out: *mut CPlanViewState,
    op: impl FnOnce(&mut PlanCardLifecycle) -> Option<SnapViewState>,
) -> bool {
    let res = PLAN_LIFECYCLE.with(|cell| op(&mut cell.borrow_mut()));
    if let Some(st) = res {
        // SAFETY: `state_out` validity is guaranteed by caller precondition.
        unsafe {
            write_state(state_out, st);
        }
        true
    } else {
        false
    }
}

/// Registers a snapshot's `MemoryContext` and returns its non-zero opaque `SnapId`.
///
/// # Safety
/// `snap_cx` must be a non-null host context handle (or null, which returns `0`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_register(snap_cx: *mut c_void) -> u64 {
    let Some(cx_id) = ptr_to_ctx(snap_cx) else {
        return 0;
    };
    PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().register_snapshot(cx_id).0)
}

/// Increments the pin count for `snap_id`.
///
/// # Safety
/// `state_out` must be null or a valid writable `CPlanViewState` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_pin(
    snap_id: u64,
    state_out: *mut CPlanViewState,
) -> bool {
    // SAFETY: `state_out` validity is guaranteed by caller precondition.
    unsafe { apply_state_op(state_out, |lc| lc.pin(SnapId(snap_id))) }
}

/// Decrements the pin count for `snap_id` and returns host context actions to apply.
///
/// # Safety
/// Pointer outputs must be null or valid writable pointers; `acts` must hold `cap` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_unpin(
    snap_id: u64,
    deleted_out: *mut bool,
    became_unpinned_live_out: *mut bool,
    state_out: *mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    let res = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().unpin(SnapId(snap_id)));
    // SAFETY: all out-pointers satisfy caller preconditions.
    unsafe {
        write_bool(deleted_out, res.deleted);
        write_bool(became_unpinned_live_out, res.became_unpinned_live);
        write_state(state_out, res.state);
        write_actions(res.actions, acts, cap, more_out)
    }
}

/// Marks `snap_id` live in the cache.
///
/// # Safety
/// `state_out` must be null or a valid writable `CPlanViewState` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_mark_live(
    snap_id: u64,
    state_out: *mut CPlanViewState,
) -> bool {
    // SAFETY: `state_out` validity is guaranteed by caller precondition.
    unsafe { apply_state_op(state_out, |lc| lc.mark_live(SnapId(snap_id))) }
}

/// Marks `snap_id` temporarily unlinked while refreshing in place.
///
/// # Safety
/// `state_out` must be null or a valid writable `CPlanViewState` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_unlink_for_refresh(
    snap_id: u64,
    state_out: *mut CPlanViewState,
) -> bool {
    // SAFETY: `state_out` validity is guaranteed by caller precondition.
    unsafe { apply_state_op(state_out, |lc| lc.unlink_for_refresh(SnapId(snap_id))) }
}

/// Marks `snap_id` private to the caller's statement `MemoryContext` without deleting it.
///
/// # Safety
/// `state_out` must be null or a valid writable `CPlanViewState` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_mark_private(
    snap_id: u64,
    drop_temp_pin: bool,
    state_out: *mut CPlanViewState,
) -> bool {
    // SAFETY: `state_out` validity is guaranteed by caller precondition.
    unsafe {
        apply_state_op(state_out, |lc| {
            lc.mark_private(SnapId(snap_id), drop_temp_pin)
        })
    }
}

/// Retires `snap_id`, deferring deletion if pinned or emitting `DeleteContext` actions if unpinned.
///
/// # Safety
/// Pointer outputs must be null or valid writable pointers; `acts` must hold `cap` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_retire(
    snap_id: u64,
    deleted_out: *mut bool,
    still_pinned_out: *mut bool,
    state_out: *mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    let res = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().retire(SnapId(snap_id)));
    // SAFETY: all out-pointers satisfy caller preconditions.
    unsafe {
        write_bool(deleted_out, res.deleted);
        write_bool(still_pinned_out, res.still_pinned);
        write_state(state_out, res.state);
        write_actions(res.actions, acts, cap, more_out)
    }
}

/// Replaces `snap_id`'s `card_cx` (or drops it when `new_card_cx` is null).
///
/// # Safety
/// `state_out`, `acts`, and `more_out` must be null or valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_replace_card(
    snap_id: u64,
    new_card_cx: *mut c_void,
    state_out: *mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    let (st, actions) = PLAN_LIFECYCLE.with(|cell| {
        cell.borrow_mut()
            .replace_card(SnapId(snap_id), ptr_to_ctx(new_card_cx))
    });
    // SAFETY: all out-pointers satisfy caller preconditions.
    unsafe {
        write_state(state_out, st);
        write_actions(actions, acts, cap, more_out)
    }
}

/// Shares `from_snap_id`'s `card_cx` with `to_snap_id`, reparenting under `shared_parent`.
///
/// # Safety
/// `to_state_out`, `acts`, and `more_out` must be null or valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_share_card(
    from_snap_id: u64,
    to_snap_id: u64,
    shared_parent: *mut c_void,
    to_state_out: *mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    let Some(parent_id) = ptr_to_ctx(shared_parent) else {
        // SAFETY: `more_out` validity is guaranteed by caller precondition.
        unsafe {
            write_bool(more_out, false);
        }
        return 0;
    };
    let (st, actions) = PLAN_LIFECYCLE.with(|cell| {
        cell.borrow_mut()
            .share_card(SnapId(from_snap_id), SnapId(to_snap_id), parent_id)
    });
    // SAFETY: all out-pointers satisfy caller preconditions.
    unsafe {
        write_state(to_state_out, st);
        write_actions(actions, acts, cap, more_out)
    }
}

/// Handles external host teardown of `snap_id`'s memory context (`MemoryContextCallback`).
///
/// # Safety
/// `acts` must be null or point to `cap` writable elements; `more_out` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_on_context_deleted(
    snap_id: u64,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    let actions = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().on_context_deleted(SnapId(snap_id)));
    // SAFETY: all out-pointers satisfy caller preconditions.
    unsafe { write_actions(actions, acts, cap, more_out) }
}

/// Drains overflowed actions when a prior transition returned `*more_out == true`.
///
/// # Safety
/// `acts` must be null or point to `cap` writable elements; `more_out` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_cache_drain_actions(
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    let mut batch = Vec::new();
    let mut has_more = false;
    OVERFLOW_ACTIONS.with(|cell| {
        let mut stack = cell.borrow_mut();
        let n = if acts.is_null() {
            0
        } else {
            stack.len().min(cap)
        };
        for _ in 0..n {
            if let Some(act) = stack.pop() {
                batch.push(act);
            }
        }
        has_more = !stack.is_empty();
    });
    for (i, act) in batch.iter().enumerate() {
        // SAFETY: caller guarantees `acts` points to `cap` writable elements and `i < batch.len() <= cap`.
        unsafe {
            acts.add(i).write(CPlanCtxAction::from(*act));
        }
    }
    // SAFETY: `more_out` validity is guaranteed by caller precondition.
    unsafe {
        write_bool(more_out, has_more);
    }
    batch.len()
}

/// Returns `true` if `snap_id` currently has `pins > 0`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_plan_cache_is_pinned(snap_id: u64) -> bool {
    PLAN_LIFECYCLE.with(|cell| cell.borrow().is_pinned(SnapId(snap_id)))
}

/// Returns `true` if `snap_id` is retired (or no longer tracked).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_plan_cache_is_retired(snap_id: u64) -> bool {
    PLAN_LIFECYCLE.with(|cell| cell.borrow().is_retired(SnapId(snap_id)))
}
