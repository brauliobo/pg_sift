//! Standby transient-vs-persistent disambiguation, persistence/retry FSM,
//! and Format-2 generation-tracked `QuarSet` (`src/core/quarantine/{quarantine,set}.c`).

use core::sync::atomic::{AtomicU64, Ordering};
use std::collections::HashSet;

use sift_shm::{LEVEL_NONE, LEVEL_QUAR_SHM, LockToken, RelFileLocator, ShmLock};

use crate::types::{QUAR_ASK_RETRY_US, QuarEntry, QuarSkip};

/// Outcome of disambiguating a corruption sighting on primary vs hot standby.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DamageDisposition {
    /// On a hot standby during replay, a single unflagged read may observe a torn
    /// multi-page WAL record; treat as transient and do not permanently quarantine.
    TransientStandbyRead,
    /// Confirmed persistent corruption (primary node, or standby with Block 0 flag /
    /// confirmed repeated damage): publish into `QuarShm`.
    ConfirmQuarantine,
}

/// Disambiguate a corruption sighting between transient standby replay races and
/// persistent index corruption.
///
/// Mirrors the standby rule in `src/core/quarantine/quarantine.c`:
/// - Primary (`!in_recovery`): always confirms quarantine immediately.
/// - Standby (`in_recovery`): only confirms quarantine if Block 0 already carries
///   `SIFT_META_QUARANTINED` (`meta_flagged`) or the caller explicitly confirmed
///   persistent damage across a re-read (`confirmed_persistent`).
#[inline]
pub const fn disambiguate_damage(
    in_recovery: bool,
    meta_flagged: bool,
    confirmed_persistent: bool,
) -> DamageDisposition {
    if !in_recovery || meta_flagged || confirmed_persistent {
        DamageDisposition::ConfirmQuarantine
    } else {
        DamageDisposition::TransientStandbyRead
    }
}

/// Lifecycle state of an index within the quarantine persistence FSM.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum QuarPersistState {
    Healthy,
    LocalPending,
    ConfirmedInShm,
    Spilled,
    PersistedOnDisk,
    Unflaggable,
}

/// Action recommended by the persistence/retry FSM for a quarantined index.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum QuarPersistAction {
    /// Nothing to schedule (healthy, already persisted, unflaggable, or on standby).
    NoAction,
    /// Schedule a `SIFT_MK_QUARANTINE_MARK` background step to WAL-log Block 0.
    ScheduleMark,
    /// Previous mark request expired (`>= QUAR_ASK_RETRY_US`) without persistence: retry.
    RetryMark,
    /// Still within the `QUAR_ASK_RETRY_US` window of an earlier ask: wait.
    WaitForMark,
}

/// Derive the current [`QuarPersistState`] from entry + spill + metapage flags.
#[inline]
pub fn classify_state(
    entry: Option<&QuarEntry>,
    in_spill: bool,
    meta_flagged: bool,
) -> QuarPersistState {
    if meta_flagged {
        return QuarPersistState::PersistedOnDisk;
    }
    if in_spill {
        return QuarPersistState::Spilled;
    }
    let Some(e) = entry else {
        return QuarPersistState::Healthy;
    };
    if !e.used {
        return QuarPersistState::Healthy;
    }
    if e.unflaggable {
        return QuarPersistState::Unflaggable;
    }
    if e.persisted {
        return QuarPersistState::PersistedOnDisk;
    }
    if e.confirmed {
        QuarPersistState::ConfirmedInShm
    } else {
        QuarPersistState::LocalPending
    }
}

/// Evaluate whether a quarantined index needs a `SIFT_MK_QUARANTINE_MARK` worker ask.
pub fn evaluate_persistence(
    entry: Option<&QuarEntry>,
    in_spill: bool,
    meta_flagged: bool,
    in_recovery: bool,
    now_us: i64,
) -> (QuarPersistState, QuarPersistAction) {
    let state = classify_state(entry, in_spill, meta_flagged);
    if in_recovery {
        // Standbys cannot write Block 0; they rely on `QuarShm` / `spill[]` until WAL arrives.
        return (state, QuarPersistAction::NoAction);
    }
    match state {
        QuarPersistState::Healthy
        | QuarPersistState::LocalPending
        | QuarPersistState::PersistedOnDisk
        | QuarPersistState::Unflaggable => (state, QuarPersistAction::NoAction),
        QuarPersistState::Spilled => (state, QuarPersistAction::ScheduleMark),
        QuarPersistState::ConfirmedInShm => {
            let asked_at = entry.map_or(0, |e| e.asked_at);
            if asked_at == 0 {
                (state, QuarPersistAction::ScheduleMark)
            } else if now_us.saturating_sub(asked_at) >= QUAR_ASK_RETRY_US {
                (state, QuarPersistAction::RetryMark)
            } else {
                (state, QuarPersistAction::WaitForMark)
            }
        }
    }
}

/// Decision for a write, VACUUM, or scan entering a potentially quarantined index.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum QuarGuardDecision {
    /// Index is healthy; execute normally.
    Proceed,
    /// Write or VACUUM must skip the index and emit a rate-limited WARNING.
    SkipOperation(QuarSkip),
    /// Scan opened with a stale plan made before quarantine: invalidate plans & raise SQLSTATE 40001.
    RefuseScanRetry40001,
}

/// Evaluate guard action when entering an operation of `kind` on an index.
#[inline]
pub const fn evaluate_guard(
    known_out: bool,
    meta_flagged: bool,
    kind: QuarSkip,
) -> QuarGuardDecision {
    if !known_out && !meta_flagged {
        return QuarGuardDecision::Proceed;
    }
    match kind {
        QuarSkip::Scan => QuarGuardDecision::RefuseScanRetry40001,
        QuarSkip::Write | QuarSkip::Vacuum => QuarGuardDecision::SkipOperation(kind),
    }
}

/// Format-2 shared quarantine set (`src/core/quarantine/set.c`).
///
/// Tracks relations that detected damage at page-validation boundaries before
/// mutating shared buffers or WAL. Backends check a single atomic `generation`
/// load and only refresh their local mirror when `generation` advances.
#[derive(Debug)]
pub struct QuarSet {
    members: ShmLock<HashSet<RelFileLocator>, LEVEL_QUAR_SHM>,
    generation: AtomicU64,
}

impl QuarSet {
    pub fn new() -> Self {
        Self {
            members: ShmLock::new(HashSet::new(), 0),
            generation: AtomicU64::new(1),
        }
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn add(&self, loc: RelFileLocator, tok: &mut LockToken<LEVEL_NONE>) -> bool {
        let (mut guard, _) = self.members.write(tok);
        let inserted = guard.insert(loc);
        if inserted {
            self.generation.fetch_add(1, Ordering::Release);
        }
        inserted
    }

    pub fn remove(&self, loc: RelFileLocator, tok: &mut LockToken<LEVEL_NONE>) -> bool {
        let (mut guard, _) = self.members.write(tok);
        let removed = guard.remove(&loc);
        if removed {
            self.generation.fetch_add(1, Ordering::Release);
        }
        removed
    }

    pub fn has(&self, loc: RelFileLocator, tok: &LockToken<LEVEL_NONE>) -> bool {
        let (guard, _) = self.members.read(tok);
        guard.contains(&loc)
    }

    pub fn count(&self, tok: &LockToken<LEVEL_NONE>) -> usize {
        let (guard, _) = self.members.read(tok);
        guard.len()
    }

    pub fn snapshot(&self, tok: &LockToken<LEVEL_NONE>) -> (u64, HashSet<RelFileLocator>) {
        let (guard, _) = self.members.read(tok);
        (self.generation(), guard.clone())
    }
}

impl Default for QuarSet {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-backend generation-cached mirror of [`QuarSet`].
#[derive(Clone, Debug, Default)]
pub struct QuarSetBackendCache {
    cached_gen: u64,
    local: HashSet<RelFileLocator>,
    refreshes: u64,
}

impl QuarSetBackendCache {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub const fn refreshes(&self) -> u64 {
        self.refreshes
    }

    /// O(1) generation-checked membership test.
    pub fn has(&mut self, set: &QuarSet, loc: RelFileLocator, tok: &LockToken<LEVEL_NONE>) -> bool {
        let cur_gen = set.generation();
        if self.cached_gen != cur_gen {
            let (snap_gen, snap) = set.snapshot(tok);
            self.local = snap;
            self.cached_gen = snap_gen;
            self.refreshes += 1;
        }
        self.local.contains(&loc)
    }
}
