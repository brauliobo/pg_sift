//! Pure-Rust maintenance step, RSS trim, blocker, hold-tracker, and backoff policies.

use crate::types::{MaintMode, PacerTier, SkipReason, StepOutcome};

/// RSS trim action chosen by [`decide_rss_trim`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum RssTrimAction {
    None = 0,
    HeapTrim = 1,
    FullTrim = 2,
}

/// Evaluates whether a maintenance worker should trim caches / OS heap.
pub const fn decide_rss_trim(
    budget_bytes: u64,
    soft_pct: u64,
    rss_before: u64,
    cache_bytes: u64,
    heap_free_bytes: u64,
) -> RssTrimAction {
    let soft_limit = (budget_bytes / 100) * soft_pct;
    let full_trim = (soft_limit > 0 && rss_before >= soft_limit)
        || (budget_bytes > 0 && cache_bytes > budget_bytes / 4)
        || (rss_before == 0 && soft_limit > 0 && cache_bytes >= soft_limit);
    if full_trim {
        return RssTrimAction::FullTrim;
    }
    let eighth = budget_bytes / 8;
    let cap_64m = 64 * 1024 * 1024;
    let bounded = if eighth < cap_64m { eighth } else { cap_64m };
    let heap_thresh = if bounded > 1024 * 1024 {
        bounded
    } else {
        1024 * 1024
    };
    if budget_bytes > 0 && heap_free_bytes >= heap_thresh {
        RssTrimAction::HeapTrim
    } else {
        RssTrimAction::None
    }
}

/// Returns whether a maintenance step kind + partition uses `RowExclusiveLock` (vs `ShareUpdateExclusiveLock`).
pub const fn step_uses_row_exclusive_lock(kind: u32, part_id: u64) -> bool {
    let is_part_parallel = part_id != 0
        && matches!(
            kind,
            1 /* SLAB_FLUSH */
            | 2 /* PEND_DEL_FOLD */
            | 3 /* COMPACT_PART */
            | 11 /* COMPACT_L2 */
            | 13 /* L0_SETTLE */
        );
    kind == 0 /* QUARANTINE_MARK */ || kind == 5 /* BM25_MERGE */ || is_part_parallel
}

/// Computes F1/BM25 maintenance backoff in milliseconds from metapage failure bits.
pub const fn kind_backoff_ms(
    meta_failures: u32,
    naptime_ms: i64,
    p0_drain: bool,
    backoff_limit_ms: i64,
) -> i64 {
    let cap = if p0_drain { 30_000 } else { backoff_limit_ms };
    let shift = if meta_failures > 20 {
        20
    } else {
        meta_failures
    };
    let shifted = naptime_ms.saturating_mul(1i64 << shift);
    if shifted < cap { shifted } else { cap }
}

const fn pg_sixbit(b: u8) -> i32 {
    ((b.wrapping_sub(b'0')) & 0x3F) as i32
}

/// PostgreSQL SQLSTATE packer (matches `MAKE_SQLSTATE(c1,c2,c3,c4,c5)`).
pub const fn pg_sqlstate(code: &[u8; 5]) -> i32 {
    pg_sixbit(code[0])
        | (pg_sixbit(code[1]) << 6)
        | (pg_sixbit(code[2]) << 12)
        | (pg_sixbit(code[3]) << 18)
        | (pg_sixbit(code[4]) << 24)
}

/// SQLSTATE category mask (first 2 characters = low 12 bits).
pub(crate) const fn pg_sqlstate_category(code: i32) -> i32 {
    code & 0x0FFF
}

/// Classifies a PostgreSQL `ErrorData` caught during a maintenance step.
///
/// Returns `(skip_reason, step_outcome, is_transient)`.
pub const fn classify_pg_step_error(
    sqlerrcode: i32,
    msg_has_quarantined: bool,
    msg_has_relocation: bool,
    msg_has_build_mismatch: bool,
) -> (SkipReason, StepOutcome, bool) {
    const LOCK_NOT_AVAILABLE: i32 = pg_sqlstate(b"55P03");
    const DEADLOCK_DETECTED: i32 = pg_sqlstate(b"40P01");
    const OPERATOR_INTERVENTION: i32 = pg_sqlstate(b"57000");
    const SNAPSHOT_TOO_OLD: i32 = pg_sqlstate(b"72000");
    const FEATURE_NOT_SUPPORTED: i32 = pg_sqlstate(b"0A000");
    const OBJECT_NOT_IN_PREREQ: i32 = pg_sqlstate(b"55000");
    const INSUFFICIENT_RESOURCES: i32 = pg_sqlstate(b"53000");

    if sqlerrcode == LOCK_NOT_AVAILABLE
        || sqlerrcode == DEADLOCK_DETECTED
        || pg_sqlstate_category(sqlerrcode) == OPERATOR_INTERVENTION
    {
        return (SkipReason::LockBusy, StepOutcome::Busy, true);
    }
    if sqlerrcode == SNAPSHOT_TOO_OLD {
        return (SkipReason::SnapshotHeld, StepOutcome::Deferred, true);
    }
    if sqlerrcode == FEATURE_NOT_SUPPORTED {
        return (SkipReason::UnsupportedCap, StepOutcome::Deferred, true);
    }
    if sqlerrcode == OBJECT_NOT_IN_PREREQ && msg_has_quarantined {
        return (SkipReason::DepQuarantined, StepOutcome::Deferred, true);
    }
    if sqlerrcode == OBJECT_NOT_IN_PREREQ && msg_has_build_mismatch {
        return (SkipReason::UnsupportedCap, StepOutcome::Deferred, true);
    }
    if sqlerrcode == INSUFFICIENT_RESOURCES && msg_has_relocation {
        return (
            SkipReason::InsufficientRelocSpace,
            StepOutcome::Deferred,
            true,
        );
    }
    (SkipReason::Error, StepOutcome::Failed, false)
}

/// Name of a derived refresh trigger (`SiftDerivedTrigger`).
pub const fn derived_trigger_name(trigger: u8) -> Option<&'static str> {
    match trigger {
        1 => Some("base_dv"),
        2 => Some("base_l0"),
        3 => Some("lookup_journal"),
        4 => Some("scope_pairs"),
        5 => Some("manual"),
        _ => None,
    }
}

/// Name of a pacer mode (`SiftPacerMode`).
pub const fn pacer_mode_name(mode: u32) -> &'static str {
    match mode {
        1 => "moderate",
        2 => "throttled",
        3 => "deferred",
        _ => "full",
    }
}

/// Formats a rebuild-reason bitmask into a comma-separated string (`history_rebuild_reasons`).
pub fn format_rebuild_reasons(mask: u16) -> Option<String> {
    const NAMES: [&str; 8] = [
        "new_part",
        "dv",
        "unsettled_dv",
        "col_delta",
        "lookup",
        "lineage",
        "dict_or_meta",
        "full_part",
    ];
    if mask == 0 {
        return None;
    }
    let mut out = String::new();
    for (i, name) in NAMES.iter().enumerate() {
        if (mask & (1u16 << i)) == 0 {
            continue;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(name);
    }
    if out.is_empty() { None } else { Some(out) }
}

#[derive(Debug)]
pub struct CapacityBlockerMessageArgs {
    pub configured_max: i32,
    pub effective_max: i32,
    pub mode: MaintMode,
    pub async_on: bool,
    pub in_recovery: bool,
    pub legacy_workers: i32,
    pub other_bgworkers: i32,
    pub max_worker_processes: i32,
}
/// Formats the capacity blocker string (or `None`) matching `core/maint/inspect.c::capacity_blocker`.
pub fn capacity_blocker_message(
    CapacityBlockerMessageArgs {
        configured_max,
        effective_max,
        mode,
        async_on,
        in_recovery,
        legacy_workers,
        other_bgworkers,
        max_worker_processes,
    }: CapacityBlockerMessageArgs,
) -> Option<String> {
    if configured_max == 0 {
        return Some("sift.max_maint_workers is 0".to_owned());
    }
    if mode == MaintMode::Local {
        return Some("shared maintenance queue unavailable".to_owned());
    }
    if effective_max == 0 && async_on && !in_recovery {
        if legacy_workers >= configured_max {
            return Some(format!(
                "sift.max_maint_workers = {configured_max} leaves 0 maintenance worker slots ({legacy_workers} legacy workers)"
            ));
        }
        return Some(format!(
            "max_worker_processes = {max_worker_processes} leaves 0 maintenance worker slots (sift.max_maint_workers = {configured_max}, other_bgworkers = {other_bgworkers})"
        ));
    }
    None
}

/// Worker blocker message matching `sift_maint_worker_blocker`.
pub fn worker_blocker_message(
    CapacityBlockerMessageArgs {
        configured_max,
        effective_max,
        mode,
        async_on,
        in_recovery,
        legacy_workers,
        other_bgworkers,
        max_worker_processes,
    }: CapacityBlockerMessageArgs,
) -> Option<String> {
    if in_recovery {
        return None;
    }
    if !async_on {
        return Some("sift.async_maintenance is off".to_owned());
    }
    capacity_blocker_message(CapacityBlockerMessageArgs {
        configured_max,
        effective_max,
        mode,
        async_on,
        in_recovery,
        legacy_workers,
        other_bgworkers,
        max_worker_processes,
    })
}

/// Capacity of the per-backend vacuum relation-hold table (`REL_HELD_MAX`).
pub const REL_HELD_MAX: usize = 16;

/// One active vacuum hold in a backend (`core/maint/sched_vacuum.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BackendRelHold {
    pub db: u32,
    pub rel: u32,
    pub subxid: u32,
    pub sweep_seq: u64,
    pub settled: bool,
}

/// Per-backend vacuum relation-hold state machine.
#[derive(Clone, Debug, Default)]
pub struct BackendRelHoldTable {
    entries: [BackendRelHold; REL_HELD_MAX],
    len: usize,
}

impl BackendRelHoldTable {
    pub const fn new() -> Self {
        Self {
            entries: [BackendRelHold {
                db: 0,
                rel: 0,
                subxid: 0,
                sweep_seq: 0,
                settled: false,
            }; REL_HELD_MAX],
            len: 0,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn is_full(&self) -> bool {
        self.len >= REL_HELD_MAX
    }

    pub fn find(&self, db: u32, rel: u32) -> Option<usize> {
        (0..self.len)
            .rev()
            .find(|&i| self.entries[i].db == db && self.entries[i].rel == rel)
    }

    pub fn get(&self, idx: usize) -> Option<BackendRelHold> {
        if idx < self.len {
            Some(self.entries[idx])
        } else {
            None
        }
    }

    pub fn push(&mut self, hold: BackendRelHold) -> Option<usize> {
        if self.len >= REL_HELD_MAX {
            return None;
        }
        let idx = self.len;
        self.entries[idx] = hold;
        self.len += 1;
        Some(idx)
    }

    pub fn set_sweep_seq(&mut self, idx: usize, seq: u64) {
        if idx < self.len {
            self.entries[idx].sweep_seq = seq;
        }
    }

    pub fn promote_subxact(&mut self, my_subid: u32, parent_subid: u32) {
        for i in 0..self.len {
            if self.entries[i].subxid >= my_subid {
                self.entries[i].subxid = parent_subid;
            }
        }
    }

    /// Removes and returns all entries matching `min_subxid` (0 = all entries).
    pub fn drain_matching(
        &mut self,
        min_subxid: u32,
        out: &mut [BackendRelHold; REL_HELD_MAX],
    ) -> usize {
        let mut count = 0usize;
        let mut i = self.len;
        while i > 0 {
            i -= 1;
            if min_subxid != 0 && self.entries[i].subxid < min_subxid {
                continue;
            }
            out[count] = self.entries[i];
            count += 1;
            self.len -= 1;
            self.entries[i] = self.entries[self.len];
        }
        count
    }

    /// Ends a hold for `(db, rel)`. Returns `Some(sweep_seq)` if released now, `None` if kept or absent.
    pub fn end_rel(&mut self, db: u32, rel: u32, succeeded: bool, keep_hold: bool) -> Option<u64> {
        let idx = self.find(db, rel)?;
        if keep_hold {
            self.entries[idx].settled = succeeded;
            return None;
        }
        let sweep_seq = self.entries[idx].sweep_seq;
        self.len -= 1;
        self.entries[idx] = self.entries[self.len];
        Some(sweep_seq)
    }
}

/// Capacity of the nested database-drain hold stack (`HELD_MAX`).
pub(crate) const DRAIN_HELD_MAX: usize = 8;

/// Per-backend nested DB-drain hold stack (`core/maint/drain.c`).
#[derive(Clone, Debug, Default)]
pub struct DrainHoldStack {
    held: [u32; DRAIN_HELD_MAX],
    len: usize,
}

impl DrainHoldStack {
    pub const fn new() -> Self {
        Self {
            held: [0; DRAIN_HELD_MAX],
            len: 0,
        }
    }

    pub const fn is_full(&self) -> bool {
        self.len >= DRAIN_HELD_MAX
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, db: u32) -> bool {
        if self.len >= DRAIN_HELD_MAX {
            return false;
        }
        self.held[self.len] = db;
        self.len += 1;
        true
    }

    pub fn pop(&mut self) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        Some(self.held[self.len])
    }
}

/// Pure step-lock watch state (`core/maint/step.c`).
#[derive(Clone, Debug, Default)]
pub struct StepLockWatch {
    pub rels: [u32; 3],
    pub nrels: usize,
    pub lock_yielded: bool,
    pub cap_yielded: bool,
    pub cold_admitted: bool,
}

impl StepLockWatch {
    pub const fn new() -> Self {
        Self {
            rels: [0; 3],
            nrels: 0,
            lock_yielded: false,
            cap_yielded: false,
            cold_admitted: false,
        }
    }

    pub fn reset(&mut self) {
        self.nrels = 0;
        self.lock_yielded = false;
        self.cap_yielded = false;
        self.cold_admitted = false;
    }

    pub fn watch(&mut self, relid: u32) {
        if relid == 0 {
            return;
        }
        for i in 0..self.nrels {
            if self.rels[i] == relid {
                return;
            }
        }
        if self.nrels < self.rels.len() {
            self.rels[self.nrels] = relid;
            self.nrels += 1;
        }
    }
}

/// Helper converting raw `u32` tier/kind to pool label (`"fast"` / `"heavy"`).
pub const fn maint_pool_name(pid: i32, live_pool: u8, tier: u32) -> &'static str {
    let is_fast = if pid != 0 {
        live_pool == 0
    } else {
        tier == PacerTier::P0 as u32
    };
    if is_fast { "fast" } else { "heavy" }
}

/// Minimum byte floor for amortizing derived checkpoint overhead (256 KiB).
pub const DERIVED_STEP_MIN_BYTES: u64 = 256 * 1024;
/// Maximum byte floor for amortizing derived checkpoint overhead (8 MiB).
pub const DERIVED_STEP_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum part-count floor for amortizing derived checkpoint overhead.
pub const DERIVED_STEP_MAX_PARTS: u64 = 64;
/// Maximum byte floor for runtime cooperative yield amortization (4 MiB).
pub const DERIVED_RUNTIME_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Returns whether a derived-refresh worker should cap-yield to due P0 work.
///
/// When non-derived worker capacity is already running P0 work (`p0_claimed > 0`)
/// and derived workers are within their configured allowance, yielding the
/// derived worker does not relieve P0 starvation and only causes checkpoint
/// thrashing on large derived ledgers.
pub const fn derived_should_cap_yield_for_p0(
    max_workers: u32,
    max_derived_workers: u32,
    p0_claimed: u32,
    derived_claimed: u32,
) -> bool {
    if max_workers >= 2
        && max_derived_workers > 0
        && p0_claimed > 0
        && derived_claimed <= max_derived_workers
    {
        return false;
    }
    true
}

/// Computes `(min_parts, min_bytes)` that a derived refresh step should process
/// before honoring a soft cooperative yield, amortizing fixed ledger load/publish cost.
pub const fn derived_step_work_floor(prev_records: u64, scan_cap: u64) -> (u64, u64) {
    let scaled_parts = prev_records / 512;
    let min_parts = if scaled_parts < 1 {
        1
    } else if scaled_parts > DERIVED_STEP_MAX_PARTS {
        DERIVED_STEP_MAX_PARTS
    } else {
        scaled_parts
    };

    let ledger_quarter = prev_records.saturating_mul(384) / 4;
    let raw_bytes = if ledger_quarter < DERIVED_STEP_MIN_BYTES {
        DERIVED_STEP_MIN_BYTES
    } else if ledger_quarter > DERIVED_STEP_MAX_BYTES {
        DERIVED_STEP_MAX_BYTES
    } else {
        ledger_quarter
    };
    let min_bytes = if scan_cap > 0 {
        let half_cap = scan_cap / 2;
        if half_cap < raw_bytes {
            half_cap
        } else {
            raw_bytes
        }
    } else {
        raw_bytes
    };
    (min_parts, min_bytes)
}

/// Returns whether a derived refresh step has processed enough work to amortize
/// fixed checkpoint overhead before honoring a soft cooperative yield.
pub const fn derived_step_amortized(
    prev_records: u64,
    parts_done: u64,
    scanned_bytes: u64,
    written_bytes: u64,
    scan_cap: u64,
) -> bool {
    let (min_parts, min_bytes) = derived_step_work_floor(prev_records, scan_cap);
    parts_done >= min_parts || scanned_bytes >= min_bytes || written_bytes >= min_bytes
}

/// Returns whether a derived refresh step has accumulated enough WAL/written bytes
/// in the runtime step accounting to honor a soft cooperative yield.
pub const fn derived_runtime_yield_amortized(step_bytes: u64, budget: u64) -> bool {
    if budget == 0 {
        return true;
    }
    let eighth = budget / 8;
    let clamped = if eighth < DERIVED_STEP_MIN_BYTES {
        DERIVED_STEP_MIN_BYTES
    } else if eighth > DERIVED_RUNTIME_MAX_BYTES {
        DERIVED_RUNTIME_MAX_BYTES
    } else {
        eighth
    };
    let floor = if clamped < budget { clamped } else { budget };
    step_bytes >= floor
}

/// Returns whether reading a derived ledger of `nrecords` records (each `record_bytes`
/// wide) should spill into a temp spool instead of loading directly into RAM.
pub const fn derived_ledger_should_spool(
    nrecords: u64,
    record_bytes: u64,
    budget_bytes: u64,
) -> bool {
    if nrecords == 0 || record_bytes == 0 {
        return false;
    }
    match nrecords.checked_mul(record_bytes) {
        Some(total) => total > budget_bytes,
        None => true,
    }
}
