use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_f2_manifest::plan_cache::{CtxAction, CtxId, PlanCardLifecycle, SnapId, SnapViewState};
pub const SIFT_PLAN_ACT_ADOPT_IN: u8 = 1;
pub const SIFT_PLAN_ACT_DELETE_CX: u8 = 2;
/// C-ABI host allocator action mirroring `SiftPlanCtxAction` (`src/col/f2/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct CPlanCtxAction {
    pub kind: u8,
    pub child: *mut c_void,
    pub parent: *mut sift_abi::HostMemCtx,
}
impl From<CtxAction> for CPlanCtxAction {
    fn from(act: CtxAction) -> Self {
        match act {
            CtxAction::AdoptInto { child, parent } => Self {
                kind: SIFT_PLAN_ACT_ADOPT_IN,
                child: child.0 as *mut c_void,
                parent: parent.0 as *mut sift_abi::HostMemCtx,
            },
            CtxAction::DeleteContext(id) => Self {
                kind: SIFT_PLAN_ACT_DELETE_CX,
                child: id.0 as *mut c_void,
                parent: ptr::null_mut(),
            },
        }
    }
}
/// C-ABI mirrored snapshot state matching `SiftPlanViewState` (`src/col/f2/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CPlanViewState {
    pub pins: u32,
    pub retired: bool,
    pub card_cx: *mut sift_abi::HostMemCtx,
    pub first_retired_card: *mut c_void,
}
impl From<SnapViewState> for CPlanViewState {
    fn from(st: SnapViewState) -> Self {
        Self {
            pins: st.pins,
            retired: st.retired,
            card_cx: st
                .card_cx
                .map_or(ptr::null_mut(), |c| c.0 as *mut sift_abi::HostMemCtx),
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
unsafe fn write_bool(out: *mut bool, val: bool) {
    if !out.is_null() {
        unsafe { *out = val };
    }
}
unsafe fn write_state(out: *mut CPlanViewState, st: SnapViewState) {
    if !out.is_null() {
        unsafe { *out = CPlanViewState::from(st) };
    }
}
unsafe fn write_actions(
    actions: Vec<CtxAction>,
    out: *mut CPlanCtxAction,
    cap: usize,
    more_out: *mut bool,
) -> usize {
    unsafe {
        let take = if out.is_null() {
            0
        } else {
            actions.len().min(cap)
        };
        for (i, act) in actions.iter().take(take).enumerate() {
            out.add(i).write(CPlanCtxAction::from(*act));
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
        write_bool(more_out, has_more);
        take
    }
}
unsafe fn apply_state_op(
    state_out: *mut CPlanViewState,
    op: impl FnOnce(&mut PlanCardLifecycle) -> Option<SnapViewState>,
) -> bool {
    let res = PLAN_LIFECYCLE.with(|cell| op(&mut cell.borrow_mut()));
    if let Some(st) = res {
        unsafe { write_state(state_out, st) };
        true
    } else {
        false
    }
}
pub unsafe fn sift_rs_plan_cache_register(snap_cx: *mut sift_abi::HostMemCtx) -> u64 {
    let Some(cx_id) = ptr_to_ctx(snap_cx.cast()) else {
        return 0;
    };
    PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().register_snapshot(cx_id).0)
}
pub unsafe fn sift_rs_plan_cache_pin(snap_id: u64, state_out: &mut CPlanViewState) -> bool {
    unsafe { apply_state_op(state_out, |lc| lc.pin(SnapId(snap_id))) }
}
pub unsafe fn sift_rs_plan_cache_unpin(
    snap_id: u64,
    deleted_out: &mut bool,
    became_unpinned_live_out: &mut bool,
    state_out: &mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: &mut bool,
) -> usize {
    let res = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().unpin(SnapId(snap_id)));
    unsafe {
        write_bool(deleted_out, res.deleted);
        write_bool(became_unpinned_live_out, res.became_unpinned_live);
        write_state(state_out, res.state);
        write_actions(res.actions, acts, cap, more_out)
    }
}
pub unsafe fn sift_rs_plan_cache_mark_live(snap_id: u64, state_out: &mut CPlanViewState) -> bool {
    unsafe { apply_state_op(state_out, |lc| lc.mark_live(SnapId(snap_id))) }
}
pub unsafe fn sift_rs_plan_cache_unlink_for_refresh(
    snap_id: u64,
    state_out: &mut CPlanViewState,
) -> bool {
    unsafe { apply_state_op(state_out, |lc| lc.unlink_for_refresh(SnapId(snap_id))) }
}
pub unsafe fn sift_rs_plan_cache_mark_private(
    snap_id: u64,
    drop_temp_pin: bool,
    state_out: &mut CPlanViewState,
) -> bool {
    unsafe {
        apply_state_op(state_out, |lc| {
            lc.mark_private(SnapId(snap_id), drop_temp_pin)
        })
    }
}
pub unsafe fn sift_rs_plan_cache_retire(
    snap_id: u64,
    deleted_out: &mut bool,
    still_pinned_out: &mut bool,
    state_out: &mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: &mut bool,
) -> usize {
    let res = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().retire(SnapId(snap_id)));
    unsafe {
        write_bool(deleted_out, res.deleted);
        write_bool(still_pinned_out, res.still_pinned);
        write_state(state_out, res.state);
        write_actions(res.actions, acts, cap, more_out)
    }
}
pub unsafe fn sift_rs_plan_cache_replace_card(
    snap_id: u64,
    new_card_cx: *mut sift_abi::HostMemCtx,
    state_out: &mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: &mut bool,
) -> usize {
    let (st, actions) = PLAN_LIFECYCLE.with(|cell| {
        cell.borrow_mut()
            .replace_card(SnapId(snap_id), ptr_to_ctx(new_card_cx.cast()))
    });
    unsafe {
        write_state(state_out, st);
        write_actions(actions, acts, cap, more_out)
    }
}
pub unsafe fn sift_rs_plan_cache_share_card(
    from_snap_id: u64,
    to_snap_id: u64,
    shared_parent: *mut sift_abi::HostMemCtx,
    to_state_out: &mut CPlanViewState,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: &mut bool,
) -> usize {
    unsafe {
        let Some(parent_id) = ptr_to_ctx(shared_parent.cast()) else {
            write_bool(more_out, false);
            return 0;
        };
        let (st, actions) = PLAN_LIFECYCLE.with(|cell| {
            cell.borrow_mut()
                .share_card(SnapId(from_snap_id), SnapId(to_snap_id), parent_id)
        });
        write_state(to_state_out, st);
        write_actions(actions, acts, cap, more_out)
    }
}
pub unsafe fn sift_rs_plan_cache_on_context_deleted(
    snap_id: u64,
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: &mut bool,
) -> usize {
    let actions = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().on_context_deleted(SnapId(snap_id)));
    unsafe { write_actions(actions, acts, cap, more_out) }
}
pub unsafe fn sift_rs_plan_cache_drain_actions(
    acts: *mut CPlanCtxAction,
    cap: usize,
    more_out: &mut bool,
) -> usize {
    unsafe {
        let (mut batch, mut has_more) = (Vec::new(), false);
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
            acts.add(i).write(CPlanCtxAction::from(*act));
        }
        write_bool(more_out, has_more);
        batch.len()
    }
}
pub fn sift_rs_plan_cache_is_pinned(snap_id: u64) -> bool {
    PLAN_LIFECYCLE.with(|cell| cell.borrow().is_pinned(SnapId(snap_id)))
}
pub fn sift_rs_plan_cache_is_retired(snap_id: u64) -> bool {
    PLAN_LIFECYCLE.with(|cell| cell.borrow().is_retired(SnapId(snap_id)))
}
