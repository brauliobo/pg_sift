//! Safe plan-snapshot & card-view context lifecycle state machine.
//!
//! Replaces the fragile manual `s->pins` / `s->retired` / `s->card_cx` /
//! `s->card_refs` / `s->card_old` / `CardOldRef` callback juggling in
//! `src/col/f2/cache.c` and `src/col/f2/cache_views.c`.
//!
//! ## Safety Invariants
//!
//! 1. **No premature free while pinned**: Replacing `card_cx` while `pins >= 1`
//!    never emits `CtxAction::DeleteContext(old_card_cx)`. The old context is
//!    retained on the snapshot until the final `unpin` brings `pins` to `0`
//!    (or external host context teardown runs).
//! 2. **Shared refcount isolation**: Sharing a `card_cx` across snapshots
//!    (`prev` -> `next`) promotes it under the shared cache parent context
//!    (`detached = true`) before incrementing its reference count. Therefore
//!    `refs > 1 => detached == true`, so deleting one snapshot's parent context
//!    can never cascade-free a `card_cx` still referenced by another snapshot.
//! 3. **Exactly-once deletion**: Every tracked `card_cx` and `snap_cx` is
//!    deleted at most once; `on_context_deleted` is idempotent with prior
//!    state-machine deletion and suppresses explicit deletion of attached
//!    children that the host allocator is already cascading.
//! 4. **Pinned retirement / discard deferral**: Retiring or invalidating a
//!    pinned snapshot defers deletion until `pins == 0`; `discard_all` drops
//!    only unpinned live snapshots and leaves pinned snapshots intact.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// Opaque handle to a host memory context (zero raw pointers in safe Rust).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct CtxId(pub usize);

/// Opaque handle to a tracked plan snapshot entry (`0` = untracked).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct SnapId(pub u64);

/// Explicit allocator operation emitted by [`PlanCardLifecycle`].
///
/// The host executes actions in order after releasing any state-machine borrow:
/// - `AdoptInto { child, parent }` -> `sift_cache_adopt_in(child, parent)`
/// - `DeleteContext(id)` -> `sift_cache_delete_context(id)`
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum CtxAction {
    AdoptInto { child: CtxId, parent: CtxId },
    DeleteContext(CtxId),
}

/// Read-only snapshot state mirrored back to C callers.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SnapViewState {
    pub pins: u32,
    pub retired: bool,
    pub card_cx: Option<CtxId>,
    pub first_retired_card: Option<CtxId>,
}

/// Result of retiring a snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetireResult {
    pub deleted: bool,
    pub still_pinned: bool,
    pub state: SnapViewState,
    pub actions: Vec<CtxAction>,
}

/// Result of unpinning a snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UnpinResult {
    pub deleted: bool,
    pub became_unpinned_live: bool,
    pub state: SnapViewState,
    pub actions: Vec<CtxAction>,
}

#[derive(Debug)]
struct CardCtxState {
    refs: u32,
    /// `false` while exclusively owned as a child of one snapshot's `snap_cx`;
    /// `true` once reparented under the shared cache parent (`cache_cx`).
    detached: bool,
}

#[derive(Debug)]
struct SnapEntry {
    snap_cx: CtxId,
    pins: u32,
    retired: bool,
    card_cx: Option<CtxId>,
    retired_cards: Vec<CtxId>,
}

impl SnapEntry {
    fn view_state(&self) -> SnapViewState {
        SnapViewState {
            pins: self.pins,
            retired: self.retired,
            card_cx: self.card_cx,
            first_retired_card: self.retired_cards.first().copied(),
        }
    }
}

/// Authoritative lifecycle state machine for plan snapshots and card contexts.
#[derive(Debug, Default)]
pub struct PlanCardLifecycle {
    next_id: u64,
    snaps: HashMap<SnapId, SnapEntry>,
    cards: HashMap<CtxId, CardCtxState>,
}

impl PlanCardLifecycle {
    /// Creates an empty lifecycle tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a newly allocated snapshot context and returns its unique `SnapId`.
    pub fn register_snapshot(&mut self, snap_cx: CtxId) -> SnapId {
        loop {
            self.next_id = self.next_id.wrapping_add(1);
            if self.next_id == 0 {
                continue;
            }
            let id = SnapId(self.next_id);
            if let Entry::Vacant(slot) = self.snaps.entry(id) {
                slot.insert(SnapEntry {
                    snap_cx,
                    pins: 0,
                    retired: false,
                    card_cx: None,
                    retired_cards: Vec::new(),
                });
                return id;
            }
        }
    }

    /// Increments the pin count on `snap_id`.
    pub fn pin(&mut self, snap_id: SnapId) -> Option<SnapViewState> {
        let entry = self.snaps.get_mut(&snap_id)?;
        entry.pins = entry.pins.saturating_add(1);
        Some(entry.view_state())
    }

    /// Decrements the pin count on `snap_id`.
    ///
    /// - While `pins > 0`, emits zero actions.
    /// - When `pins` hits `0` on a live snapshot, releases all retired card contexts
    ///   and signals `became_unpinned_live = true`.
    /// - When `pins` hits `0` on a retired snapshot, releases all card contexts and
    ///   emits `DeleteContext(snap_cx)`.
    pub fn unpin(&mut self, snap_id: SnapId) -> UnpinResult {
        let Some(entry) = self.snaps.get_mut(&snap_id) else {
            return UnpinResult::default();
        };
        if entry.pins == 0 {
            return UnpinResult {
                deleted: false,
                became_unpinned_live: false,
                state: entry.view_state(),
                actions: Vec::new(),
            };
        }
        entry.pins -= 1;
        if entry.pins > 0 {
            return UnpinResult {
                deleted: false,
                became_unpinned_live: false,
                state: entry.view_state(),
                actions: Vec::new(),
            };
        }
        if entry.retired {
            let mut actions = Vec::new();
            self.destroy_snapshot_entry(snap_id, &mut actions);
            return UnpinResult {
                deleted: true,
                became_unpinned_live: false,
                state: SnapViewState {
                    pins: 0,
                    retired: true,
                    card_cx: None,
                    first_retired_card: None,
                },
                actions,
            };
        }
        let drained: Vec<CtxId> = std::mem::take(&mut entry.retired_cards);
        let state = entry.view_state();
        let mut actions = Vec::new();
        for cid in drained {
            self.release_card_ref(cid, true, &mut actions);
        }
        UnpinResult {
            deleted: false,
            became_unpinned_live: true,
            state,
            actions,
        }
    }

    /// Marks a snapshot live (inserted or reinserted into the cache table).
    pub fn mark_live(&mut self, snap_id: SnapId) -> Option<SnapViewState> {
        let entry = self.snaps.get_mut(&snap_id)?;
        entry.retired = false;
        Some(entry.view_state())
    }

    /// Marks a snapshot temporarily unlinked while refreshing in place under caller's `mcxt`.
    pub fn unlink_for_refresh(&mut self, snap_id: SnapId) -> Option<SnapViewState> {
        let entry = self.snaps.get_mut(&snap_id)?;
        entry.retired = true;
        Some(entry.view_state())
    }

    /// Transfers a snapshot out of the shared cache into private caller ownership (`mcxt`).
    ///
    /// Does not emit `DeleteContext(snap_cx)`: the caller's `mcxt` owns `snap_cx`
    /// and will notify [`Self::on_context_deleted`] on teardown.
    pub fn mark_private(&mut self, snap_id: SnapId, drop_temp_pin: bool) -> Option<SnapViewState> {
        let entry = self.snaps.get_mut(&snap_id)?;
        entry.retired = true;
        if drop_temp_pin && entry.pins > 0 {
            entry.pins -= 1;
        }
        Some(entry.view_state())
    }

    /// Retires `snap_id` from the cache.
    ///
    /// If `pins == 0`, destroys the snapshot immediately and emits `DeleteContext`
    /// actions for any zero-ref card contexts plus `snap_cx`.
    /// If `pins > 0`, defers deletion until the final `unpin` brings `pins` to `0`.
    pub fn retire(&mut self, snap_id: SnapId) -> RetireResult {
        let Some(entry) = self.snaps.get_mut(&snap_id) else {
            return RetireResult::default();
        };
        entry.retired = true;
        if entry.pins > 0 {
            return RetireResult {
                deleted: false,
                still_pinned: true,
                state: entry.view_state(),
                actions: Vec::new(),
            };
        }
        let mut actions = Vec::new();
        self.destroy_snapshot_entry(snap_id, &mut actions);
        RetireResult {
            deleted: true,
            still_pinned: false,
            state: SnapViewState {
                pins: 0,
                retired: true,
                card_cx: None,
                first_retired_card: None,
            },
            actions,
        }
    }

    /// Replaces the active `card_cx` on `snap_id` (`sift_plan_card_put` or `drop_card`).
    ///
    /// Guarantees by construction that if `pins >= 1`, any replaced `card_cx` is
    /// deferred to `retired_cards` and NEVER deleted until `pins` reaches `0`.
    pub fn replace_card(
        &mut self,
        snap_id: SnapId,
        new_card: Option<CtxId>,
    ) -> (SnapViewState, Vec<CtxAction>) {
        let mut actions = Vec::new();
        let Some(entry) = self.snaps.get_mut(&snap_id) else {
            return (SnapViewState::default(), actions);
        };
        if new_card.is_some() && entry.card_cx == new_card {
            return (entry.view_state(), actions);
        }
        let snap_cx = entry.snap_cx;
        let pins = entry.pins;
        let old = std::mem::replace(&mut entry.card_cx, new_card);
        let deferred_old = if let Some(old_id) = old {
            if pins > 0 {
                entry.retired_cards.push(old_id);
                None
            } else {
                Some(old_id)
            }
        } else {
            None
        };
        let state = entry.view_state();

        if let Some(new_id) = new_card {
            actions.push(CtxAction::AdoptInto {
                child: new_id,
                parent: snap_cx,
            });
            let card = self.cards.entry(new_id).or_insert(CardCtxState {
                refs: 0,
                detached: false,
            });
            card.refs = card.refs.saturating_add(1);
        }
        if let Some(old_id) = deferred_old {
            self.release_card_ref(old_id, true, &mut actions);
        }
        (state, actions)
    }

    /// Drops the active `card_cx` on `snap_id` (`!keep_card` during reload).
    pub fn drop_card(&mut self, snap_id: SnapId) -> (SnapViewState, Vec<CtxAction>) {
        self.replace_card(snap_id, None)
    }

    /// Shares `from_snap`'s active `card_cx` with `to_snap` under `shared_parent` (`cache_cx`).
    ///
    /// Promotes the shared `card_cx` to `detached = true` and emits
    /// `AdoptInto { child: card_cx, parent: shared_parent }` before incrementing
    /// its reference count, so deleting either snapshot cannot cascade-delete it.
    pub fn share_card(
        &mut self,
        from_snap: SnapId,
        to_snap: SnapId,
        shared_parent: CtxId,
    ) -> (SnapViewState, Vec<CtxAction>) {
        if from_snap == to_snap {
            return (self.state(to_snap).unwrap_or_default(), Vec::new());
        }
        let Some(src_card) = self.snaps.get(&from_snap).and_then(|s| s.card_cx) else {
            return self.replace_card(to_snap, None);
        };
        if !self.snaps.contains_key(&to_snap) {
            return (SnapViewState::default(), Vec::new());
        }

        let mut actions = Vec::new();
        let card = self.cards.entry(src_card).or_insert(CardCtxState {
            refs: 1,
            detached: false,
        });
        if !card.detached {
            card.detached = true;
            actions.push(CtxAction::AdoptInto {
                child: src_card,
                parent: shared_parent,
            });
        }
        card.refs = card.refs.saturating_add(1);

        let mut immediate_release = None;
        let state = if let Some(dst) = self.snaps.get_mut(&to_snap) {
            let prev = dst.card_cx.replace(src_card);
            if let Some(old_id) = prev {
                if old_id == src_card {
                    // Undo the duplicate reference increment for idempotent re-share.
                    immediate_release = Some(src_card);
                } else if dst.pins > 0 {
                    dst.retired_cards.push(old_id);
                } else {
                    immediate_release = Some(old_id);
                }
            }
            dst.view_state()
        } else {
            SnapViewState::default()
        };

        if let Some(rel_id) = immediate_release {
            self.release_card_ref(rel_id, true, &mut actions);
        }
        (state, actions)
    }

    /// Handles external host teardown of `snap_id`'s memory context (`MemoryContextCallback`).
    ///
    /// - If `snap_id` was already destroyed by [`Self::retire`] or [`Self::unpin`],
    ///   returns an empty action list (idempotent).
    /// - Otherwise releases all card references held by the snapshot, emitting
    ///   `DeleteContext` ONLY for detached (`cache_cx`-parented) cards whose
    ///   refcount drops to `0` (attached children are already cascaded by the host).
    pub fn on_context_deleted(&mut self, snap_id: SnapId) -> Vec<CtxAction> {
        let Some(entry) = self.snaps.remove(&snap_id) else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        for cid in entry.retired_cards {
            self.release_card_ref(cid, false, &mut actions);
        }
        if let Some(cid) = entry.card_cx {
            self.release_card_ref(cid, false, &mut actions);
        }
        actions
    }

    /// Drops every unpinned live snapshot (`DISCARD ALL` / `sift_plan_cache_evict_all`),
    /// leaving all pinned snapshots untouched.
    pub fn discard_all(&mut self) -> Vec<CtxAction> {
        let mut targets: Vec<SnapId> = self
            .snaps
            .iter()
            .filter_map(|(&id, e)| (!e.retired && e.pins == 0).then_some(id))
            .collect();
        targets.sort_unstable();
        let mut actions = Vec::new();
        for id in targets {
            let res = self.retire(id);
            actions.extend(res.actions);
        }
        actions
    }

    /// Invalidates every live snapshot: unpinned snapshots are deleted immediately,
    /// while pinned snapshots are marked `retired = true` and deferred until `pins == 0`.
    pub fn invalidate_all(&mut self) -> Vec<CtxAction> {
        let mut targets: Vec<SnapId> = self
            .snaps
            .iter()
            .filter_map(|(&id, e)| (!e.retired).then_some(id))
            .collect();
        targets.sort_unstable();
        let mut actions = Vec::new();
        for id in targets {
            let res = self.retire(id);
            actions.extend(res.actions);
        }
        actions
    }

    /// Returns the mirrored view state of `snap_id`, if still tracked.
    pub fn state(&self, snap_id: SnapId) -> Option<SnapViewState> {
        self.snaps.get(&snap_id).map(SnapEntry::view_state)
    }

    /// Returns `true` if `snap_id` is currently tracked and has `pins > 0`.
    pub fn is_pinned(&self, snap_id: SnapId) -> bool {
        self.snaps.get(&snap_id).is_some_and(|e| e.pins > 0)
    }

    /// Returns `true` if `snap_id` is retired (or no longer tracked).
    pub fn is_retired(&self, snap_id: SnapId) -> bool {
        self.snaps.get(&snap_id).is_none_or(|e| e.retired)
    }

    /// Returns the current reference count of `card_cx` (`0` if untracked/freed).
    pub fn card_refcount(&self, card_cx: CtxId) -> u32 {
        self.cards.get(&card_cx).map_or(0, |c| c.refs)
    }

    /// Returns whether `card_cx` has been promoted under the shared parent context.
    pub fn card_is_detached(&self, card_cx: CtxId) -> bool {
        self.cards.get(&card_cx).is_some_and(|c| c.detached)
    }

    /// Number of live or retired-pinned snapshots currently tracked.
    pub fn tracked_snapshots(&self) -> usize {
        self.snaps.len()
    }

    /// Number of card contexts with non-zero reference count currently tracked.
    pub fn tracked_cards(&self) -> usize {
        self.cards.len()
    }

    fn destroy_snapshot_entry(&mut self, snap_id: SnapId, actions: &mut Vec<CtxAction>) {
        let Some(entry) = self.snaps.remove(&snap_id) else {
            return;
        };
        for cid in entry.retired_cards {
            self.release_card_ref(cid, true, actions);
        }
        if let Some(cid) = entry.card_cx {
            self.release_card_ref(cid, true, actions);
        }
        actions.push(CtxAction::DeleteContext(entry.snap_cx));
    }

    fn release_card_ref(&mut self, cid: CtxId, emit_attached: bool, actions: &mut Vec<CtxAction>) {
        let Some(card) = self.cards.get_mut(&cid) else {
            return;
        };
        card.refs = card.refs.saturating_sub(1);
        if card.refs == 0 {
            let detached = card.detached;
            self.cards.remove(&cid);
            if emit_attached || detached {
                actions.push(CtxAction::DeleteContext(cid));
            }
        }
    }
}
