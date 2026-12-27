//! Tiering maintenance planner (`TierMaint`): tier-out batch selection,
//! rehydration planning, and 2-phase safe orphan sweep matching
//! `src/col/f2/tier/{tier.c,maint.c}`.

const MARK_ANCHOR: &str = ".siftpart.orphan-";

/// Safety gate controlling when marked orphan objects may be physically deleted
/// (`SiftTierSweepGate` in `tier.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SweepGate {
    pub now_s: i64,
    pub grace_s: i64,
    pub lsn: u64,
    pub slots_lsn: u64,
    /// `u64::MAX` when no physical standby is connected.
    pub replay_lsn: u64,
    pub readers_active: bool,
}

/// Parsed durable retirement marker (`<objkey>.orphan-<sec_hex>-<lsn_hex>`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrphanMarker {
    pub obj_key: String,
    pub marked_s: i64,
    pub marked_lsn: u64,
}

/// Parses a retirement marker key (`mark_parse` in `tier.c`).
pub fn parse_orphan_marker(key: &str) -> Option<OrphanMarker> {
    let at = key.find(MARK_ANCHOR)?;
    let obj_len = at + ".siftpart".len();
    let suffix = &key[at + MARK_ANCHOR.len()..];
    let (sec_s, lsn_s) = suffix.split_once('-')?;
    if sec_s.is_empty() || lsn_s.is_empty() {
        return None;
    }
    let marked_s = u64::from_str_radix(sec_s, 16).ok()? as i64;
    let marked_lsn = u64::from_str_radix(lsn_s, 16).ok()?;
    Some(OrphanMarker {
        obj_key: key[..obj_len].to_owned(),
        marked_s,
        marked_lsn,
    })
}

/// Returns true for known disposable artifacts (malformed orphan markers,
/// `partial-*`, or `*.tmp.*`), never arbitrary foreign keys (`key_is_disposable_artifact`).
pub fn is_disposable_artifact(key: &str) -> bool {
    let base = key.rsplit('/').next().unwrap_or(key);
    key.contains(MARK_ANCHOR) || base.starts_with("partial-") || base.contains(".tmp.")
}

/// Returns true when a marked orphan is safe to physically delete (`mark_due` in `tier.c`).
pub fn mark_is_due(gate: &SweepGate, marked_s: i64, marked_lsn: u64) -> bool {
    if gate.readers_active {
        return false;
    }
    if gate.now_s.saturating_sub(marked_s) < gate.grace_s {
        return false;
    }
    if gate.slots_lsn != 0 && gate.slots_lsn < marked_lsn {
        return false;
    }
    if gate.replay_lsn != 0 && gate.replay_lsn != u64::MAX && gate.replay_lsn < marked_lsn {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// High-Level Tier-Out & Rehydration Planning (`TierMaint`)
// ---------------------------------------------------------------------------
