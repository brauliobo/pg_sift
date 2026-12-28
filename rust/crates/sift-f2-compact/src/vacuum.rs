//! `VACUUM` / `sift.maintain()` planner & runner (`vacuum/{run,plan,seal,maint,tail}.{h,c}`):
//! - L0 slab sealing into immutable L1 parts with atomic manifest publish & FSM retirement
//! - DV settling (`SIFT_PART_FLAG_DV_SETTLED`) and all-visible sealing (`SIFT_PART_FLAG_ALL_VISIBLE`)
//! - Partition vacuum planning (`plan_partition_vacuum`) with settled-L0 isolation
//! - End-to-end maintenance orchestration including FSM reclaim and tail shrink coordination.

use crate::tiered::{SIFT_COMPACT_L0_FANOUT, SIFT_COMPACT_L0_MAX};

pub(crate) const SIFT_COMPACT_FOLD_DELTA: u8 = 1 << 0;
pub(crate) const SIFT_COMPACT_REWRITE_DEAD: u8 = 1 << 1;
pub(crate) const SIFT_COMPACT_SETTLE_L0: u8 = 1 << 2;

/// Decides whether paced background/autovacuum maintenance defers tiered L2 merges
/// (`sift_f2_vac_plan_partition` in `vacuum/plan.c`).
pub fn vac_defer_l2_tiered(
    total_bytes: u64,
    total_rows: u64,
    total_dead: u64,
    now_us: i64,
    built_us: i64,
) -> bool {
    const MIN_BYTES: u64 = 4 * 1024 * 1024;
    const BUILD_GRACE_US: i64 = 60 * 1_000_000;
    if total_bytes < MIN_BYTES {
        return false;
    }
    let dead_share = if total_rows > 0 {
        (total_dead as f64) / (total_rows as f64)
    } else {
        0.0
    };
    dead_share < 0.10
        || (total_bytes as f64) * dead_share < (MIN_BYTES as f64)
        || now_us.saturating_sub(built_us) < BUILD_GRACE_US
}

/// Isolates settled L0 parts when both settled and unsettled L0 parts exist and at least
/// `SIFT_COMPACT_L0_FANOUT` settled L0 parts can form a clean batch (`select_settled_l0` in `plan.c`).
/// Returns `Some((keep_mask, crowded))` when filtering applies.
pub fn vac_select_settled_l0_mask(
    levels: &[u8],
    settled: &[bool],
    l0_max: u32,
) -> Option<(Vec<bool>, bool)> {
    let n = levels.len().min(settled.len());
    let n_l0 = levels[..n].iter().filter(|&&l| l == 0).count() as u32;
    if n_l0 < SIFT_COMPACT_L0_FANOUT {
        return None;
    }
    let mut n_settled = 0u32;
    for i in 0..n {
        if levels[i] == 0 && settled[i] {
            n_settled += 1;
        }
    }
    if n_settled == n_l0 || n_settled < SIFT_COMPACT_L0_FANOUT {
        return None;
    }
    let keep = (0..n).map(|i| levels[i] != 0 || settled[i]).collect();
    Some((keep, n_l0 >= l0_max))
}

/// Computes available data bytes that fit in a maintenance step's WAL write budget,
/// keeping one page reserved for incidental WAL (`rewrite_output_budget` in `vacuum/run.c`).
#[inline]
pub const fn vac_rewrite_output_budget(budget: u64, spent: u64, page_cost: u64) -> u64 {
    const BLCKSZ_U64: u64 = 8192;
    if page_cost == 0 {
        return 0;
    }
    let avail = budget.saturating_sub(spent);
    let fit = avail / page_cost;
    fit.saturating_sub(1).saturating_mul(BLCKSZ_U64)
}

/// Returns whether a column-delta chain on an index partition is due for folding
/// (`sift_f2_fold_due` index path in `vacuum/run.c`).
#[inline]
pub const fn vac_index_fold_due(
    npages: u32,
    anchor_flags: u16,
    bytes: u64,
    ceiling: u32,
    min_pages: u32,
) -> bool {
    const TID_ONLY: u16 = sift_f2_manifest::SIFT_CDLA_TID_ONLY;
    const BLCKSZ_U64: u64 = 8192;
    const L2_SHARE: u64 = crate::tiered::SIFT_COMPACT_L2_SHARE;
    npages >= ceiling
        || ((anchor_flags & TID_ONLY) == 0
            && npages >= min_pages
            && (npages as u64)
                .saturating_mul(BLCKSZ_U64)
                .saturating_mul(L2_SHARE)
                >= bytes)
}

/// Checks whether `(part_gen, header_blk)` appears in the prechecked `sealable` list
/// (`noted_sealable` in `vacuum/seal.c`).
#[inline]
pub fn vac_noted_sealable(sealable: &[(u64, u32)], part_gen: u64, header_blk: u32) -> bool {
    sealable
        .iter()
        .any(|&(g, blk)| g == part_gen && blk == header_blk)
}

/// Sums reusable FSM blocks across all size classes (`fsm_reusable_from_stats` in `vacuum/run.c`).
#[inline]
pub fn vac_fsm_reusable_total(class_blocks: &[u64]) -> u64 {
    class_blocks.iter().copied().sum()
}

/// Priority classification returned by [`vac_classify_compact_request`].
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VacCompactReqClass {
    None,
    L0UrgentP0 { urgency: u32 },
    L0ThresholdP1 { urgency: u32 },
    DeadOrCdP1,
    L2P2,
}

#[derive(Debug)]
pub struct VacClassifyCompactRequestArgs {
    pub l0_count: u32,
    pub l0_threshold: u32,
    pub keep_dead: bool,
    pub single_dead_l0: bool,
    pub partition_dead_due: bool,
    pub cdpages: u32,
    pub cd_fold_max_pages: u32,
    pub planned: bool,
}
/// Classifies a partition compaction maintenance request (`sift_f2_vac_request_compact`).
pub const fn vac_classify_compact_request(
    VacClassifyCompactRequestArgs {
        l0_count,
        l0_threshold,
        keep_dead,
        single_dead_l0,
        partition_dead_due,
        cdpages,
        cd_fold_max_pages,
        planned,
    }: VacClassifyCompactRequestArgs,
) -> VacCompactReqClass {
    if l0_count >= SIFT_COMPACT_L0_MAX {
        return VacCompactReqClass::L0UrgentP0 { urgency: l0_count };
    }
    if l0_count >= l0_threshold {
        return VacCompactReqClass::L0ThresholdP1 { urgency: l0_count };
    }
    if (!keep_dead && single_dead_l0) || cdpages >= cd_fold_max_pages {
        return VacCompactReqClass::DeadOrCdP1;
    }
    if planned || (!keep_dead && partition_dead_due) || cdpages > 0 {
        return VacCompactReqClass::L2P2;
    }
    VacCompactReqClass::None
}
