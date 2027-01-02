use core::cell::RefCell;
use core::ffi::c_void;
use core::ptr;
use sift_f2_manifest::plan_cache::{CtxAction, CtxId, PlanCardLifecycle, SnapId, SnapViewState};
use sift_pg_base::pg::McxtRef;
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
                child: (child.0 as *mut u8).cast(),
                parent: parent.0 as *mut sift_abi::HostMemCtx,
            },
            CtxAction::DeleteContext(id) => {
                Self { kind: SIFT_PLAN_ACT_DELETE_CX, child: (id.0 as *mut u8).cast(), parent: ptr::null_mut() }
            }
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
            card_cx: st.card_cx.map_or(ptr::null_mut(), |c| c.0 as *mut sift_abi::HostMemCtx),
            first_retired_card: st.first_retired_card.map_or(ptr::null_mut(), |c| (c.0 as *mut u8).cast()),
        }
    }
}
sift_pg_base::pg_backend_local! {
    static PLAN_LIFECYCLE: RefCell<PlanCardLifecycle> = RefCell::new(PlanCardLifecycle::new());
    static OVERFLOW_ACTIONS: RefCell<Vec<CtxAction>> = const { RefCell::new(Vec::new()) };
}
fn ctx_id(cx: McxtRef<'_>) -> CtxId {
    CtxId(cx.as_ptr() as usize)
}
fn write_actions(actions: Vec<CtxAction>, out: &mut [CPlanCtxAction], more_out: &mut bool) -> usize {
    let take = actions.len().min(out.len());
    let mut actions = actions.into_iter();
    for (dst, action) in out.iter_mut().zip(&mut actions) {
        *dst = action.into();
    }
    *more_out = !actions.as_slice().is_empty();
    if *more_out {
        OVERFLOW_ACTIONS.with(|cell| cell.borrow_mut().extend(actions.rev()));
    }
    take
}
fn apply_state_op(
    state_out: &mut CPlanViewState,
    op: impl FnOnce(&mut PlanCardLifecycle) -> Option<SnapViewState>,
) -> bool {
    let Some(state) = PLAN_LIFECYCLE.with(|cell| op(&mut cell.borrow_mut())) else { return false };
    *state_out = state.into();
    true
}
pub fn sift_rs_plan_cache_register(snap_cx: &sift_abi::HostMemCtx) -> u64 {
    PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().register_snapshot(CtxId(snap_cx.as_ptr() as usize)).0)
}
pub(crate) fn sift_rs_plan_cache_pin(snap_id: u64, state_out: &mut CPlanViewState) -> bool {
    apply_state_op(state_out, |lc| lc.pin(SnapId(snap_id)))
}
pub(crate) fn sift_rs_plan_cache_unpin(
    snap_id: u64,
    deleted_out: &mut bool,
    became_unpinned_live_out: &mut bool,
    state_out: &mut CPlanViewState,
    acts: &mut [CPlanCtxAction],
    more_out: &mut bool,
) -> usize {
    let res = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().unpin(SnapId(snap_id)));
    *deleted_out = res.deleted;
    *became_unpinned_live_out = res.became_unpinned_live;
    *state_out = res.state.into();
    write_actions(res.actions, acts, more_out)
}
pub(crate) fn sift_rs_plan_cache_mark_live(snap_id: u64, state_out: &mut CPlanViewState) -> bool {
    apply_state_op(state_out, |lc| lc.mark_live(SnapId(snap_id)))
}
pub(crate) fn sift_rs_plan_cache_unlink_for_refresh(snap_id: u64, state_out: &mut CPlanViewState) -> bool {
    apply_state_op(state_out, |lc| lc.unlink_for_refresh(SnapId(snap_id)))
}
pub(crate) fn sift_rs_plan_cache_mark_private(
    snap_id: u64,
    drop_temp_pin: bool,
    state_out: &mut CPlanViewState,
) -> bool {
    apply_state_op(state_out, |lc| lc.mark_private(SnapId(snap_id), drop_temp_pin))
}
pub(crate) fn sift_rs_plan_cache_retire(
    snap_id: u64,
    deleted_out: &mut bool,
    still_pinned_out: &mut bool,
    state_out: &mut CPlanViewState,
    acts: &mut [CPlanCtxAction],
    more_out: &mut bool,
) -> usize {
    let res = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().retire(SnapId(snap_id)));
    *deleted_out = res.deleted;
    *still_pinned_out = res.still_pinned;
    *state_out = res.state.into();
    write_actions(res.actions, acts, more_out)
}
fn apply_card_op(
    state: &mut CPlanViewState,
    acts: &mut [CPlanCtxAction],
    more: &mut bool,
    op: impl FnOnce(&mut PlanCardLifecycle) -> (SnapViewState, Vec<CtxAction>),
) -> usize {
    let (st, actions) = PLAN_LIFECYCLE.with(|cell| op(&mut cell.borrow_mut()));
    *state = st.into();
    write_actions(actions, acts, more)
}
pub(crate) fn sift_rs_plan_cache_replace_card(
    snap_id: u64,
    new_card_cx: Option<McxtRef<'_>>,
    state_out: &mut CPlanViewState,
    acts: &mut [CPlanCtxAction],
    more_out: &mut bool,
) -> usize {
    apply_card_op(state_out, acts, more_out, |lc| lc.replace_card(SnapId(snap_id), new_card_cx.map(ctx_id)))
}
pub(crate) fn sift_rs_plan_cache_share_card(
    from_snap_id: u64,
    to_snap_id: u64,
    shared_parent: Option<McxtRef<'_>>,
    to_state_out: &mut CPlanViewState,
    acts: &mut [CPlanCtxAction],
    more_out: &mut bool,
) -> usize {
    let Some(parent_id) = shared_parent.map(ctx_id) else {
        *more_out = false;
        return 0;
    };
    apply_card_op(to_state_out, acts, more_out, |lc| lc.share_card(SnapId(from_snap_id), SnapId(to_snap_id), parent_id))
}
pub(crate) fn sift_rs_plan_cache_on_context_deleted(
    snap_id: u64,
    acts: &mut [CPlanCtxAction],
    more_out: &mut bool,
) -> usize {
    let actions = PLAN_LIFECYCLE.with(|cell| cell.borrow_mut().on_context_deleted(SnapId(snap_id)));
    write_actions(actions, acts, more_out)
}
pub(crate) fn sift_rs_plan_cache_drain_actions(acts: &mut [CPlanCtxAction], more_out: &mut bool) -> usize {
    OVERFLOW_ACTIONS.with(|cell| {
        let mut stack = cell.borrow_mut();
        let take = acts.len().min(stack.len());
        let start = stack.len() - take;
        for (dst, action) in acts.iter_mut().zip(stack.drain(start..).rev()) {
            *dst = action.into();
        }
        *more_out = !stack.is_empty();
        take
    })
}
pub fn sift_rs_plan_cache_is_pinned(snap_id: u64) -> bool {
    PLAN_LIFECYCLE.with(|cell| cell.borrow().is_pinned(SnapId(snap_id)))
}
pub fn sift_rs_plan_cache_is_retired(snap_id: u64) -> bool {
    PLAN_LIFECYCLE.with(|cell| cell.borrow().is_retired(SnapId(snap_id)))
}
