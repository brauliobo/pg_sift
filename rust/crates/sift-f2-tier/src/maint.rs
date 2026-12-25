//! Tiering maintenance planner (`TierMaint`): tier-out batch selection,
//! rehydration planning, and 2-phase safe orphan sweep matching
//! `src/col/f2/tier/{tier.c,maint.c}`.

use crate::crypto::EMPTY_SHA256_HEX;
use crate::policy::{
    PartMeta, TierDecision, TierPolicy, classify_ttl, compute_cutoff, part_eligible_for_tier,
    tier_batch_size,
};
use crate::store::ObjectStore;
use crate::wire::{TierPartRef, parse_object_key, refs_find};
use crate::{TierResult, TierStatus};

const MARK_INFIX: &str = ".orphan-";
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

/// Counts produced by an orphan sweep pass (`SiftTierSweepTally`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SweepTally {
    pub deleted: usize,
    pub marked: usize,
    pub waiting: usize,
    pub busy: bool,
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

/// Returns true when `key` is a canonical `.siftpart` named by `refs` (`sift_tier_named`).
pub fn is_named_by_refs(scope_id: u64, key: &str, refs: &[TierPartRef]) -> bool {
    let Some(parsed) = parse_object_key(scope_id, key) else {
        return false;
    };
    refs_find(refs, parsed.part_gen).is_some_and(|r| {
        r.rel_number == parsed.rel_number
            && r.part_id == parsed.part_id
            && r.is_v2() == parsed.is_v2
    })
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

fn mark_key(obj_key: &str, gate: &SweepGate) -> String {
    format!(
        "{obj_key}{MARK_INFIX}{:x}-{:x}",
        gate.now_s as u64, gate.lsn
    )
}

/// Sweeps one object key under the 2-phase safe retirement protocol (`sift_tier_sweep_key`).
pub fn sweep_key(
    store: &dyn ObjectStore,
    scope_id: u64,
    key: &str,
    refs: &[TierPartRef],
    gate: &SweepGate,
    tally: &mut SweepTally,
) -> TierResult<()> {
    if parse_object_key(scope_id, key).is_some() {
        if is_named_by_refs(scope_id, key, refs) {
            return Ok(());
        }
        match store.head(key) {
            Ok(_) => {
                let mk = mark_key(key, gate);
                store.put(&mk, &[], EMPTY_SHA256_HEX)?;
                tally.marked += 1;
                return Ok(());
            }
            Err(e) if e.status == TierStatus::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
    }

    let Some(marker) = parse_orphan_marker(key) else {
        if !is_disposable_artifact(key) {
            return Ok(());
        }
        store.delete(key)?;
        tally.deleted += 1;
        return Ok(());
    };

    if parse_object_key(scope_id, &marker.obj_key).is_none()
        || is_named_by_refs(scope_id, &marker.obj_key, refs)
    {
        return store.delete(key);
    }
    match store.head(&marker.obj_key) {
        Ok(_) => {}
        Err(e) if e.status == TierStatus::NotFound => return store.delete(key),
        Err(e) => return Err(e),
    }
    if !mark_is_due(gate, marker.marked_s, marker.marked_lsn) {
        tally.waiting += 1;
        return Ok(());
    }
    store.delete(&marker.obj_key)?;
    tally.deleted += 1;
    store.delete(key)
}

/// Sweeps all keys under scope `r<scope_id:016x>/` (`sweep_store` in `maint.c`).
pub fn sweep_scope(
    store: &dyn ObjectStore,
    scope_id: u64,
    refs: &[TierPartRef],
    gate: &SweepGate,
) -> TierResult<SweepTally> {
    let prefix = format!("r{scope_id:016x}/");
    let mut tally = SweepTally::default();
    let mut cursor: Option<String> = None;

    loop {
        let page = store.list_prefix(&prefix, cursor.as_deref(), 128)?;
        for key in &page.keys {
            if is_named_by_refs(scope_id, key, refs) {
                continue;
            }
            // Skip marking an object that already has a valid retirement marker.
            if parse_object_key(scope_id, key).is_some() {
                let mprefix = format!("{key}{MARK_INFIX}");
                let probe = store.list_prefix(&mprefix, None, 16)?;
                if probe.keys.iter().any(|k| parse_orphan_marker(k).is_some()) {
                    continue;
                }
            }
            sweep_key(store, scope_id, key, refs, gate, &mut tally)?;
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    Ok(tally)
}

// ---------------------------------------------------------------------------
// High-Level Tier-Out & Rehydration Planning (`TierMaint`)
// ---------------------------------------------------------------------------

/// One part selected for tiering out to object storage.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct TierOutCandidate {
    pub part_gen: u64,
    pub part_id: u32,
    pub byte_len: u64,
}

/// Plan of parts to upload to cold storage in one maintenance pass.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TierOutPlan {
    pub budget: usize,
    pub cutoff: i64,
    pub candidates: Vec<TierOutCandidate>,
}

/// One remote part selected for rehydration back to local storage.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RehydrateCandidate {
    pub part_gen: u64,
    pub part_id: u32,
    pub byte_len: u64,
    pub recent_hits: u32,
}

/// Plan of remote parts to rehydrate back to local storage.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RehydratePlan {
    pub candidates: Vec<RehydrateCandidate>,
}

/// Stateless maintenance planner for tier-out, rehydration, and per-part decisions.
#[derive(Copy, Clone, Debug, Default)]
pub struct TierMaint;

impl TierMaint {
    /// Plans up to `tier_batch_size(backlog)` cold parts to tier out for one pass.
    /// Skips all parts when `has_col_delta` is true or policy belongs to another DB.
    pub fn plan_tier_out(
        policy: &TierPolicy,
        current_db_oid: u32,
        parts: &[PartMeta],
        has_col_delta: bool,
        now_us: i64,
        time_unit: i64,
    ) -> TierOutPlan {
        let cutoff = compute_cutoff(now_us, policy.move_after_us, time_unit);
        if has_col_delta || policy.is_foreign_db(current_db_oid) {
            return TierOutPlan {
                budget: 0,
                cutoff,
                candidates: Vec::new(),
            };
        }
        let mut eligible: Vec<&PartMeta> = parts
            .iter()
            .filter(|p| part_eligible_for_tier(p, cutoff) && p.byte_len >= policy.min_part_bytes)
            .collect();
        // Oldest parts first so cold tail drains deterministically.
        eligible.sort_by_key(|p| (p.time_max, p.part_gen));
        let budget = tier_batch_size(eligible.len() as u64);
        let candidates = eligible
            .into_iter()
            .take(budget)
            .map(|p| TierOutCandidate {
                part_gen: p.part_gen,
                part_id: p.part_id,
                byte_len: p.byte_len,
            })
            .collect();
        TierOutPlan {
            budget,
            cutoff,
            candidates,
        }
    }

    /// Plans remote parts to rehydrate back to local storage:
    /// - any remote part whose `time_max >= cold_cutoff` (retention grew so part is warm/hot again), OR
    /// - any remote part whose `recent_hits >= hot_hit_threshold` (when `hot_hit_threshold > 0`),
    ///
    /// Results are sorted by highest `recent_hits` first and capped by `max_rehydrate_bytes`.
    pub fn plan_rehydrate(
        policy: Option<&TierPolicy>,
        parts: &[PartMeta],
        now_us: i64,
        time_unit: i64,
        hot_hit_threshold: u32,
        max_rehydrate_bytes: u64,
    ) -> RehydratePlan {
        let cutoff = policy.map(|pol| compute_cutoff(now_us, pol.move_after_us, time_unit));
        let mut scored: Vec<&PartMeta> = parts
            .iter()
            .filter(|p| {
                if !p.is_remote() || p.is_expired_marked() {
                    return false;
                }
                let policy_recalled = match cutoff {
                    None => true,
                    Some(c) => p.has_time && p.time_max >= c,
                };
                let hot_access = hot_hit_threshold > 0 && p.recent_hits >= hot_hit_threshold;
                policy_recalled || hot_access
            })
            .collect();

        scored.sort_by(|a, b| {
            b.recent_hits
                .cmp(&a.recent_hits)
                .then_with(|| a.part_gen.cmp(&b.part_gen))
        });

        let mut candidates = Vec::new();
        let mut used_bytes = 0u64;
        for p in scored {
            if max_rehydrate_bytes > 0
                && !candidates.is_empty()
                && used_bytes.saturating_add(p.byte_len) > max_rehydrate_bytes
            {
                continue;
            }
            used_bytes = used_bytes.saturating_add(p.byte_len);
            candidates.push(RehydrateCandidate {
                part_gen: p.part_gen,
                part_id: p.part_id,
                byte_len: p.byte_len,
                recent_hits: p.recent_hits,
            });
        }
        RehydratePlan { candidates }
    }

    /// Evaluates a single part's next lifecycle decision combining TTL, tier-out,
    /// and rehydration rules.
    pub fn decide_part(
        part: &PartMeta,
        tier_policy: Option<&TierPolicy>,
        ttl_cutoff: Option<i64>,
        now_us: i64,
        time_unit: i64,
        horizon_xid: u64,
        hot_hit_threshold: u32,
    ) -> TierDecision {
        if let Some(tc) = ttl_cutoff {
            let v = classify_ttl(part, tc);
            if v == crate::policy::TtlVerdict::Expired {
                return if part.is_settled(horizon_xid) {
                    TierDecision::ExpireDrop
                } else {
                    TierDecision::ExpireMark
                };
            }
            if part.is_expired_marked() {
                return TierDecision::ExpireUnmark;
            }
        }
        if part.is_remote() {
            let recalled = match tier_policy {
                None => true,
                Some(pol) => {
                    let c = compute_cutoff(now_us, pol.move_after_us, time_unit);
                    part.has_time && part.time_max >= c
                }
            };
            let hot = hot_hit_threshold > 0 && part.recent_hits >= hot_hit_threshold;
            if recalled || hot {
                return TierDecision::Rehydrate;
            }
            return TierDecision::KeepLocal;
        }
        if let Some(pol) = tier_policy {
            let cutoff = compute_cutoff(now_us, pol.move_after_us, time_unit);
            if part_eligible_for_tier(part, cutoff) && part.byte_len >= pol.min_part_bytes {
                return TierDecision::TierOut;
            }
        }
        TierDecision::KeepLocal
    }
}
