//! Durable compaction lineage log (`SLNG` v1), `TransformLog` (`TRME` v1/v2)
//! handoff planner, `CompactionBridge` (retired part resolution & replacement
//! skip-set), and `ScopeImpactPlan` matching
//! `src/col/f2/scope/{lineage.h,lineage.c,lineage_handoff.c,lineage_remap.c,bridge.h,bridge.c,impact.h,impact.c}`.

pub const SIFT_LINEAGE_MAGIC: u32 = 0x534C_4E47; // "SLNG"
pub const SIFT_LINEAGE_VERSION: u16 = 1;

pub const SIFT_LINEAGE_F_PURE: u32 = 1u32 << 0;
pub const SIFT_LINEAGE_F_GRANULE_MAP: u32 = 1u32 << 1;
pub const SIFT_LINEAGE_F_FOLDED_DEL: u32 = 1u32 << 2;
pub const SIFT_LINEAGE_F_FOLDED_DELTA: u32 = 1u32 << 3;
pub(crate) const SIFT_LINEAGE_F_OVERFLOW: u32 = 1u32 << 4;
pub(crate) const SIFT_LINEAGE_F_PARTIAL_MAP: u32 = 1u32 << 5;

// ---------------------------------------------------------------------------
// Base Part Map Entry (`SiftScopePartMapEntry`, 16 bytes)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// `SLNG` v1 Wire Structures (`lineage.h`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ScopeLineage & Metadata-Only Compaction Handoff
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// CompactionBridge (`bridge.h` / `bridge.c`)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// ScopeImpactPlan (`impact.h` / `impact.c`)
// ---------------------------------------------------------------------------
