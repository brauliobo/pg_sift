//! EvalPlanQual column-delta acknowledgement state machine (`src/table/f2/col_delta/epq.c`).
//!
//! Manages per-transaction EPQ acknowledgements and nested `ModifyTable` scope lifetimes.

use std::collections::HashMap;

use sift_shm::RelFileLocator;

/// Latest non-aborted delta writer seen for a row (`SiftColDeltaLast`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct EpqAckLast {
    pub found: bool,
    pub xid: u32,
    pub cid: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct EpqKey {
    tid: u64,
    loc: RelFileLocator,
    cid: u32,
    scope_id: u64,
}

/// Per-backend EPQ acknowledgement state with nested `ModifyTable` scopes.
#[derive(Debug)]
pub struct EpqState {
    acks: HashMap<EpqKey, EpqAckLast>,
    scope_keys: HashMap<u64, Vec<EpqKey>>,
    current_scope: u64,
    next_scope_id: u64,
}

impl Default for EpqState {
    fn default() -> Self {
        Self {
            acks: HashMap::new(),
            scope_keys: HashMap::new(),
            current_scope: 0,
            next_scope_id: 1,
        }
    }
}

impl EpqState {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn current_scope(&self) -> u64 {
        self.current_scope
    }

    pub fn alloc_scope(&mut self) -> u64 {
        let id = self.next_scope_id;
        self.next_scope_id = self.next_scope_id.wrapping_add(1).max(1);
        id
    }

    pub fn enter_scope(&mut self, scope_id: u64) -> u64 {
        let prev = self.current_scope;
        self.current_scope = scope_id;
        prev
    }

    pub fn leave_scope(&mut self, scope_id: u64, prev_scope_id: u64) {
        self.clear_scope(scope_id);
        self.current_scope = prev_scope_id;
    }

    pub fn scope_gone(&mut self, scope_id: u64, prev_scope_id: u64) {
        self.clear_scope(scope_id);
        if self.current_scope == scope_id {
            self.current_scope = prev_scope_id;
        }
    }

    pub fn clear_scope(&mut self, scope_id: u64) {
        if let Some(keys) = self.scope_keys.remove(&scope_id) {
            for k in keys {
                self.acks.remove(&k);
            }
        }
    }

    pub fn reset_xact(&mut self) {
        self.acks.clear();
        self.scope_keys.clear();
        self.current_scope = 0;
    }

    /// Records an EPQ acknowledgement in the active scope.
    /// Returns `true` iff the acknowledgement map was empty prior to insertion.
    pub fn record(&mut self, loc: RelFileLocator, tid: u64, cid: u32, seen: EpqAckLast) -> bool {
        let was_empty = self.acks.is_empty();
        let scope_id = self.current_scope;
        let key = EpqKey {
            tid,
            loc,
            cid,
            scope_id,
        };
        let existed = self.acks.insert(key, seen).is_some();
        if scope_id != 0 && !existed {
            self.scope_keys.entry(scope_id).or_default().push(key);
        }
        was_empty
    }

    /// Returns true if `(loc, tid, cid)` in the active scope was acknowledged for `last`.
    pub fn matches(&self, loc: RelFileLocator, tid: u64, cid: u32, last: EpqAckLast) -> bool {
        let key = EpqKey {
            tid,
            loc,
            cid,
            scope_id: self.current_scope,
        };
        self.acks
            .get(&key)
            .is_some_and(|a| a.xid == last.xid && a.cid == last.cid)
    }

    /// Drops the acknowledgement for `(loc, tid, cid)` in the current or unscoped (`0`) scope.
    pub fn drop_ack(&mut self, loc: RelFileLocator, tid: u64, cid: u32, unscoped: bool) {
        let scope_id = if unscoped { 0 } else { self.current_scope };
        let key = EpqKey {
            tid,
            loc,
            cid,
            scope_id,
        };
        self.acks.remove(&key);
    }
}
