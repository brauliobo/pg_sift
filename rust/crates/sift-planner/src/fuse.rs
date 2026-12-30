//! Shared-pass cohort `fuse` eligibility & planning (`src/agg/fuse/fuse.c`,
//! `src/agg/fuse/safety*.c`).
//!
//! Combines compatible aggregate arms scanning the same store into one shared
//! pass when lead-key spans stay within `SIFT_FUSE_MAX_SPANS` and time-window
//! unions stay within the `25%` gap bound (`wu <= 1.25 * (wa + wb)`).

use sift_plan_ir::TimeWindow;

pub(crate) const SIFT_FUSE_MAX_SPANS: usize = 32;
pub const SIFT_FUSE_MAX_TIME_GAP_FRAC: f64 = 0.25;

/// Inclusive integer key span `[lo, hi]` (`SiftScanSpan`).
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct KeySpan {
    pub lo: i64,
    pub hi: i64,
}

/// Candidate aggregate arm for cohort fusion (`SiftAggFuseArm`).
#[derive(Clone, PartialEq, Debug)]
pub struct FuseArm {
    pub arm_id: u32,
    pub index_oid: u32,
    pub is_table: bool,
    pub nparts: u32,
    pub parts_sig: u64,
    pub snap_id: u64,
    pub parallel: bool,
    pub ordered: bool,
    pub unnest: bool,
    pub param_exec: bool,
    pub cube_served: bool,
    pub dependency: bool,
    pub session_dep: bool,
    pub raise_mask: u64,
    pub route_sig: u64,
    pub jsonqual_sig: u64,
    pub key_spans: Vec<KeySpan>,
    pub time_windows: Vec<TimeWindow>,
}

impl FuseArm {
    pub const fn is_excluded(&self, cursor_exec: bool) -> bool {
        self.param_exec
            || self.cube_served
            || self.dependency
            || self.session_dep
            || (cursor_exec && self.raise_mask != 0)
    }
}

/// Unions two sorted lead-key span lists; returns `None` if the merged span
/// count exceeds [`SIFT_FUSE_MAX_SPANS`] (`sift_agg_fuse_union_keys`).
pub fn union_key_spans(a: &[KeySpan], b: &[KeySpan]) -> Option<Vec<KeySpan>> {
    if a.is_empty() || b.is_empty() {
        return Some(Vec::new());
    }
    let mut merged: Vec<KeySpan> = Vec::with_capacity(a.len() + b.len());
    let (mut ra, mut rb) = (a, b);
    while !ra.is_empty() || !rb.is_empty() {
        let next = if rb.is_empty() || (!ra.is_empty() && ra[0].lo <= rb[0].lo) {
            let s = ra[0];
            ra = &ra[1..];
            s
        } else {
            let s = rb[0];
            rb = &rb[1..];
            s
        };
        if let Some(last) = merged.last_mut()
            && next.lo <= last.hi
        {
            last.hi = last.hi.max(next.hi);
        } else if merged.len() < SIFT_FUSE_MAX_SPANS {
            merged.push(next);
        } else {
            return None;
        }
    }
    Some(merged)
}

/// Returns `true` if `b` is structurally and safety-wise eligible to join `lead`'s cohort.
pub fn arms_may_fuse(lead: &FuseArm, b: &FuseArm, cursor_exec: bool) -> bool {
    lead.arm_id != b.arm_id
        && !lead.is_excluded(cursor_exec)
        && !b.is_excluded(cursor_exec)
        && b.parallel == lead.parallel
        && b.index_oid == lead.index_oid
        && b.is_table == lead.is_table
        && b.nparts == lead.nparts
        && b.parts_sig == lead.parts_sig
        && b.snap_id == lead.snap_id
        && b.ordered == lead.ordered
        && b.unnest == lead.unnest
        && b.route_sig == lead.route_sig
        && b.jsonqual_sig == lead.jsonqual_sig
}
