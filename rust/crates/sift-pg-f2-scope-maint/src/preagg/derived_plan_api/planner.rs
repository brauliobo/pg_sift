//! Finds the parts and granules of a base that a derived index has to read again.
use super::deletes::DeleteDiff;
use super::freshness::SourceCheck;
use crate::f2::consts::{F2C_PV_PREAGG_VALIDATE_LOOKUP, F2C_PV_VALIDATE_PART_RECORDS};
use crate::f2::preagg::common::{
    SIFT_CLNG_GRAN_EXACT, SIFT_CLNG_GRANULE_CONCAT, SIFT_CLNG_GRANULE_MAP, SIFT_DDEFER_BUDGET, SIFT_DERIVED_BATCH_CD,
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_UNSETTLED_DV, SIFT_DREBUILD_COL_DELTA,
    SIFT_DREBUILD_DICT_OR_META, SIFT_DREBUILD_DV, SIFT_DREBUILD_LINEAGE, SIFT_DREBUILD_UNSETTLED_DV,
    SIFT_PREAGG_GRANULE, f2c_phase_visit, next_sorted,
};
use crate::f2::preagg::derived_host_plan::CPlanSnapshot;
use crate::f2::preagg::derived_run::sift_host_derived_step_budget_spent;
use crate::host::{
    SiftLookupPlanPartArgs, sift_bsort_end, sift_compact_lineage_read_desc, sift_lookup_plan_ctx_init,
    sift_lookup_plan_part, sift_maint_step_active,
};
use crate::preagg::api::abi::{CDerivedBase, CDerivedOps, CPreaggIndexSpec};
use crate::preagg::derived::abi::{
    SiftDerivedLedger, SiftDerivedPartPlan, SiftDerivedRecord, SiftDerivedResumeCursor, SiftDerivedSourcePart,
};
use crate::preagg::derived::io_read::unsettled_carry_ok;
use crate::shared::{CLookupPartImpact, CSiftCompactLineageView, LookupPlan, LookupView};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::handles::SiftBlockSort;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_derived::host_io::ledger_queries::compute_full_part_dirty_rows;
use sift_f2_derived::ledger_ops::cursor_is_before;
use sift_f2_derived::refresh::effective_dirty_rows;
use sift_f2_wire::abi_consts::derived_cube::{SIFT_DREBUILD_FULL_PART, SIFT_DREBUILD_LOOKUP, SIFT_DREBUILD_NEW_PART};
use sift_host::SiftError;
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::{PgMemCtx, mcxt_delete};
use sift_pg_base::pg::{McxtOps, McxtRef, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::lookup::budget::PlanBudget;
use sift_pg_f2_storage::storage::lookup::impact::{LookupDamage, SiftLookupPlanCtxInitArgs, mark_granules};

const SIFT_DDEFER_CURSOR: u16 = 1 << 2;
const SIFT_DDEFER_UNSETTLED_CARRY: u16 = 1 << 3;
/// The cursor also says up to which generation its round goes, relative to where it stands.
const CURSOR_HAS_TARGET: u32 = 1 << 31;
const MIN_PLAN_READ: u64 = 256 * 1024;

/// What the plan is made for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Purpose {
    /// A refresh goes on from its cursor. `scan_cap` is what it may read of the base, or zero.
    Refresh { cursor: SiftDerivedResumeCursor, scan_cap: u64 },
    /// A report counts all there is to do. An index that is not `ready` has to read every part.
    Health { ready: bool },
}

/// The sums over the parts of a plan.
#[derive(Debug, Default)]
pub(crate) struct PlanTotals {
    pub(crate) total_rows: u64,
    pub(crate) dirty_parts: u64,
    pub(crate) dirty_rows: u64,
    pub(crate) candidate_granules: u64,
    pub(crate) candidate_rows: u64,
    pub(crate) candidate_bytes: u64,
    pub(crate) est_rewrite_bytes: u64,
    pub(crate) lookup_dirty_parts: u64,
    pub(crate) lookup_dirty_granules: u64,
    pub(crate) lookup_kinds: u32,
    pub(crate) rebuild_reasons: u16,
    pub(crate) defer_reasons: u16,
    has_work: bool,
    pub(crate) budget_deferred: bool,
    pub(crate) last_planned_gen: u64,
}

/// What a refresh does with each part of the base. It lives in a memory context of its own.
#[derive(Debug)]
pub(crate) struct DirtyPlan<'a> {
    cx: McxtRef<'a>,
    pub(crate) parts: &'a mut [SiftDerivedPartPlan],
    pub(crate) totals: PlanTotals,
    pub(crate) cursor: SiftDerivedResumeCursor,
    pub(crate) target_gen: u64,
}

/// A derived index and its base as a plan compares them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DerivedPlanInputs<'a> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: &'a HostRel,
    pub(crate) base: &'a CDerivedBase,
    pub(crate) ops: &'a CDerivedOps,
    /// What a preaggregate holds.
    pub(crate) spec: Option<&'a CPreaggIndexSpec>,
    pub(crate) previous: Option<&'a SiftDerivedLedger>,
    pub(crate) snapshot: Option<&'a CPlanSnapshot>,
    /// What the lookup tables hold now, if there are some that can be read.
    pub(crate) lookup: Option<LookupView<'a>>,
    pub(crate) verdict: *mut c_void,
}

/// Where a part lies in the round of a refresh.
#[derive(Clone, Copy, Default)]
struct PlanWindow {
    before_cursor: bool,
    after_target: bool,
}

impl PlanWindow {
    const fn is_inside(self) -> bool {
        !self.before_cursor && !self.after_target
    }
}

/// A part, its first record, and whether all its records are current but for the lookup tables.
struct PlanOpenPart {
    plan: SiftDerivedPartPlan,
    old: Option<SiftDerivedRecord>,
    current: bool,
}

impl PlanOpenPart {
    fn reuse(mut self) -> SiftDerivedPartPlan {
        self.plan.reuse = true;
        self.plan.source.reuse = true;
        self.plan
    }
}

struct Planner<'a> {
    inputs: DerivedPlanInputs<'a>,
    purpose: Purpose,
    may_reuse: bool,
    by_granule: bool,
    budget: &'a PlanBudget,
    lookups: LookupPlan,
    plan: DirtyPlan<'a>,
    sources_found: i32,
    window_started: bool,
}

/// The bytes of the payloads that hold a source.
fn payload_bytes(ledger: &SiftDerivedLedger, src_gen: u64) -> Result<u64, SiftError> {
    let (mut at, mut bytes) = (ledger.lower(src_gen)?, 0);
    while let Some(record) = ledger.next_of(src_gen, &mut at)? {
        bytes += record.part.nbytes;
    }
    Ok(bytes)
}

fn has_deltas(ledger: &SiftDerivedLedger, src_gen: u64) -> Result<bool, SiftError> {
    let mut at = ledger.lower(src_gen)?;
    while let Some(record) = ledger.next_of(src_gen, &mut at)? {
        if record.link.flags & SIFT_DERIVED_BATCH_CD != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

impl PlanTotals {
    fn add(&mut self, part: &mut SiftDerivedPartPlan, purpose: Purpose, window: PlanWindow) {
        self.total_rows += part.source.part.nrows;
        self.lookup_kinds |= part.lookup_kinds;
        self.lookup_dirty_parts += u64::from(part.lookup_dirty_granules > 0);
        self.lookup_dirty_granules += u64::from(part.lookup_dirty_granules);
        self.defer_reasons |= part.defer_reasons;
        if part.reuse || part.unsettled_carry {
            return;
        }
        self.dirty_parts += 1;
        self.dirty_rows += part.dirty_rows;
        self.candidate_granules += u64::from(part.dirty_granules);
        self.candidate_rows += part.candidate_rows;
        self.candidate_bytes += part.candidate_bytes;
        self.est_rewrite_bytes += part.est_rewrite_bytes;
        self.rebuild_reasons |= part.rebuild_reasons;
        if matches!(purpose, Purpose::Refresh { .. }) {
            part.before_cursor = window.before_cursor;
            part.after_target = window.after_target;
            if window.is_inside() {
                self.has_work = true;
            } else {
                part.defer_reasons |= SIFT_DDEFER_CURSOR;
                self.defer_reasons |= SIFT_DDEFER_CURSOR;
            }
        }
    }
}

impl<'a> DirtyPlan<'a> {
    crate::scope::store::pg::pg_safe_methods! {
            /// Plans what to do with `sources`, which are in the order of their generations.
            ///
            /// # Safety
            /// The relations are open, and what the inputs point to is valid for `'a`.
            pub(crate) build(inputs: DerivedPlanInputs<'a>, sources: &[SiftDerivedSourcePart], purpose: Purpose,) -> Result<Self, SiftError> => {
    // SAFETY: the plan ends before the context that its caller works in.
            let cx = { McxtRef::from_raw(ptr::null_mut()) }.child(c"sift derived dirty plan")?;
            cx.switch(|| Planner::new(inputs, sources.len(), purpose, cx)?.run(sources))
            };
        }

    crate::scope::store::pg::pg_safe_methods! {
            /// [`build`](Self::build) for the sources that `sorted` gives, which ends here.
            ///
            /// # Safety
            /// As for `build`, and `sorted` is a finished sort of source parts.
            pub(crate) from_sorted(inputs: DerivedPlanInputs<'a>, sorted: core::ptr::NonNull<SiftBlockSort>, purpose: Purpose,) -> Result<Self, SiftError> => {
    let mut sources = Vec::<SiftDerivedSourcePart>::new();
            // SAFETY: the caller upholds the same contract, and each entry of the sort is one part.
            {
                guard(|| {
                    while let Some(source) = next_sorted(sorted)? {
                        sources.push(source);
                    }
                    sift_bsort_end(sorted.as_ptr().cast());
                    Ok::<_, SiftError>(())
                })??;
                Self::build(inputs, &sources, purpose)
            }
            };
        }

    /// Frees the plan and everything that was read for it.
    pub(crate) fn free(self) {
        // SAFETY: the plan made the context, and nothing else borrows from it.
        unsafe { mcxt_delete(self.cx.as_ptr()) };
    }
}

impl<'a> Planner<'a> {
    crate::scope::store::pg::pg_safe_methods! {
            new(inputs: DerivedPlanInputs<'a>, nparts: usize, purpose: Purpose, cx: McxtRef<'a>) -> Result<Self, SiftError> => {
    #[cfg(feature = "testing")]
            // SAFETY: a counter of this backend.
            {
                super::sift_test_dirty_plan_builds += 1;
            }
            let (cursor, cap, may_reuse) = match purpose {
                Purpose::Refresh { cursor, scan_cap } => {
                    let capped = sift_maint_step_active() && scan_cap > 0 && scan_cap < u64::MAX;
                    (cursor, if capped { scan_cap.max(MIN_PLAN_READ) } else { 0 }, inputs.previous.is_some())
                }
                Purpose::Health { ready } => (SiftDerivedResumeCursor::default(), 0, ready),
            };
            let by_granule = inputs.spec.is_some_and(|spec| {
                spec.granularity == SIFT_PREAGG_GRANULE as i32
                    || !spec.lookup.decl.is_null()
                    || inputs.previous.is_some_and(|ledger| ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
            });
            let parts = cx.alloc_zeroed_slice(nparts)?;
            let plan = DirtyPlan { cx, parts, totals: PlanTotals::default(), cursor, target_gen: 0 };
            let budget: &PlanBudget = cx.alloc(PlanBudget::new(cap))?;
            let (lookups, window_started, sources_found) = (LookupPlan::default(), false, 0);
            let mut planner =
                Self { inputs, purpose, may_reuse, by_granule, budget, lookups, plan, sources_found, window_started };
            planner.open_lookups()?;
            Ok(planner)
            };
        }

    fn open_lookups(&mut self) -> Result<(), SiftError> {
        let (Some(spec), Some(ledger), true) = (self.inputs.spec, self.inputs.previous, self.may_reuse) else {
            return Ok(());
        };
        let DerivedPlanInputs { index, lookup: Some(view), verdict, .. } = self.inputs else {
            return Ok(());
        };
        let args = SiftLookupPlanCtxInitArgs {
            lctx: &mut self.lookups,
            index,
            spec: ptr::from_ref(spec).cast(),
            ledger,
            view,
            verdict,
            cx: self.plan.cx,
            budget: Some(self.budget),
        };
        // SAFETY: `DirtyPlan::build` promises that the inputs are valid.
        guard(|| sift_lookup_plan_ctx_init(args))?
    }

    fn run(mut self, sources: &[SiftDerivedSourcePart]) -> Result<DirtyPlan<'a>, SiftError> {
        let last_gen = sources.last().map_or(0, |source| source.part.part_gen);
        let cursor = self.plan.cursor;
        let refresh = matches!(self.purpose, Purpose::Refresh { .. });
        if refresh {
            let target = cursor.src_gen + u64::from(cursor.flags & !CURSOR_HAS_TARGET);
            let has_target = cursor.flags & CURSOR_HAS_TARGET != 0 && cursor.src_gen != 0 && !sources.is_empty();
            self.plan.target_gen = if has_target { target } else { last_gen };
        }
        for (at, source) in sources.iter().enumerate() {
            let (src_gen, target) = (source.part.part_gen, self.plan.target_gen);
            let window = PlanWindow {
                before_cursor: cursor_is_before(&cursor, src_gen),
                after_target: target != 0 && src_gen > target,
            };
            self.plan_step(at, source, window)?;
        }
        let totals = &self.plan.totals;
        if refresh && !totals.has_work && !totals.budget_deferred && cursor.src_gen != 0 {
            self.start_new_round(sources, last_gen)?;
        }
        if let (false, true, Some(ledger)) = (refresh, self.may_reuse, self.inputs.previous)
            && self.plan.totals.dirty_parts == 0
        {
            let gone = u64::try_from(ledger.source_count()? - self.sources_found).unwrap_or(0);
            self.plan.totals.dirty_parts = gone;
            self.plan.totals.candidate_granules = gone;
        }
        Ok(self.plan)
    }

    /// Nothing is left between the cursor and its target, so the parts outside are next.
    fn start_new_round(&mut self, sources: &[SiftDerivedSourcePart], last_gen: u64) -> Result<(), SiftError> {
        self.plan.totals = PlanTotals::default();
        self.plan.cursor = SiftDerivedResumeCursor::default();
        self.plan.target_gen = last_gen;
        self.sources_found = 0;
        self.window_started = false;
        for (at, source) in sources.iter().enumerate() {
            let part = &mut self.plan.parts[at];
            if part.before_cursor || part.after_target {
                self.plan_step(at, source, PlanWindow::default())?;
            } else {
                self.sources_found += i32::from(part.has_old);
                self.plan.totals.add(part, self.purpose, PlanWindow::default());
            }
        }
        Ok(())
    }

    /// Whether this step found work and may not read more to find the rest.
    fn budget_spent(&self) -> bool {
        let Purpose::Refresh { scan_cap, .. } = self.purpose else {
            return false;
        };
        let totals = &self.plan.totals;
        self.window_started
            && totals.has_work
            && (self.budget.is_exhausted()
                || (scan_cap > 0 && scan_cap < u64::MAX && totals.candidate_bytes >= scan_cap)
                || (sift_maint_step_active() && sift_host_derived_step_budget_spent()))
    }

    fn plan_step(&mut self, at: usize, source: &SiftDerivedSourcePart, window: PlanWindow) -> Result<(), SiftError> {
        let deferred = window.is_inside() && self.budget_spent();
        let opened = self.open_part(source)?;
        let mut part = if deferred || !window.is_inside() {
            self.plan_later(opened, deferred)?
        } else {
            self.budget.charge(size_of::<SiftDerivedRecord>() as u64);
            self.plan_part(opened)?
        };
        let totals = &mut self.plan.totals;
        if deferred {
            totals.total_rows += source.part.nrows;
            totals.defer_reasons |= part.defer_reasons;
            totals.budget_deferred |= part.budget_deferred;
        } else {
            if window.is_inside() {
                self.window_started = true;
                totals.last_planned_gen = source.part.part_gen;
            }
            totals.add(&mut part, self.purpose, window);
        }
        self.plan.parts[at] = part;
        Ok(())
    }

    fn open_part(&mut self, source: &SiftDerivedSourcePart) -> Result<PlanOpenPart, SiftError> {
        let previous = self.inputs.previous;
        let old = match previous {
            Some(ledger) => ledger.find(source.part.part_gen)?.map(|(_, record)| record),
            None => None,
        };
        self.sources_found += i32::from(old.is_some());
        let covered = previous.is_none_or(|ledger| {
            ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS
                || old.as_ref().is_some_and(|record| record.granule_span() > 0)
        });
        let current = match (previous, &old) {
            (Some(ledger), Some(old)) if covered && self.may_reuse => {
                let DerivedPlanInputs { index, base, ops, spec, snapshot, lookup, .. } = self.inputs;
                // SAFETY: `DirtyPlan::build` promises that the inputs are valid.
                let check = unsafe { SourceCheck::new(index, ops, base, snapshot, spec, ledger, lookup.is_none()) };
                check.checked(source, old)?
            }
            _ => false,
        };
        let mut plan = SiftDerivedPartPlan::new_zeroed();
        plan.source = *source;
        plan.has_old = old.is_some();
        plan.covered = covered;
        plan.ngranules = source.part.ngranules.max(1);
        Ok(PlanOpenPart { plan, old, current })
    }

    /// Asks what the changed lookup tables mean for a part, or whether they mean nothing when there is no `damage`.
    fn check_lookups(
        &self,
        source: &SiftDerivedSourcePart,
        damage: Option<LookupDamage<'_>>,
    ) -> Result<bool, SiftError> {
        let DerivedPlanInputs { index, base, spec, previous: Some(ledger), lookup: Some(view), verdict, .. } =
            self.inputs
        else {
            return Ok(true);
        };
        let args = SiftLookupPlanPartArgs {
            index,
            base,
            spec: spec.map_or(ptr::null(), ptr::from_ref).cast(),
            source,
            ledger,
            view,
            verdict,
            lctx: &self.lookups,
            note_stats: damage.is_some() && matches!(self.purpose, Purpose::Refresh { .. }),
            damage,
        };
        // SAFETY: `DirtyPlan::build` promises that the inputs are valid.
        guard(|| sift_lookup_plan_part(args))?
    }

    /// Plans a part that this step does not work on: it stays when it is current.
    fn plan_later(&self, mut part: PlanOpenPart, deferred: bool) -> Result<SiftDerivedPartPlan, SiftError> {
        if part.current && self.check_lookups(&part.plan.source, None)? {
            return Ok(part.reuse());
        }
        if deferred {
            part.plan.budget_deferred = true;
            part.plan.defer_reasons = SIFT_DDEFER_BUDGET;
        } else {
            part.plan.read_whole();
            part.plan.rebuild_reasons =
                if part.old.is_some() { SIFT_DREBUILD_FULL_PART } else { SIFT_DREBUILD_NEW_PART };
        }
        Ok(part.plan)
    }

    fn plan_part(&self, mut opened: PlanOpenPart) -> Result<SiftDerivedPartPlan, SiftError> {
        let part = &mut opened.plan;
        let source = part.source;
        let desc = &source.part;
        let has_dv = desc.dv_blk != INVALID_BLOCK_NUMBER;
        let unsettled = has_dv && desc.flags & SIFT_PART_FLAG_DV_SETTLED as u16 == 0;
        let known = self.inputs.spec.is_some() && opened.old.is_some() && part.covered && self.may_reuse;
        let mut dirty = vec![0u64; part.ngranules.div_ceil(64) as usize];
        let mut lookups_current = true;
        if known && self.inputs.lookup.is_some() {
            f2c_phase_visit(F2C_PV_PREAGG_VALIDATE_LOOKUP);
            f2c_phase_visit(F2C_PV_VALIDATE_PART_RECORDS);
            let mut impact = CLookupPartImpact::default();
            let damage = LookupDamage { impact: &mut impact, dirty: &mut dirty };
            lookups_current = self.check_lookups(&source, Some(damage))?;
            part.lookup_kinds = impact.kinds;
            if !lookups_current {
                part.lookup_dirty_granules = impact.dirty_granules;
                part.rebuild_reasons |= SIFT_DREBUILD_LOOKUP;
            }
        }
        if opened.current && lookups_current {
            return Ok(opened.reuse());
        }
        if let Some(previous) = self.inputs.previous {
            if known
                && unsettled
                && !source.patched
                && lookups_current
                && unsettled_carry_ok(previous, desc.part_gen, self.by_granule)?
            {
                part.unsettled_carry = true;
                part.defer_reasons |= SIFT_DDEFER_UNSETTLED_CARRY;
                return Ok(opened.plan);
            }
            if self.inputs.ops.merge_part.is_some()
                && opened.old.is_none()
                && let Some(bytes) = self.lineage_bytes(&source, previous)?
            {
                part.has_lineage = true;
                part.rebuild_reasons |= SIFT_DREBUILD_LINEAGE;
                part.est_rewrite_bytes = if bytes > 0 { bytes } else { desc.nbytes };
                return Ok(opened.plan);
            }
            if let (true, Some(spec), Some(old)) = (known, self.inputs.spec, &opened.old)
                && (self.by_granule
                    || old.link.flags & SIFT_DERIVED_PART_PARTIALS != 0
                    || (!source.patched && has_dv && !unsettled))
            {
                let stale = DirtyGranules { bits: dirty, base_current: opened.current, lookups_current };
                return self.plan_granules(opened.plan, spec, previous, old.link.src_ndead, stale);
            }
        }
        let old_dead = opened.old.as_ref().map_or(0, |old| old.link.src_ndead);
        part.read_whole();
        (part.dirty_rows, part.rebuild_reasons) = compute_full_part_dirty_rows(
            part.has_old,
            desc.nrows,
            desc.ndead,
            u64::from(old_dead),
            part.lookup_dirty_granules,
            part.rebuild_reasons,
            source.patched,
        );
        if source.patched {
            part.rebuild_reasons |= SIFT_DREBUILD_COL_DELTA;
        }
        if has_dv {
            part.rebuild_reasons |= if unsettled { SIFT_DREBUILD_UNSETTLED_DV } else { SIFT_DREBUILD_DV };
        }
        Ok(opened.plan)
    }

    /// Plans a part of which only some granules have to be read.
    fn plan_granules(
        &self,
        mut part: SiftDerivedPartPlan,
        spec: &CPreaggIndexSpec,
        previous: &SiftDerivedLedger,
        old_dead: u32,
        mut stale: DirtyGranules,
    ) -> Result<SiftDerivedPartPlan, SiftError> {
        let source = part.source;
        let (desc, ng, cursor) = (&source.part, part.ngranules, self.plan.cursor);
        let resumes = cursor.src_gen == desc.part_gen && cursor.granule < ng;
        let first = if resumes { cursor.granule } else { 0 };
        let deltas = !stale.base_current && (source.patched || has_deltas(previous, desc.part_gen)?);
        // SAFETY: the scratch ends in this function.
        let scratch = PgMemCtx::growing(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift derived part plan")?;
        let (granules, rows, bytes) = scratch.mcxt().switch(|| {
            // SAFETY: `DirtyPlan::build` promises that the inputs are valid.
            let diff = DeleteDiff::open(&self.inputs, spec, previous, &source, self.by_granule)?;
            self.budget.charge(diff.bytes_read());
            if !stale.base_current {
                part.rebuild_reasons |= diff.compare(&mut stale.bits)?;
            }
            if deltas && diff.compare_deltas(&mut stale.bits)? {
                part.rebuild_reasons |= SIFT_DREBUILD_COL_DELTA;
            }
            Ok::<_, SiftError>(diff.sum_marked(&stale.bits, first))
        })?;
        drop(scratch);
        part.dirty_granules = granules;
        part.candidate_rows = rows;
        part.candidate_bytes = bytes;
        if granules == 0 && first == 0 {
            if !stale.base_current && stale.lookups_current && part.rebuild_reasons == 0 {
                return Ok(PlanOpenPart { plan: part, old: None, current: true }.reuse());
            }
            mark_granules(&mut stale.bits, 0..ng);
            part.read_whole();
            part.rebuild_reasons |= SIFT_DREBUILD_DICT_OR_META;
        }
        // SAFETY: the plan owns the copy until it frees its context.
        unsafe {
            part.dirty = CountedArray::copy_in(self.plan.cx, &stale.bits)?;
            #[cfg(feature = "testing")]
            if !stale.bits.is_empty() {
                let items = part.dirty.as_ptr();
                if items == stale.bits.as_ptr()
                    || sift_pg_sys::pg::GetMemoryChunkContext(items.cast_mut().cast()) != self.plan.cx.as_ptr().cast()
                {
                    return Err(SiftError::invariant("dirty granules must live in the refresh plan context"));
                }
            }
        }
        let dead_delta = desc.ndead.abs_diff(u64::from(old_dead));
        let dead = if dead_delta > 0 { dead_delta } else { desc.ndead };
        let other_changes = part.lookup_dirty_granules > 0
            || part.rebuild_reasons & (SIFT_DREBUILD_LOOKUP | SIFT_DREBUILD_DICT_OR_META) != 0
            || (desc.ndead == 0 && part.rebuild_reasons & SIFT_DREBUILD_COL_DELTA != 0);
        part.dirty_rows = effective_dirty_rows(dead, part.candidate_rows, other_changes);
        let stored = match payload_bytes(previous, desc.part_gen)? {
            0 => desc.nbytes,
            bytes => bytes,
        };
        part.est_rewrite_bytes = (stored * u64::from(part.dirty_granules)).div_ceil(u64::from(ng));
        Ok(part)
    }

    /// The bytes of the payloads that a compacted part can be merged from, or `None` when it has to be read.
    fn lineage_bytes(
        &self,
        source: &SiftDerivedSourcePart,
        previous: &SiftDerivedLedger,
    ) -> Result<Option<u64>, SiftError> {
        let part = &source.part;
        if previous.is_empty()
            || source.patched
            || part.dv_blk != INVALID_BLOCK_NUMBER
            || part.ndead != 0
            || part.col_delta_nblocks != 0
        {
            return Ok(None);
        }
        // SAFETY: the scratch ends in this function.
        let scratch = PgMemCtx::growing(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift derived plan lineage")?;
        let mut lineage = CSiftCompactLineageView::default();
        // SAFETY: `DirtyPlan::build` promises that the base is valid. What the view points to is in the scratch.
        let (found, sources, granules, blooms) = unsafe {
            let found = scratch.mcxt().switch(|| {
                let desc = &*ptr::from_ref(part).cast();
                guard(|| {
                    sift_compact_lineage_read_desc(
                        &*self.inputs.base.rel,
                        desc,
                        source.part_id,
                        Some(previous),
                        &mut lineage,
                    )
                })
            })?;
            let ngranules = if lineage.hdr.ngranules == part.ngranules { part.ngranules as usize } else { 0 };
            (
                found,
                opt_slice(lineage.sources, lineage.hdr.nsources as usize),
                opt_slice(lineage.grans, ngranules),
                opt_slice(lineage.gran_att_bloom, ngranules),
            )
        };
        if !found || lineage.hdr.out_nrows != part.nrows {
            return Ok(None);
        }
        let settled = |src_gen| {
            let record = previous.find(src_gen)?;
            Ok::<_, SiftError>(record.map(|(_, record)| record.link.flags & SIFT_DERIVED_UNSETTLED_DV == 0))
        };
        let by_granule = lineage.hdr.flags & (SIFT_CLNG_GRANULE_MAP | SIFT_CLNG_GRANULE_CONCAT as u32) != 0;
        let att_bloom = self.inputs.spec.map_or(0, |spec| spec.att_bloom);
        if self.by_granule && by_granule {
            let mut any = false;
            for origin in sources {
                match settled(origin.src_gen)? {
                    Some(false) => return Ok(None),
                    known => any |= known.is_some(),
                }
            }
            if !any {
                return Ok(None);
            }
        } else if att_bloom != 0 && !granules.is_empty() && !blooms.is_empty() {
            let from = granules[0].src_idx;
            let unchanged = granules.iter().zip(blooms).zip(0..).all(|((granule, bloom), at)| {
                granule.flags & SIFT_CLNG_GRAN_EXACT != 0
                    && granule.src_idx == from
                    && granule.src_granule == at
                    && bloom & att_bloom == 0
            });
            match sources.get(from as usize) {
                Some(origin) if unchanged && settled(origin.src_gen)? == Some(true) => {}
                _ => return Ok(None),
            }
        } else {
            for origin in sources {
                if settled(origin.src_gen)? != Some(true) {
                    return Ok(None);
                }
            }
        }
        let mut bytes = 0u64;
        for origin in sources {
            bytes = bytes.saturating_add(payload_bytes(previous, origin.src_gen)?);
        }
        Ok(Some(bytes))
    }
}

/// The granules of a part that are known to have changed, and what the look at them has to add.
struct DirtyGranules {
    bits: Vec<u64>,
    base_current: bool,
    lookups_current: bool,
}
