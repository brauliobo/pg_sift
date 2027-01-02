//! Whether stored summaries that were made with lookup tables still agree with them.
use super::PreaggMergeJob;
use crate::f2::consts::SIFT_DERIVED_LOOKUP_STAMPS;
use crate::f2::preagg::common::{SIFT_DERIVED_PART_ID, sift_part_open_desc};
use crate::f2::preagg::pdl::preagg::sift_derived_list_stamps_current;
use crate::host::{SiftLookupPlanCtxInitArgs, sift_lookup_plan_ctx_init};
use crate::preagg::api::abi::CPreaggIndexSpec;
use crate::preagg::derived::abi::{SiftDerivedLedger, SiftDerivedRecord};
use crate::preagg::lookup::deps::SiftDerivedListPart;
use crate::preagg::lookup::orch::{
    sift_derived_list_dirty_view, sift_derived_list_view_cache, sift_host_lookup_cache_reset_scratch,
};
use crate::preagg::lookup::rdep::sift_lookup_rdep_dirty_granules;
use crate::preagg::lookup::read_api::{
    sift_derived_list_granule_dependent, sift_derived_list_load_deps, sift_derived_list_matches_view,
    sift_derived_list_open_plan, sift_derived_list_refs_match,
};
use crate::shared::{LookupPlan, LookupView};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_derived::lookup::{MergeSlotAction, decide_merge_slot_rdep};
use sift_f2_preagg::merge_runs_exec::LookupState;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::mcxt::PgMemCtx;
use sift_pg_base::pg::{McxtOps, guard};
use sift_pg_f2_storage::storage::lookup::impact::sift_lookup_route_record_pruned;

/// The keys of an open payload that changed in the lookup tables.
struct ChangedKeys {
    /// No granule of the payload depends on a lookup table.
    bypass_only: bool,
    /// The bits below say which granules have a changed key.
    count: Option<u32>,
    bits: Vec<u8>,
}

/// What the lookup tables mean for the payload that was asked for last.
enum PayloadState {
    Unusable,
    /// Every granule is current. `compared` says that keys were compared for it, not only stamps.
    Current {
        ngranules: u32,
        compared: bool,
    },
    Open {
        list: *mut SiftDerivedListPart,
        ngranules: u32,
        changed: Option<ChangedKeys>,
    },
}

/// Compares stored summaries with the lookup tables that a refresh sees.
pub(super) struct LookupCheck<'a> {
    index: &'a HostRel,
    spec: &'a CPreaggIndexSpec,
    previous: &'a SiftDerivedLedger,
    view: LookupView<'a>,
    plan: LookupPlan,
    payload: Option<(SiftDerivedRecord, PayloadState)>,
    payload_cx: PgMemCtx<'a>,
    /// What `plan` points to.
    _plan_cx: PgMemCtx<'a>,
}

impl<'a> LookupCheck<'a> {
    /// Returns `None` if the refresh sees no lookup tables.
    ///
    pub fn open(job: &PreaggMergeJob<'a>, view: Option<LookupView<'a>>) -> Result<Option<Self>, SiftError> {
        let Some(view) = view.filter(|view| view.snapshot().is_some()) else {
            return Ok(None);
        };
        let (index, spec, previous) = (job.cubes.index, job.cubes.spec, job.previous);
        let plan_cx = PgMemCtx::growing(job.cx, c"sift merge lookup ctx")?;
        let mut plan = LookupPlan::default();
        // SAFETY: the job has the index open, and the context lives as long as the plan.
        guard(|| {
            sift_lookup_plan_ctx_init(SiftLookupPlanCtxInitArgs {
                lctx: &mut plan,
                index,
                spec: ptr::from_ref(spec).cast(),
                ledger: previous,
                view,
                verdict: previous.verdict,
                cx: plan_cx.mcxt(),
                budget: None,
            })
        })??;
        let payload_cx = PgMemCtx::growing(job.cx, c"sift merge lookup plan")?;
        Ok(Some(Self { index, spec, previous, view, plan, payload: None, payload_cx, _plan_cx: plan_cx }))
    }

    /// Whether the granule at `slot` of a stored payload agrees with the lookup tables.
    ///
    /// # Safety
    /// The record is one of the index.
    pub fn state(&mut self, record: &SiftDerivedRecord, slot: u32) -> Result<LookupState, SiftError> {
        if record.link.derived_gen == 0 {
            return Ok(LookupState::Unusable);
        }
        if self.plan.cert_all_clean && record.part.ngranules > 0 {
            let is_stored = slot < record.part.ngranules;
            return Ok(if is_stored { LookupState::Current } else { LookupState::Unusable });
        }
        // SAFETY: the caller upholds the same contract.
        {
            if self.payload.as_ref().is_none_or(|(open, _)| !open.shares_payload(record)) {
                self.payload = None;
                self.payload_cx.reset()?;
                let state = self.payload_cx.mcxt().switch(|| guard(|| self.open_payload(record)))?;
                self.payload = Some((*record, state));
            }
            guard(|| self.slot_state(slot))?
        }
    }

    /// Opens the list of a payload in the current context, unless its routes or its stamps say enough.
    ///
    /// # Safety
    /// Here and below: as for [`state`](Self::state), and a guard catches the errors that PostgreSQL raises.
    fn open_payload(&self, record: &SiftDerivedRecord) -> PayloadState {
        let (index, spec, view) = (self.index.as_ptr(), ptr::from_ref(self.spec).cast(), self.view.handle.as_ptr());
        let (previous, mut stamps_matched) = (self.previous, false);
        // SAFETY: the caller upholds the same contract, and the view outlives the check.
        unsafe {
            if record.part.ngranules > 0
                && sift_lookup_route_record_pruned(
                    self.index,
                    &self.plan,
                    previous,
                    record,
                    sift_pg_base::pg::borrow::PgRef::from_raw(spec),
                    self.view,
                    &mut stamps_matched,
                )
            {
                return PayloadState::Current { ngranules: record.part.ngranules, compared: !stamps_matched };
            }
            let part = sift_part_open_desc(index, &record.part, SIFT_DERIVED_PART_ID);
            let list = sift_derived_list_open_plan(index, part);
            let Some(open) = list.as_mut() else {
                return PayloadState::Unusable;
            };
            if previous.lookup_certified {
                open.hdr.set_stamps(&previous.certified_lookup);
            } else if record.link.flags & SIFT_DERIVED_LOOKUP_STAMPS != 0 {
                open.hdr.set_stamps(&record.lookup_stamp);
            }
            if !sift_derived_list_matches_view(&*list, &*view) {
                return PayloadState::Unusable;
            }
            let ngranules = (*part).hdr().ngranules;
            if sift_derived_list_stamps_current(previous.verdict.cast(), list, self.view.snapshot().as_ptr()) {
                return PayloadState::Current { ngranules, compared: false };
            }
            PayloadState::Open { list, ngranules, changed: None }
        }
    }

    fn slot_state(&mut self, slot: u32) -> Result<LookupState, SiftError> {
        let Some((_, state)) = &mut self.payload else {
            return Ok(LookupState::Unusable);
        };
        let (list, ngranules, changed) = match state {
            PayloadState::Current { ngranules, compared } if slot < *ngranules => {
                return Ok(current(*compared));
            }
            PayloadState::Open { list, ngranules, changed } if slot < *ngranules => (*list, *ngranules, changed),
            _ => return Ok(LookupState::Unusable),
        };
        let source = ptr::from_ref(&self.spec.lookup).cast();
        // SAFETY: the caller upholds the same contract. The list is open, and has the granule.
        unsafe {
            let cache = sift_derived_list_view_cache(source, self.spec.plan.ncols, self.view.handle.as_ptr());
            if cache.is_null() {
                return Ok(LookupState::Unusable);
            }
            if changed.is_none() {
                *changed = Some(
                    self.payload_cx.mcxt().switch(|| guard(|| changed_keys(&mut *list, ngranules, cache.as_ref())))?,
                );
            }
            if let Some(ChangedKeys { bypass_only, count, bits }) = changed {
                let action = decide_merge_slot_rdep(*bypass_only, count.is_some(), count.unwrap_or(0), bits, slot);
                if let MergeSlotAction::Clean { exact_match } = action {
                    return Ok(current(exact_match));
                }
            }
            if !sift_derived_list_granule_dependent(&*list, slot) {
                return Ok(LookupState::Current);
            }
            let mut route_changed = false;
            let same = sift_derived_list_refs_match(&*list, slot, &*cache, Some(&mut route_changed));
            sift_host_lookup_cache_reset_scratch(cache);
            Ok(match (same, route_changed) {
                (true, false) => current(true),
                (true, true) => LookupState::RouteOnly,
                (false, _) => LookupState::Changed,
            })
        }
    }
}

crate::scope::store::pg::pg_safe_fns! {
    /// Finds the granules of a list with a changed key, in the current context.
    changed_keys(list: &mut SiftDerivedListPart, ngranules: u32, cache: Option<&sift_abi::HostLookupCache>,) -> ChangedKeys => {
// SAFETY: the caller has the list open, and the cache is that of the view.
    {
        sift_derived_list_load_deps(Some(list));
        let list = &*list;
        if list.is_bypass_only() {
            return ChangedKeys { bypass_only: true, count: None, bits: Vec::new() };
        }
        let dirty = sift_derived_list_dirty_view(cache.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), &list.hdr);
        let mut bits = vec![0; ngranules.div_ceil(8) as usize];
        let count = sift_lookup_rdep_dirty_granules(list, ngranules, dirty, &mut bits);
        ChangedKeys { bypass_only: false, count, bits }
    }
    };
}

crate::scope::store::pg::pg_safe_fns! {
    /// A granule that is current. `compared` says that its keys were compared, not only stamps.
    current(compared: bool) -> LookupState => {
#[cfg(feature = "testing")]
    // SAFETY: a counter of this backend.
    {
        crate::preagg::sift_preagg_refresh_stats.lookup_exact_matches += i64::from(compared);
    }
    let _ = compared;
    LookupState::Current
    };
}
