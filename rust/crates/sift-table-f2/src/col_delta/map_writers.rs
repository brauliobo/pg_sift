//! Pure-Rust column-delta map-cache writer XID horizon tracker (`#![forbid(unsafe_code)]`).

use sift_abi::xid::{xid_follows, xid_precedes};
use std::collections::HashSet;

#[inline]
pub fn advance_max_xid(dst: &mut u32, xid: u32) {
    if *dst == 0 || xid_follows(xid, *dst) {
        *dst = xid;
    }
}

#[derive(Clone, Debug, Default)]
pub struct MapWriters {
    pub settled_through: u32,
    pub min_recent: u32,
    pub max_recent: u32,
    pub recent: HashSet<u32>,
}

impl MapWriters {
    pub fn clear_recent(&mut self) {
        let _ = core::mem::take(&mut self.recent);
        self.min_recent = 0;
        self.max_recent = 0;
    }

    pub fn clear(&mut self) {
        self.clear_recent();
        self.settled_through = 0;
    }

    pub fn add(&mut self, xid: u32) {
        if self.recent.insert(xid) {
            if self.min_recent == 0 || xid_precedes(xid, self.min_recent) {
                self.min_recent = xid;
            }
            if self.max_recent == 0 || xid_follows(xid, self.max_recent) {
                self.max_recent = xid;
            }
        }
    }

    pub fn prune(&mut self, xmin: u32) {
        if self.max_recent == 0 || !xid_precedes(self.min_recent, xmin) {
            return;
        }
        if xid_precedes(self.max_recent, xmin) {
            advance_max_xid(&mut self.settled_through, self.max_recent);
            self.clear_recent();
            return;
        }
        let mut min_x = 0u32;
        let mut max_x = 0u32;
        let mut st = self.settled_through;
        self.recent.retain(|&x| {
            if xid_precedes(x, xmin) {
                advance_max_xid(&mut st, x);
                false
            } else {
                if min_x == 0 || xid_precedes(x, min_x) {
                    min_x = x;
                }
                if max_x == 0 || xid_follows(x, max_x) {
                    max_x = x;
                }
                true
            }
        });
        self.settled_through = st;
        if max_x == 0 {
            self.clear_recent();
        } else {
            self.min_recent = min_x;
            self.max_recent = max_x;
        }
    }

    /// Evaluates whether all recorded writers are settled relative to an MVCC snapshot
    /// when `suboverflowed` is false (pure slice check). Returns `None` when the
    /// caller must fall back to querying PG for suboverflowed snapshots.
    pub fn settled_for_mvcc(
        &self,
        snap_xmin: u32,
        snap_xmax: u32,
        suboverflowed: bool,
        xips: &[u32],
        subxips: &[u32],
    ) -> Option<bool> {
        if self.settled_through != 0 && !xid_precedes(self.settled_through, snap_xmin) {
            return Some(false);
        }
        if self.max_recent == 0 || xid_precedes(self.max_recent, snap_xmin) {
            return Some(true);
        }
        if !xid_precedes(self.max_recent, snap_xmax) {
            return Some(false);
        }
        if !suboverflowed {
            if xips.iter().any(|x| self.recent.contains(x)) {
                return Some(false);
            }
            if subxips.iter().any(|x| self.recent.contains(x)) {
                return Some(false);
            }
            return Some(true);
        }
        None
    }
}
