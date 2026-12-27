//! What `sift.status` reports about a derived index: how far behind it is and what it is owed.

use core::ffi::CStr;

use sift_f2_fsm::tail_enough;
use sift_f2_wire::caps::SiftDerivedState;

const EXACT_DIAG_LINKS: u64 = 512;
const EXACT_DIAG_PARTS: u32 = 32;

/// The dirtiness summary of one derived index.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedDirty {
    pub dirty_parts: i64,
    pub dirty_granules: i64,
    pub dirty_rows: i64,
    pub est_rewrite_bytes: i64,
    pub version_lag: u64,
    pub exact: bool,
    pub dirty_known: bool,
    pub base_behind: bool,
    pub col_delta_present: bool,
    pub resume_pending: bool,
    pub lookup_dirty: bool,
    pub lookup_unknown: bool,
    pub metadata_only_handoff: bool,
    pub full_rebuild: bool,
    pub pairs_dirty: bool,
    pub pairs_lock_busy: bool,
    pub lookup_kinds: u32,
    pub lookup_dirty_parts: i64,
    pub lookup_dirty_granules: i64,
}

impl SiftDerivedDirty {
    /// Counts a whole base part as dirty.
    pub fn add_part(&mut self, ngranules: u32, nrows: u64, nbytes: u64) {
        self.dirty_parts += 1;
        self.dirty_granules += i64::from(ngranules.max(1));
        self.dirty_rows += nrows as i64;
        self.est_rewrite_bytes += nbytes as i64;
    }

    /// Whether nothing at all can have changed, so only column deltas could leave work.
    #[must_use]
    pub const fn quiet(&self) -> bool {
        !self.base_behind
            && !self.resume_pending
            && !self.lookup_dirty
            && !self.lookup_unknown
            && !self.pairs_dirty
    }

    const fn has_work(&self) -> bool {
        self.dirty_parts > 0 || self.dirty_granules > 0 || self.metadata_only_handoff
    }

    const fn only_lookups(&self) -> bool {
        self.lookup_dirty_parts > 0
            && self.dirty_parts == self.lookup_dirty_parts
            && self.dirty_granules == self.lookup_dirty_granules
    }

    /// Whether the report needs to know if a refresh is owed at all.
    #[must_use]
    pub const fn lag_asks_refresh(&self, scope: bool) -> bool {
        if self.exact {
            return self.base_behind && !self.has_work() && !scope;
        }
        !self.resume_pending
            && !self.base_behind
            && !scope
            && !self.lookup_dirty
            && self.col_delta_present
            && !self.lookup_unknown
    }

    /// Whether the report needs to know if the pairs relation of a scope changed.
    #[must_use]
    pub const fn lag_asks_pairs(&self, scope: bool, needs_refresh: bool) -> bool {
        self.exact
            && scope
            && !self.pairs_dirty
            && !self.pairs_lock_busy
            && !(self.base_behind && (self.has_work() || (!scope && needs_refresh)))
    }

    /// Why the index lags, or `None` when it does not.
    #[must_use]
    pub fn lag_text(
        &self,
        scope: bool,
        needs_refresh: bool,
        pairs_changed: bool,
        lookup_label: &str,
    ) -> Option<String> {
        if self.exact {
            self.exact_lag(scope, needs_refresh, pairs_changed, lookup_label)
        } else {
            self.estimated_lag(scope, needs_refresh)
        }
    }

    fn exact_lag(&self, scope: bool, needs: bool, pairs: bool, label: &str) -> Option<String> {
        let (parts, granules) = (self.dirty_parts, self.dirty_granules);
        let (bytes, lag) = (self.est_rewrite_bytes, self.version_lag);
        let mode = if self.full_rebuild {
            "full rebuild"
        } else {
            "incremental refresh"
        };
        let counts = format!(
            "({parts} dirty part(s), {granules} dirty granule(s), ~{bytes} bytes to rewrite)"
        );
        if self.base_behind && (self.has_work() || (!scope && needs)) {
            let head =
                format!("Derived index needs {mode}, {lag} manifest version(s) behind its base");
            return Some(if self.has_work() {
                format!("{head} {counts}")
            } else {
                head
            });
        }
        if !scope && self.only_lookups() {
            let (lp, lg) = (self.lookup_dirty_parts, self.lookup_dirty_granules);
            return Some(format!(
                "Derived index is behind lookup changes ({label}: {lp} dirty part(s), \
                 {lg} dirty granule(s), ~{bytes} bytes to rewrite)"
            ));
        }
        if scope && (self.pairs_dirty || pairs) {
            return Some(if granules > 0 {
                format!(
                    "Derived index has {granules} dirty granule(s) (~{bytes} bytes to rewrite) \
                     behind changes to its pairs relation"
                )
            } else {
                "Derived index is behind changes to its pairs relation".to_owned()
            });
        }
        self.has_work()
            .then(|| format!("Derived index needs {mode} behind its base {counts}"))
    }

    fn estimated_lag(&self, scope: bool, needs: bool) -> Option<String> {
        let text = if self.resume_pending {
            "Derived index has an incremental partial refresh in progress"
        } else if self.base_behind {
            return Some(format!(
                "Derived index needs incremental refresh, {} manifest version(s) behind its base",
                self.version_lag
            ));
        } else if !scope && self.lookup_dirty {
            "Derived index is behind lookup changes"
        } else if scope && self.pairs_dirty {
            "Derived index is behind changes to its pairs relation"
        } else if !scope && self.col_delta_present && !self.lookup_unknown && needs {
            "Derived index needs incremental refresh behind its base"
        } else {
            return None;
        };
        Some(text.to_owned())
    }
}

/// Sizes that decide whether status may walk the whole ledger.
#[derive(Copy, Clone, Debug)]
pub struct DiagSizes {
    pub links: u64,
    pub base_partitions: u32,
    pub base_rows: u64,
    pub granule_rows: u64,
    pub epoch_pages: i32,
}

#[must_use]
pub fn within_diag_budget(s: DiagSizes) -> bool {
    s.links <= EXACT_DIAG_LINKS
        && s.base_partitions <= EXACT_DIAG_PARTS
        && s.base_rows.div_ceil(s.granule_rows.max(1)) <= EXACT_DIAG_LINKS
        && s.epoch_pages <= 1
}

/// The `maint_due` job a healthy or lagging derived index is owed.
#[derive(Copy, Clone, Debug)]
pub struct DueInput {
    pub state: u8,
    pub lagging: bool,
    pub scope: bool,
    pub reusable_blocks: u64,
    pub high_water: i64,
    pub rel_blocks: i64,
    pub tail_blocks: i64,
}

#[must_use]
pub fn maint_due(i: DueInput, d: &SiftDerivedDirty) -> Option<&'static CStr> {
    if i.state == SiftDerivedState::Stale as u8 {
        return Some(c"derived_rebuild");
    }
    if i.state == SiftDerivedState::Building as u8 {
        return Some(c"derived_refresh");
    }
    if i.state != SiftDerivedState::Ready as u8 {
        return None;
    }
    let owed = i.lagging
        || d.base_behind
        || d.pairs_dirty
        || d.lookup_dirty
        || d.resume_pending
        || d.dirty_granules > 0
        || d.dirty_parts > 0;
    if owed {
        return Some(if i.scope {
            c"scope_refresh"
        } else {
            c"derived_refresh"
        });
    }
    let high_water = u32::try_from(i.high_water.max(0)).unwrap_or(u32::MAX);
    (tail_enough(i.reusable_blocks, high_water, false)
        && (i.tail_blocks > 0 || i.rel_blocks > i.high_water))
        .then_some(c"tail_shrink")
}

/// The `state` column of a derived index whose ledger could be read.
#[must_use]
pub const fn state_label(state: u8, failures: u32, busy: bool) -> &'static CStr {
    let ready = state == SiftDerivedState::Ready as u8;
    if failures > 0 && (ready || state == SiftDerivedState::Building as u8) {
        return c"failing";
    }
    if busy && ready {
        return c"maintaining";
    }
    match SiftDerivedState::from_u8(state) {
        Some(SiftDerivedState::Building) => c"building",
        Some(SiftDerivedState::Ready) => c"ready",
        Some(SiftDerivedState::Detached) => c"detached",
        _ => c"stale",
    }
}

/// Whether one planned part can be refreshed without rebuilding all of it.
#[must_use]
pub const fn part_is_incremental(
    reuse: bool,
    has_lineage: bool,
    ngranules: u32,
    dirty_granules: u32,
) -> bool {
    reuse || has_lineage || (ngranules > 0 && dirty_granules < ngranules)
}

/// Whether status may report the dirty granules the last refresh recorded.
#[must_use]
pub const fn cached_diag_applies(
    ready: bool,
    d: &SiftDerivedDirty,
    synced: u64,
    base: u64,
) -> bool {
    if !ready {
        return base == synced;
    }
    !d.base_behind && d.resume_pending && !d.lookup_dirty && !d.lookup_unknown && !d.pairs_dirty
}
