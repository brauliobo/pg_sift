//! Tiering and TTL retention policies, `sift.tier_policies` row parsing,
//! hot/warm/cold classification, cutoff calculation, and dynamic batch sizing
//! matching `src/col/f2/tier/{policy.c,host.h,tier.c}` and `src/col/f2/ttl.{h,c}`.

use crate::s3::S3Config;
use crate::store::{TierScheme, parse_uri};
use crate::wire::{SIFT_TIER_DELETE_PENDING, TierPartRef};
use crate::{TierError, TierResult};

/// Default local cache chunk size (64 KiB, `SIFT_TIER_CACHE_CHUNK`).
pub const SIFT_TIER_CACHE_CHUNK: u32 = 1 << 16;
/// Minimum parts moved per maintenance pass (`SIFT_TIER_BATCH_MIN`).
pub const SIFT_TIER_BATCH_MIN: usize = 8;
/// Maximum parts moved per maintenance pass (`SIFT_TIER_BATCH_MAX`).
pub const SIFT_TIER_BATCH_MAX: usize = 256;

/// Part flags mirrored from `src/col/f2/part/format.h` for pure-Rust eligibility checks.
pub use sift_abi::format::{
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_UNFROZEN,
};

/// Part extended flags mirrored from `src/core/f2/manifest/manifest.h`.
pub use sift_abi::format::{SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE};

/// Dynamic per-step tiering budget: drains half the cold backlog per pass,
/// clamped to `[SIFT_TIER_BATCH_MIN, SIFT_TIER_BATCH_MAX]` (`sift_tier_batch_size`).
#[inline]
pub fn tier_batch_size(backlog_parts: u64) -> usize {
    let target = backlog_parts / 2;
    if target < SIFT_TIER_BATCH_MIN as u64 {
        SIFT_TIER_BATCH_MIN
    } else if target > SIFT_TIER_BATCH_MAX as u64 {
        SIFT_TIER_BATCH_MAX
    } else {
        target as usize
    }
}

/// Parsed `sift.tier_policies` row (`SiftTierPolicy` in `host.h`) augmented with
/// optional warm-age, size-floor, and rehydration thresholds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TierPolicy {
    pub policy_id: u32,
    pub uri: String,
    pub endpoint: Option<String>,
    /// Age threshold (microseconds) after which settled L2 parts move to cold object storage.
    pub move_after_us: i64,
    /// Optional warm-tier age threshold (microseconds); defaults to `move_after_us / 2`.
    pub warm_after_us: Option<i64>,
    /// Optional minimum part size (bytes) required before tiering out small parts.
    pub min_part_bytes: u64,
    /// Local file/NVMe cache budget in MiB (`cache_mb`).
    pub cache_mb: u32,
    /// Namespace ID (`r<scope_id:016x>/`).
    pub scope_id: u64,
    /// Owning database OID (a template copy reads but never writes/deletes).
    pub db_oid: u32,
}

impl TierPolicy {
    /// Returns true if the policy belongs to a different database (template copy).
    #[inline]
    pub const fn is_foreign_db(&self, current_db_oid: u32) -> bool {
        self.db_oid != current_db_oid
    }

    /// Returns the local cache budget in bytes.
    #[inline]
    pub const fn cache_budget_bytes(&self) -> u64 {
        (self.cache_mb as u64) << 20
    }

    /// Compares two policies for session cache revalidation (`same_policy` in `policy.c`).
    pub fn matches_catalog(&self, other: &Self) -> bool {
        self.scope_id == other.scope_id
            && self.move_after_us == other.move_after_us
            && self.cache_mb == other.cache_mb
            && self.uri == other.uri
            && self.endpoint == other.endpoint
    }
}

/// Raw catalog row fields for `parse_tier_policy_row`.
#[derive(Clone, Debug)]
pub struct TierPolicyInput<'a> {
    pub policy_id: u32,
    pub uri: &'a str,
    pub endpoint: Option<&'a str>,
    pub move_after_us: i64,
    pub cache_mb: u32,
    pub scope_id: u64,
    pub db_oid: u32,
}

/// Parses and validates a `sift.tier_policies` row (URI scheme, required `r2://`
/// endpoint, non-negative `move_after_us`, positive `cache_mb`).
pub fn parse_tier_policy_row(input: &TierPolicyInput<'_>) -> TierResult<TierPolicy> {
    let parsed_uri = parse_uri(input.uri)?;
    if let Some(ep) = input.endpoint
        && !ep.is_empty()
    {
        S3Config::parse_endpoint(ep)?;
    } else if parsed_uri.scheme == TierScheme::R2 {
        return Err(TierError::uri(
            "r2:// tier policy requires an explicit http(s):// endpoint",
        ));
    }
    if input.move_after_us < 0 {
        return Err(TierError::arg("move_after must be non-negative"));
    }
    if input.cache_mb == 0 {
        return Err(TierError::arg("cache_mb must be at least 1 MiB"));
    }
    Ok(TierPolicy {
        policy_id: input.policy_id,
        uri: input.uri.to_owned(),
        endpoint: input.endpoint.filter(|s| !s.is_empty()).map(str::to_owned),
        move_after_us: input.move_after_us,
        warm_after_us: None,
        min_part_bytes: 0,
        cache_mb: input.cache_mb,
        scope_id: input.scope_id,
        db_oid: input.db_oid,
    })
}

/// Validates `sift.tier_cache_dir` GUC value (`check_tier_cache_dir` in `policy.c`).
pub fn validate_tier_cache_dir(dir: &str, data_dir: Option<&str>) -> TierResult<()> {
    if dir.is_empty() {
        return Ok(());
    }
    if !dir.starts_with('/') || dir.len() >= 400 {
        return Err(TierError::arg(
            "sift.tier_cache_dir must be empty or an absolute path shorter than 400 bytes",
        ));
    }
    if dir.contains("/..") || dir.ends_with("/..") {
        return Err(TierError::arg(
            "sift.tier_cache_dir must not contain \"..\" path components",
        ));
    }
    if let Some(dd) = data_dir
        && !dd.is_empty()
    {
        let base = dd.trim_end_matches('/');
        if dir == base || (dir.starts_with(base) && dir.as_bytes().get(base.len()) == Some(&b'/')) {
            return Err(TierError::arg(
                "sift.tier_cache_dir must be outside the PostgreSQL data directory",
            ));
        }
    }
    Ok(())
}

/// TTL policy row (`SiftTtlPolicy`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TtlPolicy {
    pub col: String,
    pub retention_us: i64,
}

/// TTL classification for one part (`SiftTtlVerdict` in `ttl.h`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TtlVerdict {
    Keep,
    Partial,
    Expired,
    NoBounds,
}

/// Temperature tier of a part under a `TierPolicy`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TierClass {
    Hot,
    Warm,
    Cold,
}

/// Action decision for one part during tier/TTL/rehydrate evaluation.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TierDecision {
    KeepLocal,
    TierOut,
    Rehydrate,
    ExpireDrop,
    ExpireMark,
    ExpireUnmark,
}

/// Pure-Rust summary of a part descriptor (`SiftPartDesc`) for policy planning.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PartMeta {
    pub part_gen: u64,
    pub part_id: u32,
    pub level: u8,
    pub flags: u32,
    pub ext_flags: u8,
    pub has_dv: bool,
    pub has_local_header: bool,
    pub has_time: bool,
    pub time_min: i64,
    pub time_max: i64,
    /// Maximum inserter FullTransactionId (0 = invalid / frozen).
    pub max_xid: u64,
    pub byte_len: u64,
    /// Optional recent-access counter used by rehydration heuristics.
    pub recent_hits: u32,
}

impl PartMeta {
    #[inline]
    pub const fn is_remote(&self) -> bool {
        (self.ext_flags & SIFT_PART_EXT_REMOTE) != 0
    }

    #[inline]
    pub const fn is_expired_marked(&self) -> bool {
        (self.ext_flags & SIFT_PART_EXT_EXPIRED) != 0
    }

    #[inline]
    pub const fn is_settled(&self, horizon_xid: u64) -> bool {
        (self.flags & SIFT_PART_FLAG_ALL_VISIBLE) != 0
            && (self.flags & SIFT_PART_FLAG_UNFROZEN) == 0
            && (self.max_xid == 0 || self.max_xid < horizon_xid)
    }
}

/// Computes the cutoff timestamp in `time_unit` units without signed wrap
/// (`sift_tier_cutoff` in `policy.c`, verified by `tier_policy.c`).
pub fn compute_cutoff(now_us: i64, span_us: i64, time_unit: i64) -> i64 {
    let unit = time_unit.max(1);
    let t = now_us.saturating_sub(span_us);
    let rem = t % unit;
    (t / unit).saturating_add(if rem > 0 { 1 } else { 0 })
}

/// Returns `true` when `part` is eligible to move to cold object storage
/// (`sift_tier_part_eligible` in `tier.c`).
pub fn part_eligible_for_tier(part: &PartMeta, cutoff: i64) -> bool {
    part.level == 2
        && (part.ext_flags & (SIFT_PART_EXT_REMOTE | SIFT_PART_EXT_EXPIRED)) == 0
        && (part.flags & SIFT_PART_FLAG_ALL_VISIBLE) != 0
        && (part.flags & (SIFT_PART_FLAG_UNFROZEN | SIFT_PART_FLAG_PACKED_SLOT)) == 0
        && !part.has_dv
        && part.has_local_header
        && part.has_time
        && part.time_max < cutoff
}

/// Classifies a part into `Hot`, `Warm`, or `Cold` under `policy` at `now_us`.
pub fn classify_tier(
    part: &PartMeta,
    policy: &TierPolicy,
    now_us: i64,
    time_unit: i64,
) -> TierClass {
    if !part.has_time {
        return TierClass::Hot;
    }
    let cold_cutoff = compute_cutoff(now_us, policy.move_after_us, time_unit);
    if part.time_max < cold_cutoff && part.byte_len >= policy.min_part_bytes {
        return TierClass::Cold;
    }
    let warm_us = policy.warm_after_us.unwrap_or(policy.move_after_us / 2);
    let warm_cutoff = compute_cutoff(now_us, warm_us, time_unit);
    if part.time_max < warm_cutoff {
        TierClass::Warm
    } else {
        TierClass::Hot
    }
}

/// Classifies one part against a TTL cutoff (`sift_ttl_classify` in `ttl.c`).
pub fn classify_ttl(part: &PartMeta, cutoff: i64) -> TtlVerdict {
    if !part.has_time {
        return TtlVerdict::NoBounds;
    }
    if part.time_max < cutoff {
        TtlVerdict::Expired
    } else if part.time_min < cutoff {
        TtlVerdict::Partial
    } else {
        TtlVerdict::Keep
    }
}

/// TTL commit plan (`SiftTtlPlan` in `ttl.h`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TtlPlan {
    pub drop_gens: Vec<u64>,
    pub mark_gens: Vec<u64>,
    pub unmark_gens: Vec<u64>,
    pub npartial: usize,
    pub nkeep: usize,
}

/// Plans TTL drops, marks, and unmarks across `parts` (`sift_ttl_plan` in `ttl.c`).
pub fn plan_ttl(parts: &[PartMeta], cutoff: i64, horizon_xid: u64) -> TtlPlan {
    let mut plan = TtlPlan::default();
    for p in parts {
        let verdict = classify_ttl(p, cutoff);
        let flagged = p.is_expired_marked();
        if verdict == TtlVerdict::Expired && p.is_settled(horizon_xid) {
            plan.drop_gens.push(p.part_gen);
        } else if verdict == TtlVerdict::Expired && !flagged {
            plan.mark_gens.push(p.part_gen);
        } else if verdict != TtlVerdict::Expired && flagged {
            plan.unmark_gens.push(p.part_gen);
        }
        match verdict {
            TtlVerdict::Partial => plan.npartial += 1,
            TtlVerdict::Keep | TtlVerdict::NoBounds => plan.nkeep += 1,
            TtlVerdict::Expired => {}
        }
    }
    plan
}

/// Returns settled part generations that straddle `cutoff` and should be cut
/// before dropping (`sift_ttl_cut_gens` in `ttl.c`).
pub fn ttl_cut_gens(parts: &[PartMeta], cutoff: i64, horizon_xid: u64) -> Vec<u64> {
    parts
        .iter()
        .filter(|p| classify_ttl(p, cutoff) == TtlVerdict::Partial && p.is_settled(horizon_xid))
        .map(|p| p.part_gen)
        .collect()
}

/// Returns `part_gen`s of `DELETE_PENDING` tier refs whose grace deadline
/// `expires_at <= now_us` has elapsed (`sift_ttl_due_deletes` in `ttl.c`).
pub fn ttl_due_deletes(refs: &[TierPartRef], now_us: i64) -> Vec<u64> {
    refs.iter()
        .filter(|r| (r.flags & SIFT_TIER_DELETE_PENDING) != 0 && r.expires_at <= now_us)
        .map(|r| r.part_gen)
        .collect()
}
