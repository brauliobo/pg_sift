//! Sizing, shared layout and refresh classification of parallel derived builds.

use sift_abi::pg::PG_MAX_ALLOC_SIZE;
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor;

use crate::record::DerivedRecord;

pub const SOURCE_PART_BYTES: u64 = 320;
pub const DIRTY_RANGE_BYTES: u64 = 16;
pub const PREAGG_RANGE_BYTES: u64 = 48;
pub(crate) const PAG_AGG_CAP: u64 = 64 << 20;
pub(crate) const PAG_EXPLICIT_SLACK: u64 = 16 << 20;
const RECORD_BYTES: u64 = DerivedRecord::WIRE_SIZE as u64;
const MAX_RECORDS: u64 = PG_MAX_ALLOC_SIZE as u64 / RECORD_BYTES;

pub const DEFER_BUDGET: u16 = 1 << 0;
pub(crate) const DEFER_LOCK_WAITER: u16 = 1 << 1;
pub const DEFER_CURSOR: u16 = 1 << 2;
pub(crate) const DEFER_UNSETTLED_CARRY: u16 = 1 << 3;

#[inline]
const fn maxalign(n: u64) -> u64 {
    (n + 7) & !7
}

/// Byte offsets of the arrays a dirty-range refresh shares after its source parts.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedDirtyLayout {
    pub records_off: u64,
    pub ranges_off: u64,
    pub priors_off: u64,
    pub bytes: u64,
}

#[must_use]
pub const fn dirty_layout(n: u32, record_cap: u32, ndirty: u32, npriors: u32) -> SiftDerivedDirtyLayout {
    let records_off = maxalign(n as u64 * SOURCE_PART_BYTES);
    let ranges_off = records_off + maxalign(record_cap as u64 * RECORD_BYTES);
    let priors_off = ranges_off + maxalign(ndirty as u64 * DIRTY_RANGE_BYTES);
    SiftDerivedDirtyLayout {
        records_off,
        ranges_off,
        priors_off,
        bytes: priors_off + maxalign(npriors as u64 * RECORD_BYTES),
    }
}

/// Ledger records a dirty-range refresh may emit, when they fit one allocation.
#[must_use]
pub fn dirty_record_cap(spans: impl Iterator<Item = (u32, u32)>) -> Option<u32> {
    let cap: u64 = spans.map(|(first, end)| u64::from(end.saturating_sub(first).max(1))).sum();
    (cap <= MAX_RECORDS).then_some(cap as u32)
}

/// What the index specification allows a parallel build to split.
#[derive(Copy, Clone, Debug, Default)]
pub struct BuildSpec {
    pub preagg: bool,
    pub granular: bool,
    pub lookup: bool,
    pub dict_leaves: bool,
}

#[derive(Copy, Clone, Debug)]
pub struct SourceShape {
    pub ngranules: u32,
    pub splittable: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedBuildShape {
    pub nworkers: i32,
    pub nranges: i32,
    pub record_cap: u32,
    pub batched: bool,
}

/// How a full build over `parts` is shared among up to `requested` workers.
#[must_use]
pub fn build_shape(
    spec: BuildSpec,
    parts: impl ExactSizeIterator<Item = SourceShape> + Clone,
    requested: i32,
) -> Option<SiftDerivedBuildShape> {
    let n = i32::try_from(parts.len()).ok()?;
    let first = parts.clone().next()?;
    let batched = spec.preagg && spec.granular && !spec.lookup;
    let independent = spec.preagg && !spec.lookup && !spec.dict_leaves;
    let by_range = independent && n == 1 && first.ngranules >= 2 && first.splittable;
    let nworkers = requested.min(if by_range { (first.ngranules / 2) as i32 } else { n - 1 });
    if nworkers < 1 {
        return None;
    }
    let per_granule = batched || (spec.preagg && (spec.granular || spec.lookup) && n > 1);
    let record_cap = if per_granule {
        parts.map(|p| u64::from(p.ngranules.max(1))).sum()
    } else if spec.preagg && n > 1 {
        n as u64
    } else {
        0
    };
    (record_cap <= MAX_RECORDS).then_some(SiftDerivedBuildShape {
        nworkers,
        nranges: if by_range { nworkers + 1 } else { 0 },
        record_cap: record_cap as u32,
        batched,
    })
}

/// The granules `first..end` of range `at` when `nranges` participants split one part.
#[must_use]
pub const fn range_span(ngranules: u32, nranges: u32, at: u32) -> (u32, u32) {
    let (n, parts, at) = (ngranules as u64, nranges as u64, at as u64);
    ((at * n / parts) as u32, ((at + 1) * n / parts) as u32)
}

/// Bytes of the range buffer and of the whole shared part area of a full build.
#[must_use]
pub fn build_bytes(shape: SiftDerivedBuildShape, n: u32, share: u64, budget: u64) -> (u64, u64) {
    let range_bytes = if shape.nranges == 0 {
        0
    } else if shape.batched {
        (share / 4).clamp(65536, PAG_EXPLICIT_SLACK / 2)
    } else {
        budget.min(PAG_AGG_CAP)
    };
    let fixed = u64::from(n) * SOURCE_PART_BYTES + u64::from(shape.record_cap) * RECORD_BYTES;
    let headers = shape.nranges as u64 * PREAGG_RANGE_BYTES;
    (range_bytes, fixed + headers + range_bytes)
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum PartDisp {
    CleanCarry = 0,
    UnsettledCarry = 1,
    DeferredCarry = 2,
    DeferredPending = 3,
    Lineage = 4,
    Rebuild = 5,
}

/// The planned state of one dirty source part.
#[derive(Copy, Clone, Debug, Default)]
pub struct PartPlanFlags {
    pub reuse: bool,
    pub unsettled_carry: bool,
    pub has_old: bool,
    pub covered: bool,
    pub has_lineage: bool,
    pub before_cursor: bool,
    pub after_target: bool,
    pub budget_deferred: bool,
}

/// Disposition of a source part and the deferral reason it adds.
#[must_use]
pub const fn part_disp(p: PartPlanFlags, budget_defer: bool) -> (PartDisp, u16) {
    let deferred = if p.has_old && p.covered { PartDisp::DeferredCarry } else { PartDisp::DeferredPending };
    if p.reuse {
        (PartDisp::CleanCarry, 0)
    } else if p.unsettled_carry {
        (PartDisp::UnsettledCarry, DEFER_UNSETTLED_CARRY)
    } else if p.before_cursor || p.after_target {
        (deferred, DEFER_CURSOR)
    } else if p.budget_deferred || budget_defer {
        (deferred, DEFER_BUDGET)
    } else if p.has_lineage {
        (PartDisp::Lineage, 0)
    } else {
        (PartDisp::Rebuild, 0)
    }
}

/// What the caller does with a source part the refresh scan just classified.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ScanAction {
    Keep = 0,
    SplitDirty = 1,
    SplitAdd = 2,
    Whole = 3,
    Abort = 4,
}

/// Running totals of the parallel refresh classification.
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedRefreshScan {
    pub cap: u64,
    pub admitted_bytes: u64,
    pub last_dirty_gen: u64,
    pub par_min: i32,
    pub ndirty_parts: i32,
    pub total_dirty: i32,
    pub preagg: bool,
    pub by_granule: bool,
    pub part_preagg: bool,
    pub granule_links: bool,
    pub deferred_before: bool,
    pub deferred_after: bool,
    pub deferred_target: bool,
    pub has_patched: bool,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ScanPart {
    pub flags: PartPlanFlags,
    pub part_gen: u64,
    pub patched: bool,
    pub admit_bytes: u64,
}

impl SiftDerivedRefreshScan {
    #[must_use]
    pub(crate) const fn can_range_split(&self) -> bool {
        self.by_granule || self.part_preagg
    }

    pub fn step(&mut self, p: ScanPart, defer_reasons: &mut u16) -> (PartDisp, ScanAction) {
        let over_cap = self.cap > 0 && self.admitted_bytes >= self.cap;
        let (disp, reason) = part_disp(p.flags, over_cap && self.ndirty_parts >= self.par_min);
        *defer_reasons |= reason;
        (disp, self.admit(p, disp))
    }

    fn admit(&mut self, p: ScanPart, disp: PartDisp) -> ScanAction {
        if matches!(disp, PartDisp::CleanCarry | PartDisp::UnsettledCarry) {
            return ScanAction::Keep;
        }
        if p.flags.before_cursor || p.flags.after_target {
            self.deferred_before |= p.flags.before_cursor;
            self.deferred_target |= p.flags.after_target;
            return ScanAction::Keep;
        }
        self.total_dirty += 1;
        match disp {
            PartDisp::DeferredCarry | PartDisp::DeferredPending => {
                self.deferred_after = true;
                return ScanAction::Keep;
            }
            PartDisp::Lineage => return ScanAction::Keep,
            _ => {}
        }
        self.has_patched |= p.patched;
        let action = if self.by_granule {
            ScanAction::SplitDirty
        } else if self.part_preagg && !(self.granule_links && p.flags.has_old) {
            ScanAction::SplitAdd
        } else if self.preagg && p.flags.has_old {
            return ScanAction::Abort;
        } else {
            ScanAction::Whole
        };
        self.admitted_bytes += p.admit_bytes;
        self.last_dirty_gen = p.part_gen;
        if action == ScanAction::Whole || self.can_range_split() {
            self.ndirty_parts += 1;
        }
        action
    }

    /// Whether the refresh has ranges to bisect and share among workers.
    #[must_use]
    pub const fn splits_ranges(&self, ndirty: i32, candidate_granules: u64) -> bool {
        self.can_range_split() && ndirty > 0 && (!self.by_granule || candidate_granules >= 2)
    }

    /// Where the next step resumes, and whether one is owed.
    #[must_use]
    pub fn outcome(
        &self,
        lineage: SiftDerivedResumeCursor,
        lineage_left: bool,
        target_gen: u64,
    ) -> (bool, Option<SiftDerivedResumeCursor>) {
        let more = self.deferred_before || self.deferred_after || self.deferred_target || lineage_left;
        let next = if lineage_left {
            Some((lineage.src_gen, lineage.granule))
        } else if self.deferred_after {
            Some((self.last_dirty_gen.max(lineage.src_gen), 0))
        } else {
            None
        };
        let cursor = next.map(|(gen_, g)| SiftDerivedResumeCursor::with_target(gen_, g, target_gen));
        (more, cursor)
    }
}

/// Resume split bounds for a dirty part when a refresh resumes mid-part.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ResumeSplit {
    pub carried_prefix: (u32, u32),
    pub dirty_range: (u32, u32),
}

/// Whether a parallel refresh may resume at `cursor_granule` (`0` = part boundary).
#[must_use]
pub const fn parallel_resume_allowed(by_granule: bool, cursor_granule: u32) -> bool {
    cursor_granule == 0 || by_granule
}

/// Carried prefix `[0, start)` and active dirty range `[start, ngranules)` for a
/// mid-part resume, or `None` when serial fallback is required.
#[must_use]
pub const fn plan_resume_split(by_granule: bool, cursor_granule: u32, ngranules: u32) -> Option<ResumeSplit> {
    if !parallel_resume_allowed(by_granule, cursor_granule) {
        return None;
    }
    let start = if cursor_granule < ngranules { cursor_granule } else { 0 };
    Some(ResumeSplit { carried_prefix: (0, start), dirty_range: (start, ngranules) })
}

/// Whether a single dirty `part_preagg` (`!by_granule`) part can dispatch via
/// intra-part `by_range` parallel build.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub const fn single_part_preagg_by_range_ok(
    by_granule: bool,
    part_preagg: bool,
    ndirty_parts: i32,
    ndirty_ranges: i32,
    has_lookup: bool,
    has_dict_leaves: bool,
    patched: bool,
    has_dv: bool,
    ngranules: u32,
) -> bool {
    !by_granule
        && part_preagg
        && ndirty_parts == 1
        && ndirty_ranges == 1
        && !has_lookup
        && !has_dict_leaves
        && !patched
        && !has_dv
        && ngranules >= 2
}
