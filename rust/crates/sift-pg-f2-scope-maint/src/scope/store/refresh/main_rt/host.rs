//! Refreshes a stale summary in place, as [`sift_f2_scope_store::refresh`] decides.
use super::*;
use crate::scope::store::pg::pg_try_copy;
use core::ffi::CStr;
use sift_f2_scope_store::cur_twohop_exec::{JournalStamps, journal_stamps_from_meta};
use sift_f2_scope_store::refresh::{
    CheckpointDiff, JournalEdits, PartsDiff, RefreshHost, RefreshRequest, Refreshed, Rewrite, Stamps, Tier, refresh,
};
use sift_f2_scope_store::refresh_exec::{compute_rebuild_steps, stamps_differ};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
/// The relations, configuration and snapshot a summary is refreshed with.
pub(crate) struct RefreshInput<'a> {
    pub storage: &'a CScopeStorageFull,
    pub heap: *mut sift_abi::HostRel,
    pub store: &'a CF2Store,
    pub base: &'a CScopeCfgFull,
    pub mr: &'a CManifestRead,
    pub snap: *mut sift_abi::HostSnap,
    /// The descriptor of a summary in a relation of its own.
    pub summary: Option<&'a mut sift_pg_base::abi::sift_types::CSiftPartDesc>,
    /// The directory of the table may tell the unchanged parts without reading them.
    pub skip_parts: bool,
    /// Parts newer than this generation wait for the next refresh; 0 takes them all.
    pub frontier: u64,
}
pub(crate) struct RefreshOutcome {
    pub refreshed: Refreshed,
    /// Parts past the frontier were left for the next refresh.
    pub held: bool,
    /// Why the summary has to be rebuilt, if something said so.
    pub reason: Option<&'static CStr>,
}
/// Refreshes `old`, leaving in `out_ref` where the summary is now.
///
/// # Safety
/// The relations are open and locked, `old` is open and the store remains open.
pub(crate) fn refresh_incremental(
    input: RefreshInput<'_>,
    old: &mut SiftScopeMetaC,
    req: &RefreshRequest,
    out_ref: &mut CSiftManifestScopeRef,
) -> Result<RefreshOutcome, SiftError> {
    // SAFETY: by contract.

    let mut host = Refresh::new(input, old, req.cap, out_ref)?;
    let refreshed = refresh(&mut host, req)?;
    host.finish(refreshed)
}
/// A refresh in progress; what it allocates belongs to the current memory context.
struct Refresh<'a> {
    input: RefreshInput<'a>,
    owner: *mut sift_abi::HostRel,
    njournals: usize,
    cap: u64,
    cfg: CScopeCfgFull,
    old: &'a mut SiftScopeMetaC,
    /// The summary with the parts of a compaction, which replaces `old` once composed.
    handed_off: SiftScopeMetaC,
    composed: bool,
    hplan: CScopeHandoffPlan,
    diff: CSiftF2PartDiff,
    changed: SiftConnKeysC,
    edits: Option<&'a mut SiftScopePairMapC>,
    pairs: Option<&'a mut SiftScopePairMapC>,
    budget: CSiftScopeRefreshBudget,
    stamps: JournalStamps,
    out_ref: &'a mut CSiftManifestScopeRef,
    pair_fallback: Option<&'static CStr>,
    held: bool,
    reason: Option<&'static CStr>,
}
impl<'a> Refresh<'a> {
    fn new(
        input: RefreshInput<'a>,
        old: &'a mut SiftScopeMetaC,
        cap: u64,
        out_ref: &'a mut CSiftManifestScopeRef,
    ) -> Result<Self, SiftError> {
        // SAFETY: the relations of the storage are open, the configuration is plain data and the
        // budget measures the context current for the whole refresh.
        let (cfg, owner, njournals, budget) = unsafe {
            let cfg = ptr::read(input.base);
            pg_try_copy(|| {
                let owner = sift_scope_am_owner(input.storage);
                let njournals = sift_pg_scope_njournals(sift_pg_scope_spec_at(&*owner, cfg.ord).cast()).clamp(0, 3);
                let budget = CSiftScopeRefreshBudget::new(sift_host_current_mcxt(), sift_f2s_build_mem(&cfg));
                (cfg, owner, njournals as usize, budget)
            })?
        };
        Ok(Self {
            input,
            owner,
            njournals,
            cap,
            cfg,
            old,
            handed_off: FromZeros::new_zeroed(),
            composed: false,
            hplan: FromZeros::new_zeroed(),
            diff: CSiftF2PartDiff::default(),
            changed: SiftConnKeysC::default(),
            edits: None,
            pairs: None,
            budget,
            stamps: JournalStamps::default(),
            out_ref,
            pair_fallback: None,
            held: false,
            reason: None,
        })
    }
    fn rel(&self) -> *mut sift_abi::HostRel {
        self.input.storage.base.cast()
    }
    /// Names the changed pairs as what the build is for, even if it ends in a rebuild.
    fn note_changed(&self) -> u32 {
        let build = self.input.storage.build;
        if self.changed.n > 0 && !build.is_null() {
            // SAFETY: the build of the storage outlives the refresh.
            unsafe { (*build).trigger = SIFT_DTRIG_SCOPE_PAIRS };
        }
        self.changed.n
    }
    fn active(&self) -> bool {
        self.out_ref.flags & SIFT_SCOPEREF_ACTIVE != 0
    }
    fn report_progress(&self, left: u32) {
        if self.active() {
            let done = u64::from(self.diff.nkept) + u64::from(self.diff.nadded);
            sift_pg_w6a_progress_build_inputs(done, left.into());
        }
    }
    fn rebuild_steps(&self) -> u64 {
        let mr = self.input.mr;
        // SAFETY: the manifest holds `n` entries.
        let entries = { mr.entries() };
        let bytes: Vec<u64> = entries.iter().map(|part| part.total_bytes).collect();
        compute_rebuild_steps(&bytes, self.cap)
    }
    fn finish(&mut self, refreshed: Refreshed) -> Result<RefreshOutcome, SiftError> {
        // SAFETY: the maps and the plan are ours and nothing reads them afterwards.
        unsafe {
            pg_try_copy(|| {
                for map in [self.pairs.take(), self.edits.take()].into_iter().flatten() {
                    spm_free(map);
                }
                handoff_cleanup(self.composed, &mut self.hplan, &mut self.handed_off);
            })?;
        }
        Ok(RefreshOutcome { refreshed, held: self.held, reason: self.reason })
    }
}
impl RefreshHost for Refresh<'_> {
    type Error = SiftError;
    fn compatible(&mut self) -> Result<bool, SiftError> {
        let (store, cfg, old) = (self.input.store, &mut self.cfg, &*self.old);
        // SAFETY: the store is open, and `old` is a summary of it that outlives the configuration.
        pg_try_copy(|| bind_summary(cfg, store, old))
    }
    fn diff_parts(&mut self) -> Result<(), SiftError> {
        let (rel, input, old) = (self.rel(), &self.input, &*self.old);
        if input.skip_parts {
            crate::scope::store::Phase::DiffParts.visit();
        }
        unsafe {
            self.diff =
                pg_try_copy(|| crate::scope::store::refresh::rt::diff_parts(rel, old, input.mr, input.skip_parts))??;
            crate::scope::store::absorb_delta_rt::diff_deltas(input, &self.cfg, old, &mut self.diff)?;
            self.held = self.diff.hold_after(input.frontier);
        }
        Ok(())
    }
    fn parts(&self) -> PartsDiff {
        self.diff.counts()
    }
    fn journal_edits(&mut self) -> Result<Option<JournalEdits>, SiftError> {
        let (owner, ord, snap) = (self.owner, self.cfg.ord, self.input.snap);
        // SAFETY: the relation is open and the maps read are ours.
        unsafe {
            pg_try_copy(|| {
                let cap = self.budget.member_cap();
                let (read, lagged) = PairJournal::new(&*owner, ord, &*self.old, &*snap).refresh_edits(cap, true);
                self.pair_fallback = read.fallback;
                self.changed = read.changed;
                self.edits = read.edits.as_mut();
                if !read.known() {
                    return None;
                }
                let fits = self.edits.as_ref().is_none_or(|m| m.npairs <= self.budget.pair_cap());
                if !fits {
                    if let Some(edits) = self.edits.take() {
                        spm_free(edits);
                    }
                    sift_conn_keys_free(&mut self.changed);
                    return Some(JournalEdits { changed: 0, fits, lagged });
                }
                Some(JournalEdits { changed: self.note_changed(), fits, lagged })
            })
        }
    }
    crate::scope::store::pg::pg_safe_methods! {
        diff_checkpoint(&mut self) -> Result<CheckpointDiff, SiftError> => {
            let steps = self.rebuild_steps();
            let (input, owner, ord) = (&self.input, self.owner, self.cfg.ord);
            let outcome = {
                pg_try_copy(|| {
                    checkpoint_pairs(
                        &*owner,
                        &*input.heap,
                        Some(&*ptr::from_ref(input.store).cast()),
                        &mut self.cfg,
                        &*input.snap,
                        self.old,
                        &self.budget,
                        self.diff.kept_rows + self.diff.added_rows,
                        steps,
                        &mut self.changed,
                        &mut self.edits,
                    )
                })??
            };
            if matches!(outcome, CheckpointDiff::Failed(_)) {
                {
                    pg_try_copy(|| clear_range_resume(&*owner, ord))?
                };
            } else {
                self.note_changed();
            }
            Ok(outcome)
        };
    }
    fn take_stamps(&mut self) -> Result<Stamps, SiftError> {
        let (n, mut why) = (self.njournals, 0);
        let stamps = self.stamps.as_mut_ptr().cast();
        // SAFETY: the owner is open and `stamps` holds the three stamps written.
        unsafe {
            sift_pg_w6a_scope_take(
                &*self.owner,
                self.cfg.ord,
                self.input.snap.cast::<sift_abi::HostSnap>().as_ref(),
                stamps,
                &mut why,
            )?
        };
        if why != SIFT_CONN_OK {
            return Ok(Stamps::Unknown);
        }
        let old = journal_stamps_from_meta(&self.old.hdr.stamps);
        Ok(if stamps_differ(&self.stamps, &old, n) { Stamps::Moved } else { Stamps::Same })
    }
    fn restamp(&mut self) -> Result<bool, SiftError> {
        pg_try_copy(|| self.input.restamp(self.cfg.ord, self.old, &self.stamps, &mut self.budget, self.out_ref))
    }
    crate::scope::store::pg::pg_safe_methods! {
        hand_off(&mut self, restamped: bool) -> Result<bool, SiftError> => {
            let (rel, input) = (self.rel(), &mut self.input);
            // SAFETY: the open summary outlives this copy.
            let mut old = { self.old.alias() };
            if restamped {
                let n = self.njournals;
                for (to, from) in old.hdr.stamps.iter_mut().zip(&self.stamps).take(n) {
                    to[..16].copy_from_slice(from);
                }
            }
            // SAFETY: the relations are open; `old` borrows what the open summary holds.
            let done = {
                pg_try_copy(|| {
                    let read_bloom =
                        sift_f2s_read_bloom(rel.cast::<sift_abi::HostRel>().as_ref(), input.store, &self.cfg, None);
                    sift_f2s_lineage_try_handoff(
                        input.storage,
                        &*rel,
                        &old,
                        &self.diff,
                        read_bloom,
                        &mut *self.out_ref,
                        input.summary.as_deref_mut(),
                    )
                })??
            };
            if done {
                self.report_progress(0);
            }
            Ok(done)
        };
    }
    fn compose(&mut self) -> Result<bool, SiftError> {
        let (rel, store) = (self.rel(), self.input.store);
        self.hplan.pool_budget = (&raw mut self.budget.pool_budget).cast();
        // SAFETY: the relation is open, and `self` stays in place until the plan is freed.
        self.composed = unsafe {
            pg_try_copy(|| {
                let read_bloom = sift_f2s_read_bloom(rel.cast::<sift_abi::HostRel>().as_ref(), store, &self.cfg, None);
                sift_f2s_lineage_compose_handoff(
                    &*rel,
                    &*self.old,
                    &mut self.diff,
                    read_bloom,
                    &mut self.hplan,
                    &mut self.handed_off,
                )
            })??
        };
        Ok(self.composed)
    }
    fn folded(&mut self) -> Result<bool, SiftError> {
        let (rel, diff) = (self.rel(), &self.diff);
        // SAFETY: the relation is open and `diff` holds the retired generations.
        unsafe {
            lineage_has_folded(&*rel, sift_pg_base::guard::opt_slice(diff.retired, diff.nretired as usize), false, None)
        }
    }
    fn tier(&mut self, changed_pairs: u32) -> Result<Tier, SiftError> {
        Ok(self.diff.tier(changed_pairs))
    }
    fn note_skipped(&mut self) -> Result<(), SiftError> {
        sift_pg_w6b_scope_note(c"overlay_skipped", false);
        Ok(())
    }
    fn merge_pairs(&mut self) -> Result<Option<&'static CStr>, SiftError> {
        let (old, changed) = (if self.composed { &self.handed_off } else { &*self.old }, &self.changed);
        if let Some(edits) = self.edits.take() {
            // SAFETY: the summary is open and its pairs take over the edits.
            self.pairs = unsafe {
                let checkpoint = old.pair_ckpt_v2.get();
                let (keys, n) = (changed.keys, changed.n);
                if !checkpoint.is_empty() && pg_try_copy(|| sift_pck2_exact(checkpoint))? {
                    pg_try_copy(|| sift_pck2_overlay_pairmap(checkpoint, edits, keys, n, old.hdr.nkeys))?
                } else {
                    let multiset = old.hdr.flags & SIFT_SMETA_MULTISET != 0;
                    let pairs = pg_try_copy(|| sift_scope_member_pairmap(old))?;
                    sift_f2s_merge_pairs(
                        pairs.as_mut(),
                        edits,
                        sift_pg_base::guard::opt_slice(keys, n as usize),
                        multiset,
                    )?
                }
                .as_mut()
            };
        }
        if self.pairs.is_some() {
            return Ok(None);
        }
        let why = self.pair_fallback;
        #[cfg(feature = "testing")]
        if let Some(why) = why {
            let line = format!("scope pair refresh fallback: reason={}", why.to_string_lossy());
            crate::scope::store::pg_leaf::debug1_str(&line);
        }
        Ok(why)
    }
    fn cap_parts(&mut self, cap: u64) -> Result<bool, SiftError> {
        // SAFETY: `diff` holds the sizes of its added parts.
        pg_try_copy(|| self.diff.cap_added(cap))
    }
    fn write(&mut self, how: Rewrite) -> Result<bool, SiftError> {
        let input = &mut self.input;
        let old = if self.composed { &mut self.handed_off } else { &mut *self.old };
        let pairs = self.pairs.take().map_or(ptr::null_mut(), ptr::from_mut);
        // SAFETY: the relations are open and the writer frees the pairs.
        let written = unsafe {
            pg_try_copy(|| {
                input.write_budgeted(
                    &self.cfg,
                    old,
                    &self.diff,
                    &mut self.changed,
                    pairs,
                    self.out_ref,
                    &mut self.budget,
                    how.composed,
                    how.ranged,
                    &mut self.reason,
                )
            })?
        };
        if written {
            self.report_progress(how.total_added - self.diff.nadded);
            #[cfg(feature = "testing")]
            self.note_folded_rows()?;
        }
        Ok(written)
    }
    fn note_fallback(&mut self, why: &'static CStr) -> Result<(), SiftError> {
        note_fallback_reason(&mut self.reason, why);
        Ok(())
    }
}
#[cfg(feature = "testing")]
impl Refresh<'_> {
    fn note_folded_rows(&self) -> Result<(), SiftError> {
        let (rel, diff, mut rows) = (self.rel(), &self.diff, 0u64);
        // SAFETY: as for `folded`.
        unsafe {
            let retired = sift_pg_base::guard::opt_slice(diff.retired, diff.nretired as usize);
            if lineage_has_folded(&*rel, retired, false, Some(&mut rows))? {
                pg_try_copy(|| sift_pg_w6b_note_folded_rows(rows))?;
            }
            Ok(())
        }
    }
}
