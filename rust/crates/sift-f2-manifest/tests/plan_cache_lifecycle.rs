//! Exhaustive lifecycle state-machine tests for `sift_f2_manifest::plan_cache`.
//!
//! Includes a simulated host `MemoryContext` tree (`SimHost`) that enforces:
//! - Zero use-after-free (reading or reparenting a deleted context panics)
//! - Zero double-free (deleting a context twice panics)
//! - Exact parent-child cascading on host deletion (including re-entrant
//!   `on_context_deleted` callback invocation)
//! - Zero leaked contexts at quiescent teardown

use std::collections::{HashMap, HashSet};

use sift_f2_manifest::plan_cache::{CtxAction, CtxId, PlanCardLifecycle, SnapId};

const CACHE_CX: CtxId = CtxId(0x1000);
const MCXT_A: CtxId = CtxId(0x2000);
const MCXT_B: CtxId = CtxId(0x2001);

/// Simulated PostgreSQL `MemoryContext` hierarchy with strict UAF/double-free checks.
struct SimHost {
    next_cx: usize,
    /// `ctx -> parent` (`None` for root contexts like `CACHE_CX`, `MCXT_A`).
    parents: HashMap<CtxId, Option<CtxId>>,
    /// Snapshots registered with a reset callback on their `snap_cx`.
    callbacks: HashMap<CtxId, SnapId>,
    /// Contexts that have been deleted (for exactly-once assertions).
    deleted_counts: HashMap<CtxId, usize>,
}

impl SimHost {
    fn new() -> Self {
        let mut parents = HashMap::new();
        parents.insert(CACHE_CX, None);
        parents.insert(MCXT_A, None);
        parents.insert(MCXT_B, None);
        Self {
            next_cx: 0x10_000,
            parents,
            callbacks: HashMap::new(),
            deleted_counts: HashMap::new(),
        }
    }

    fn alloc_cx(&mut self, parent: CtxId) -> CtxId {
        assert!(self.is_alive(parent), "alloc under dead parent {parent:?}");
        let id = CtxId(self.next_cx);
        self.next_cx += 1;
        self.parents.insert(id, Some(parent));
        id
    }

    fn is_alive(&self, id: CtxId) -> bool {
        self.parents.contains_key(&id)
    }

    fn delete_count(&self, id: CtxId) -> usize {
        self.deleted_counts.get(&id).copied().unwrap_or(0)
    }

    fn parent_of(&self, id: CtxId) -> Option<CtxId> {
        self.parents.get(&id).copied().flatten()
    }

    fn register_snap(&mut self, lc: &mut PlanCardLifecycle, parent: CtxId) -> (SnapId, CtxId) {
        let cx = self.alloc_cx(parent);
        let id = lc.register_snapshot(cx);
        self.callbacks.insert(cx, id);
        (id, cx)
    }

    fn apply(&mut self, lc: &mut PlanCardLifecycle, actions: &[CtxAction]) {
        for &act in actions {
            match act {
                CtxAction::AdoptInto { child, parent } => {
                    assert!(self.is_alive(child), "AdoptInto dead child {child:?}");
                    assert!(self.is_alive(parent), "AdoptInto dead parent {parent:?}");
                    self.parents.insert(child, Some(parent));
                }
                CtxAction::DeleteContext(id) => {
                    self.delete_context(lc, id);
                }
            }
        }
    }

    /// Simulates PostgreSQL `MemoryContextDelete(id)`:
    /// 1. Panics on double-free.
    /// 2. Cascades to direct children first.
    /// 3. Invokes registered reset callback -> `lc.on_context_deleted(snap_id)` and applies its actions.
    fn delete_context(&mut self, lc: &mut PlanCardLifecycle, id: CtxId) {
        assert!(
            self.is_alive(id),
            "DOUBLE FREE or invalid delete of {id:?} (prior deletes: {})",
            self.delete_count(id)
        );
        let children: Vec<CtxId> = self
            .parents
            .iter()
            .filter_map(|(&c, &p)| (p == Some(id)).then_some(c))
            .collect();
        for child in children {
            self.delete_context(lc, child);
        }
        self.parents.remove(&id);
        *self.deleted_counts.entry(id).or_insert(0) += 1;
        if let Some(snap_id) = self.callbacks.remove(&id) {
            let cb_acts = lc.on_context_deleted(snap_id);
            self.apply(lc, &cb_acts);
        }
    }
}

#[test]
fn replace_card_while_pinned_at_pins_1_never_frees_until_final_unpin() {
    // Regression test for the exact `cache_views.c:68` (`s->pins > 1` typo) UAF bug class:
    // even with pins == 1, replacing card_cx MUST keep old_card_cx alive until unpin -> 0.
    let mut host = SimHost::new();
    let mut lc = PlanCardLifecycle::new();

    let (snap, snap_cx) = host.register_snap(&mut lc, CACHE_CX);
    lc.pin(snap);
    assert!(lc.is_pinned(snap));

    let c1 = host.alloc_cx(MCXT_A);
    let (st1, acts1) = lc.replace_card(snap, Some(c1));
    assert_eq!(st1.pins, 1);
    assert_eq!(st1.card_cx, Some(c1));
    assert_eq!(st1.first_retired_card, None);
    assert_eq!(
        acts1,
        vec![CtxAction::AdoptInto {
            child: c1,
            parent: snap_cx
        }]
    );
    host.apply(&mut lc, &acts1);

    // Replace c1 -> c2 while pins == 1: MUST NOT emit DeleteContext(c1)!
    let c2 = host.alloc_cx(MCXT_A);
    let (st2, acts2) = lc.replace_card(snap, Some(c2));
    assert_eq!(st2.card_cx, Some(c2));
    assert_eq!(st2.first_retired_card, Some(c1));
    assert!(
        !acts2.contains(&CtxAction::DeleteContext(c1)),
        "replacing card_cx at pins == 1 must NEVER delete old card_cx"
    );
    host.apply(&mut lc, &acts2);
    assert!(host.is_alive(c1), "c1 must remain alive while pins == 1");
    assert!(host.is_alive(c2));

    // Replace c2 -> c3 while pins == 2: neither c1 nor c2 may be deleted yet.
    lc.pin(snap);
    let c3 = host.alloc_cx(MCXT_B);
    let (st3, acts3) = lc.replace_card(snap, Some(c3));
    assert_eq!(st3.pins, 2);
    assert_eq!(st3.card_cx, Some(c3));
    assert_eq!(st3.first_retired_card, Some(c1));
    assert!(
        !acts3
            .iter()
            .any(|a| matches!(a, CtxAction::DeleteContext(_)))
    );
    host.apply(&mut lc, &acts3);

    // First unpin (2 -> 1): c1 and c2 MUST stay alive!
    let u1 = lc.unpin(snap);
    assert!(!u1.deleted && !u1.became_unpinned_live);
    assert!(u1.actions.is_empty());
    assert!(host.is_alive(c1) && host.is_alive(c2) && host.is_alive(c3));

    // Final unpin (1 -> 0): c1 and c2 are deleted exactly once; c3 and snap_cx stay alive!
    let u2 = lc.unpin(snap);
    assert!(!u2.deleted && u2.became_unpinned_live);
    assert_eq!(u2.state.pins, 0);
    assert_eq!(u2.state.first_retired_card, None);
    assert_eq!(
        u2.actions,
        vec![CtxAction::DeleteContext(c1), CtxAction::DeleteContext(c2)]
    );
    host.apply(&mut lc, &u2.actions);
    assert_eq!(host.delete_count(c1), 1);
    assert_eq!(host.delete_count(c2), 1);
    assert!(host.is_alive(c3));
    assert!(host.is_alive(snap_cx));

    // Clean teardown via retire (pins == 0).
    let r = lc.retire(snap);
    assert!(r.deleted && !r.still_pinned);
    host.apply(&mut lc, &r.actions);
    assert_eq!(host.delete_count(c3), 1);
    assert_eq!(host.delete_count(snap_cx), 1);
    assert_eq!(lc.tracked_snapshots(), 0);
    assert_eq!(lc.tracked_cards(), 0);
}

#[test]
fn replace_card_while_unpinned_deletes_old_card_immediately() {
    let mut host = SimHost::new();
    let mut lc = PlanCardLifecycle::new();

    let (snap, _snap_cx) = host.register_snap(&mut lc, CACHE_CX);
    let c1 = host.alloc_cx(MCXT_A);
    let (_, a1) = lc.replace_card(snap, Some(c1));
    host.apply(&mut lc, &a1);

    let c2 = host.alloc_cx(MCXT_A);
    let (st2, a2) = lc.replace_card(snap, Some(c2));
    assert_eq!(st2.card_cx, Some(c2));
    assert_eq!(st2.first_retired_card, None);
    assert!(a2.contains(&CtxAction::DeleteContext(c1)));
    host.apply(&mut lc, &a2);
    assert_eq!(host.delete_count(c1), 1);
    assert!(host.is_alive(c2));

    let r = lc.retire(snap);
    host.apply(&mut lc, &r.actions);
    assert_eq!(host.delete_count(c2), 1);
    assert_eq!(lc.tracked_snapshots(), 0);
    assert_eq!(lc.tracked_cards(), 0);
}

#[test]
fn share_card_retire_replace_and_unpin_in_all_orders_deletes_exactly_once() {
    // Exhaustively test all 6 permutations of:
    //   0 = unpin prev (retired, holds shared c1)
    //   1 = replace card on next (c1 -> c2 while next is pinned)
    //   2 = unpin next (live or retired)
    // across both `retire_next = false` and `retire_next = true`.
    let orders: [[u8; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];

    for retire_next in [false, true] {
        for order in orders {
            let mut host = SimHost::new();
            let mut lc = PlanCardLifecycle::new();

            let (prev, prev_cx) = host.register_snap(&mut lc, CACHE_CX);
            lc.pin(prev);
            let c1 = host.alloc_cx(MCXT_A);
            let (_, a_put) = lc.replace_card(prev, Some(c1));
            host.apply(&mut lc, &a_put);

            // Retire prev while pinned, build next, and share c1 -> next.
            let r_prev = lc.retire(prev);
            assert!(!r_prev.deleted && r_prev.still_pinned && r_prev.actions.is_empty());

            let (next, next_cx) = host.register_snap(&mut lc, CACHE_CX);
            let (_, a_share) = lc.share_card(prev, next, CACHE_CX);
            assert_eq!(
                a_share,
                vec![CtxAction::AdoptInto {
                    child: c1,
                    parent: CACHE_CX
                }]
            );
            assert_eq!(lc.card_refcount(c1), 2);
            assert!(lc.card_is_detached(c1));
            host.apply(&mut lc, &a_share);
            assert_eq!(host.parent_of(c1), Some(CACHE_CX));

            lc.pin(next);
            if retire_next {
                let r_next = lc.retire(next);
                assert!(!r_next.deleted && r_next.still_pinned && r_next.actions.is_empty());
            }

            let mut c2_opt = None;
            let mut prev_pinned = true;
            let mut next_pinned = true;

            for step in order {
                match step {
                    0 => {
                        let u = lc.unpin(prev);
                        prev_pinned = false;
                        assert!(u.deleted);
                        host.apply(&mut lc, &u.actions);
                        assert_eq!(host.delete_count(prev_cx), 1);
                    }
                    1 => {
                        // Only replace card on next if next is still tracked (not deleted yet).
                        if lc.state(next).is_some() {
                            let c2 = host.alloc_cx(MCXT_B);
                            c2_opt = Some(c2);
                            let (_, acts) = lc.replace_card(next, Some(c2));
                            host.apply(&mut lc, &acts);
                        }
                    }
                    2 => {
                        let u = lc.unpin(next);
                        next_pinned = false;
                        assert_eq!(u.deleted, retire_next);
                        host.apply(&mut lc, &u.actions);
                    }
                    _ => unreachable!(),
                }

                // INVARIANT CHECK after EVERY step: while prev is pinned, c1 MUST be alive!
                if prev_pinned {
                    assert!(
                        host.is_alive(c1),
                        "UAF: c1 freed while prev still pinned (retire_next={retire_next}, order={order:?}, step={step})"
                    );
                }
                // While next is pinned, c1 (before replace or retired) and c2 (if installed) MUST be alive!
                if next_pinned {
                    assert!(
                        host.is_alive(c1),
                        "UAF: c1 freed while next still pinned (retire_next={retire_next}, order={order:?}, step={step})"
                    );
                    if let Some(c2) = c2_opt {
                        assert!(
                            host.is_alive(c2),
                            "UAF: c2 freed while next still pinned (retire_next={retire_next}, order={order:?}, step={step})"
                        );
                    }
                }
            }

            // Final cleanup if next is still live.
            if !retire_next {
                let r = lc.retire(next);
                assert!(r.deleted);
                host.apply(&mut lc, &r.actions);
            }

            // Every context must have been deleted EXACTLY once and zero entries leaked.
            assert_eq!(host.delete_count(prev_cx), 1);
            assert_eq!(host.delete_count(next_cx), 1);
            assert_eq!(host.delete_count(c1), 1);
            if let Some(c2) = c2_opt {
                assert_eq!(host.delete_count(c2), 1);
            }
            assert_eq!(lc.tracked_snapshots(), 0);
            assert_eq!(lc.tracked_cards(), 0);
        }
    }
}

#[test]
fn eviction_while_pinned_defers_deletion_until_pins_reach_zero() {
    let mut host = SimHost::new();
    let mut lc = PlanCardLifecycle::new();

    let (snap, snap_cx) = host.register_snap(&mut lc, CACHE_CX);
    let c1 = host.alloc_cx(MCXT_A);
    let (_, a1) = lc.replace_card(snap, Some(c1));
    host.apply(&mut lc, &a1);

    lc.pin(snap);
    lc.pin(snap);
    lc.pin(snap);

    // Evict / retire while pins == 3: must NOT delete anything.
    let r = lc.retire(snap);
    assert!(!r.deleted && r.still_pinned && r.actions.is_empty());
    assert!(lc.is_retired(snap));
    assert!(host.is_alive(snap_cx) && host.is_alive(c1));

    // Second retire is idempotent.
    let r2 = lc.retire(snap);
    assert!(!r2.deleted && r2.still_pinned && r2.actions.is_empty());

    // Replace card while retired & pinned: c1 must stay alive too!
    let c2 = host.alloc_cx(MCXT_B);
    let (_, a2) = lc.replace_card(snap, Some(c2));
    host.apply(&mut lc, &a2);
    assert!(host.is_alive(c1) && host.is_alive(c2));

    // Unpin 3 -> 2 -> 1: nothing deleted!
    for expected_pins in [2, 1] {
        let u = lc.unpin(snap);
        assert!(!u.deleted && u.actions.is_empty());
        assert_eq!(u.state.pins, expected_pins);
        assert!(host.is_alive(snap_cx) && host.is_alive(c1) && host.is_alive(c2));
    }

    // Final unpin 1 -> 0: c1, c2, and snap_cx all deleted exactly once!
    let u_last = lc.unpin(snap);
    assert!(u_last.deleted);
    host.apply(&mut lc, &u_last.actions);
    assert_eq!(host.delete_count(c1), 1);
    assert_eq!(host.delete_count(c2), 1);
    assert_eq!(host.delete_count(snap_cx), 1);
    assert_eq!(lc.tracked_snapshots(), 0);
    assert_eq!(lc.tracked_cards(), 0);
}

#[test]
fn discard_all_and_invalidate_all_respect_pinned_snapshots() {
    let mut host = SimHost::new();
    let mut lc = PlanCardLifecycle::new();

    let (s_unpinned_1, cx_u1) = host.register_snap(&mut lc, CACHE_CX);
    let (s_pinned, cx_p) = host.register_snap(&mut lc, CACHE_CX);
    let (s_unpinned_2, cx_u2) = host.register_snap(&mut lc, CACHE_CX);

    let cu1 = host.alloc_cx(MCXT_A);
    let (_, a) = lc.replace_card(s_unpinned_1, Some(cu1));
    host.apply(&mut lc, &a);

    let cp = host.alloc_cx(MCXT_A);
    let (_, a) = lc.replace_card(s_pinned, Some(cp));
    host.apply(&mut lc, &a);
    lc.pin(s_pinned);

    // Share cp onto s_unpinned_2 to prove discard_all does not free a card still held by s_pinned!
    let (_, a_sh) = lc.share_card(s_pinned, s_unpinned_2, CACHE_CX);
    host.apply(&mut lc, &a_sh);
    assert_eq!(lc.card_refcount(cp), 2);

    // discard_all drops s_unpinned_1 and s_unpinned_2, keeps s_pinned live and cp alive!
    let d_acts = lc.discard_all();
    host.apply(&mut lc, &d_acts);

    assert_eq!(host.delete_count(cx_u1), 1);
    assert_eq!(host.delete_count(cu1), 1);
    assert_eq!(host.delete_count(cx_u2), 1);
    assert!(host.is_alive(cx_p));
    assert!(host.is_alive(cp));
    assert!(!lc.is_retired(s_pinned));
    assert_eq!(lc.card_refcount(cp), 1);

    // Now add another unpinned snapshot and call invalidate_all:
    // unpinned dies immediately, s_pinned is marked retired and deferred until unpin.
    let (_s_unpinned_3, cx_u3) = host.register_snap(&mut lc, CACHE_CX);
    let inv_acts = lc.invalidate_all();
    host.apply(&mut lc, &inv_acts);

    assert_eq!(host.delete_count(cx_u3), 1);
    assert!(lc.is_retired(s_pinned));
    assert!(host.is_alive(cx_p) && host.is_alive(cp));

    let u = lc.unpin(s_pinned);
    assert!(u.deleted);
    host.apply(&mut lc, &u.actions);
    assert_eq!(host.delete_count(cx_p), 1);
    assert_eq!(host.delete_count(cp), 1);
    assert_eq!(lc.tracked_snapshots(), 0);
    assert_eq!(lc.tracked_cards(), 0);
}

#[test]
fn private_snapshot_with_shared_card_tears_down_cleanly_via_host_callback() {
    // Models a private build (failed admit_directory / sift_cache_commit) that lives under
    // statement `MCXT_A` and shared `prev`'s `card_cx`. Test both teardown orders:
    //   Order A: statement resets MCXT_A first, then prev unpins.
    //   Order B: prev unpins first, then statement resets MCXT_A.
    for mcxt_first in [true, false] {
        let mut host = SimHost::new();
        let mut lc = PlanCardLifecycle::new();

        let (prev, prev_cx) = host.register_snap(&mut lc, CACHE_CX);
        lc.pin(prev);
        let c_shared = host.alloc_cx(MCXT_B);
        let (_, a) = lc.replace_card(prev, Some(c_shared));
        host.apply(&mut lc, &a);
        let r = lc.retire(prev);
        assert!(r.still_pinned && !r.deleted);

        // Private snapshot built under MCXT_A, temporarily pinned for commit, then made private.
        let (priv_snap, priv_cx) = host.register_snap(&mut lc, MCXT_A);
        let (_, a_sh) = lc.share_card(prev, priv_snap, CACHE_CX);
        host.apply(&mut lc, &a_sh);
        lc.pin(priv_snap);
        let st_priv = lc.mark_private(priv_snap, true);
        assert!(st_priv.is_some_and(|s| s.retired && s.pins == 0));

        // Also attach a private child card on a second private snapshot to verify attached child
        // cascading does not trigger double-free in on_context_deleted.
        let (priv_local, priv_local_cx) = host.register_snap(&mut lc, MCXT_A);
        let c_local = host.alloc_cx(MCXT_A);
        let (_, a_loc) = lc.replace_card(priv_local, Some(c_local));
        host.apply(&mut lc, &a_loc);
        lc.mark_private(priv_local, false);

        if mcxt_first {
            // Host resets MCXT_A -> cascades priv_cx, priv_local_cx, c_local, fires callbacks.
            host.delete_context(&mut lc, MCXT_A);
            assert_eq!(host.delete_count(priv_cx), 1);
            assert_eq!(host.delete_count(priv_local_cx), 1);
            assert_eq!(host.delete_count(c_local), 1);
            assert!(host.is_alive(c_shared), "c_shared still pinned by prev");

            let u = lc.unpin(prev);
            assert!(u.deleted);
            host.apply(&mut lc, &u.actions);
            assert_eq!(host.delete_count(prev_cx), 1);
            assert_eq!(host.delete_count(c_shared), 1);
        } else {
            let u = lc.unpin(prev);
            assert!(u.deleted);
            host.apply(&mut lc, &u.actions);
            assert_eq!(host.delete_count(prev_cx), 1);
            assert!(host.is_alive(c_shared), "c_shared still held by priv_snap");

            host.delete_context(&mut lc, MCXT_A);
            assert_eq!(host.delete_count(priv_cx), 1);
            assert_eq!(host.delete_count(priv_local_cx), 1);
            assert_eq!(host.delete_count(c_local), 1);
            assert_eq!(host.delete_count(c_shared), 1);
        }

        assert_eq!(lc.tracked_snapshots(), 0);
        assert_eq!(lc.tracked_cards(), 0);
    }
}

#[test]
fn many_retired_cards_and_multi_hop_sharing_stress_invariants() {
    // Deterministic stress test across 4 snapshots, 32 card replacements while pinned,
    // multi-hop sharing (s0 -> s1 -> s2 -> s3), and interleaved retire/unpin/discard.
    let mut host = SimHost::new();
    let mut lc = PlanCardLifecycle::new();
    let mut all_cards: HashSet<CtxId> = HashSet::new();
    let mut all_snaps: Vec<(SnapId, CtxId)> = Vec::new();

    let (s0, cx0) = host.register_snap(&mut lc, CACHE_CX);
    all_snaps.push((s0, cx0));
    lc.pin(s0);

    let c0 = host.alloc_cx(MCXT_A);
    all_cards.insert(c0);
    let (_, a) = lc.replace_card(s0, Some(c0));
    host.apply(&mut lc, &a);

    // Multi-hop share c0 across 3 successor snapshots.
    let mut prev = s0;
    for _ in 0..3 {
        let (next, next_cx) = host.register_snap(&mut lc, CACHE_CX);
        all_snaps.push((next, next_cx));
        let r = lc.retire(prev);
        host.apply(&mut lc, &r.actions);
        let (_, a_sh) = lc.share_card(prev, next, CACHE_CX);
        host.apply(&mut lc, &a_sh);
        lc.pin(next);
        prev = next;
    }
    assert_eq!(lc.card_refcount(c0), 4);

    // Pile 25 card replacements onto the newest snapshot while pinned (exceeds FFI batch=16).
    let newest = prev;
    for _ in 0..25 {
        let c = host.alloc_cx(MCXT_B);
        all_cards.insert(c);
        let (_, acts) = lc.replace_card(newest, Some(c));
        assert!(
            !acts
                .iter()
                .any(|a| matches!(a, CtxAction::DeleteContext(_))),
            "pinned replace must never delete"
        );
        host.apply(&mut lc, &acts);
    }

    // All 26 cards must be alive while snapshots are pinned.
    for &c in &all_cards {
        assert!(host.is_alive(c));
    }

    // Unpin newest (live): drains 25 retired cards (c0 drops 4 -> 3, 24 others deleted).
    let u_newest = lc.unpin(newest);
    assert!(!u_newest.deleted && u_newest.became_unpinned_live);
    host.apply(&mut lc, &u_newest.actions);
    assert!(host.is_alive(c0));
    assert_eq!(lc.card_refcount(c0), 3);

    // Unpin the 3 retired ancestors in reverse order; c0 dies ONLY on the 3rd.
    for &(sid, _) in &all_snaps[..3] {
        let u = lc.unpin(sid);
        assert!(u.deleted);
        host.apply(&mut lc, &u.actions);
    }
    assert_eq!(host.delete_count(c0), 1);

    // discard_all drops `newest` and its current card.
    let d = lc.discard_all();
    host.apply(&mut lc, &d);

    for &(_, cx) in &all_snaps {
        assert_eq!(host.delete_count(cx), 1);
    }
    for &c in &all_cards {
        assert_eq!(host.delete_count(c), 1);
    }
    assert_eq!(lc.tracked_snapshots(), 0);
    assert_eq!(lc.tracked_cards(), 0);
}
