//! Pure-Rust policy helpers for scope build day-block packing and member folding.

/// Encoding strategy for a month or L1 day block based on singleton analysis.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DayPackMode {
    /// Every day entry in the block is a singleton: emit sparse only (skip dense + LZ4).
    SparseOnly,
    /// No day entry is a singleton (or dense is forced): emit dense only (skip sparse + LZ4).
    DenseOnly,
    /// Mixed singleton and multi-row days: trial both formats and keep the smaller output.
    TrialBoth,
}

/// Selects the day-block packing strategy without running redundant encoder/LZ4 passes.
#[inline]
#[must_use]
pub const fn choose_day_pack_mode(
    nentries: u32,
    nsingletons: u32,
    force_dense: bool,
) -> DayPackMode {
    if force_dense || nentries == 0 || nsingletons == 0 {
        DayPackMode::DenseOnly
    } else if nsingletons >= nentries {
        DayPackMode::SparseOnly
    } else {
        DayPackMode::TrialBoth
    }
}

/// Row-bounded upper estimate (in bytes) of `fold_members` memory for one granule.
///
/// Replaces the constant-64 KiB per `(member, shape_term)` heuristic that
/// overestimated wide shapes (e.g. 4 dims + 16 measures + time) at >10.5 MiB
/// per member and disabled `fold_members` on wide 2-leg scopes.
#[must_use]
pub fn estimate_fold_members_bytes(
    rows_n: u32,
    nuniq: u32,
    ndims: u16,
    nrollups: u16,
    nmeas: u16,
    has_time: bool,
    rec_bytes: usize,
) -> usize {
    let rows = rows_n as usize;
    let members = nuniq as usize;
    if rows == 0 || members == 0 {
        return 0;
    }
    let nmeas_u = usize::from(nmeas);
    let ntables = usize::from(ndims) + usize::from(nrollups);
    let leaf_bytes = nmeas_u.saturating_mul(128);
    let per_member_base = 2048usize.saturating_add(leaf_bytes);
    let base = members.saturating_mul(per_member_base);

    let all_groups = rows.min(members.saturating_mul(32));
    let group_stride = rec_bytes.max(64);
    let all_dim_bytes = all_groups
        .saturating_mul(ntables)
        .saturating_mul(group_stride);

    let time_bytes = if has_time {
        let mo_groups = rows.min(members.saturating_mul(64));
        let mo_dim_bytes = mo_groups
            .saturating_mul(ntables)
            .saturating_mul(group_stride);
        let day_entries = rows.min(members.saturating_mul(64));
        let day_bytes = day_entries.saturating_mul(64usize.saturating_add(leaf_bytes));
        mo_dim_bytes.saturating_add(day_bytes)
    } else {
        0
    };

    base.saturating_add(all_dim_bytes)
        .saturating_add(time_bytes)
}

/// Decides whether to pre-fold per-member cubes before distributing to keys.
///
/// Requires `mset_total > mset_nruns` so pre-folding only runs when at least
/// some member runs are shared across multiple keys.
#[inline]
#[must_use]
pub const fn should_fold_members(
    rows_n: u32,
    nuniq: u32,
    mset_total: u64,
    mset_nruns: u32,
    budget: usize,
    fold_est: usize,
) -> bool {
    nuniq > 0
        && nuniq <= 64
        && mset_total > (mset_nruns as u64)
        && rows_n >= nuniq * 2
        && budget >= 512 * 1024
        && fold_est <= budget / 4
}
