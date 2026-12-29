//! Safe Rust ranking, coverage, fallback classification, and planner selection
//! for `preagg_source.c`, `preagg_stored.c`, `preagg_plan.c`, and `late_stats.c`.

pub use crate::two_preagg::derived_bind::SIFT_PDIM_MONTH;
use core::cmp::Ordering;
use core::sync::atomic::{AtomicU64, Ordering as AtomicOrd};

/// Number of `SIFT_TESTING` late-materialization counters (`SIFT_EL_COUNT`).
pub const SIFT_EL_COUNT: usize = 9;

/// Thread-safe bank of `SIFT_EL_COUNT` `AtomicU64` counters (`late_stats.c`).
#[derive(Debug)]
pub struct LateStatsBank {
    vals: [AtomicU64; SIFT_EL_COUNT],
}

impl Default for LateStatsBank {
    fn default() -> Self {
        Self::new()
    }
}

impl LateStatsBank {
    pub const fn new() -> Self {
        Self {
            vals: [const { AtomicU64::new(0) }; SIFT_EL_COUNT],
        }
    }

    #[inline]
    pub fn add(&self, id: i32, n: u64) {
        if n == 0 || id < 0 || (id as usize) >= SIFT_EL_COUNT {
            return;
        }
        self.vals[id as usize].fetch_add(n, AtomicOrd::Relaxed);
    }

    pub fn snapshot(&self, reset: bool) -> [u64; SIFT_EL_COUNT] {
        let mut out = [0u64; SIFT_EL_COUNT];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = if reset {
                self.vals[i].swap(0, AtomicOrd::Relaxed)
            } else {
                self.vals[i].load(AtomicOrd::Relaxed)
            };
        }
        out
    }
}

// ---- Preagg calendar / dimension kind helpers ----

pub(crate) const SIFT_DATEBIN_MINUTE: i64 = 60_000_000;
pub(crate) const SIFT_DATEBIN_HOUR: i64 = 3_600_000_000;
pub const SIFT_DATEBIN_DAY: i64 = 86_400_000_000;
pub const SIFT_DATEBIN_MONTH: i64 = -1;
pub(crate) const SIFT_DATEBIN_WEEK: i64 = -2;
pub const SIFT_DATEBIN_QUARTER: i64 = -3;
pub const SIFT_DATEBIN_YEAR: i64 = -4;

pub use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
pub const SIFT_PDIM_DATE_DAY: u8 = 12;
pub const SIFT_PDIM_DATE_MONTH: u8 = 13;
pub(crate) const SIFT_PDIM_DATE_YEAR: u8 = 18;
pub use sift_abi::format::SIFT_PDIM_IMAGE32;

pub use sift_abi::col::{SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ};

pub use sift_abi::format::{SIFT_PART_FLAG_UNFROZEN, SIFT_PCUBE_PER_FACT};

pub const SPV_CLEAN: u32 = 1;
pub const SPV_SETTLED_DV: u32 = 2;
pub const SPV_LIVE_DV: u32 = 3;

pub const SIFT_DERIVED_GLOBAL_MEMBER: u32 = 1 << 2;
pub(crate) const SIFT_DERIVED_BATCH_DV: u32 = 1 << 8;
pub const SIFT_DERIVED_PART_PARTIALS: u32 = 1 << 11;
pub const SIFT_DERIVED_BATCH_CD: u32 = 1 << 12;
pub const SIFT_DERIVED_GRANULE_LINKS: u8 = 3;

#[inline]
pub(crate) const fn preagg_dict_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32
}

#[inline]
pub(crate) const fn preagg_month_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH
}

#[inline]
pub(crate) const fn preagg_trunc_is_date(kind: u8) -> bool {
    kind >= SIFT_PDIM_DATE_DAY && kind <= SIFT_PDIM_DATE_YEAR
}

#[inline]
pub const fn preagg_trunc_stride(kind: u8) -> i64 {
    match sift_f2_preagg::DimKind::from_u8(kind) {
        Some(dk) => sift_f2_preagg::spec::trunc_stride(dk),
        None => 0,
    }
}

#[inline]
pub(crate) const fn preagg_trunc_refines(source: i64, target: i64) -> bool {
    sift_f2_preagg::spec::trunc_refines(source, target)
}

/// Checks whether cube `(dim_leaves, dim_kinds)` covers `leaf` at calendar grain
/// `target_stride` (`sift_preagg_cube_has_cal_leaf`).
#[inline]
pub fn cube_has_cal_leaf(
    dim_leaves: &[u16],
    dim_kinds: &[u8],
    leaf: i32,
    target_stride: i64,
    date_source: bool,
) -> bool {
    for (&dl, &kind) in dim_leaves.iter().zip(dim_kinds.iter()) {
        if i32::from(dl) != leaf {
            continue;
        }
        let stride = preagg_trunc_stride(kind);
        if kind == SIFT_PDIM_INT64
            || (kind == SIFT_PDIM_MONTH
                && date_source
                && preagg_trunc_refines(SIFT_DATEBIN_MONTH, target_stride))
            || (stride != 0
                && preagg_trunc_is_date(kind) == date_source
                && preagg_trunc_refines(stride, target_stride))
        {
            return true;
        }
    }
    false
}

/// Checks whether cube covers a required attribute leaf (`preagg_source.c:cube_has_req_leaf`).
#[inline]
pub fn cube_has_req_leaf(
    dim_leaves: &[u16],
    dim_kinds: &[u8],
    col_types: &[u8],
    leaf: i32,
    is_str: bool,
    month_inv: bool,
) -> bool {
    if leaf < 0 || (leaf as usize) >= col_types.len() {
        return true;
    }
    let ct = col_types[leaf as usize];
    for (&dl, &kind) in dim_leaves.iter().zip(dim_kinds.iter()) {
        if i32::from(dl) != leaf {
            continue;
        }
        if is_str {
            if kind == SIFT_PDIM_DICT32 {
                return true;
            }
        } else if kind == SIFT_PDIM_INT64
            || (ct == SIFT_COLT_DATE && kind == SIFT_PDIM_DATE_DAY)
            || (month_inv && preagg_month_dim(kind))
        {
            return true;
        }
    }
    false
}

/// Finest temporal grain present in a cube (`sift_preagg_cube_time_grain`).
#[inline]
pub fn cube_time_grain(dim_leaves: &[u16], dim_kinds: &[u8], col_types: &[u8]) -> u8 {
    let mut finest = 0u8;
    for (&dl, &kind) in dim_leaves.iter().zip(dim_kinds.iter()) {
        let g = if kind == SIFT_PDIM_MONTH {
            3
        } else if kind == SIFT_PDIM_INT64 {
            match col_types.get(usize::from(dl)).copied().unwrap_or(0) {
                SIFT_COLT_DATE => 5,
                SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ => 8,
                _ => 0,
            }
        } else {
            match preagg_trunc_stride(kind) {
                SIFT_DATEBIN_YEAR => 1,
                SIFT_DATEBIN_QUARTER => 2,
                SIFT_DATEBIN_MONTH => 3,
                SIFT_DATEBIN_WEEK => 4,
                SIFT_DATEBIN_DAY => 5,
                SIFT_DATEBIN_HOUR => 6,
                SIFT_DATEBIN_MINUTE => 7,
                _ => 0,
            }
        };
        if g > finest {
            finest = g;
        }
    }
    finest
}

/// Ranking key for one stored preagg index (`preagg_source.c:cmp_stored_leanest`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredRankKey {
    pub orig_idx: usize,
    pub oid: u32,
    pub cov_miss: i32,
    pub time_grain: u8,
    pub derived_bytes: u64,
    pub nblocks: u32,
    pub ndims: u8,
    pub cell_size: u32,
}

/// Sorts `entries` in leanest-first stored preagg order (`sift_preagg_stored_sort`).
pub fn rank_stored_preaggs(entries: &mut [StoredRankKey], preferred: u32, blcksz: u64) {
    sift_host::sort::sort_by(&mut entries[..], &mut |x, y| {
        let xb = if x.derived_bytes > 0 {
            x.derived_bytes
        } else {
            u64::from(x.nblocks) * blcksz
        };
        let yb = if y.derived_bytes > 0 {
            y.derived_bytes
        } else {
            u64::from(y.nblocks) * blcksz
        };
        let xp = preferred != 0 && x.oid == preferred;
        let yp = preferred != 0 && y.oid == preferred;
        x.cov_miss
            .cmp(&y.cov_miss)
            .then_with(|| x.time_grain.cmp(&y.time_grain))
            .then_with(|| xb.cmp(&yb))
            .then_with(|| x.ndims.cmp(&y.ndims))
            .then_with(|| x.cell_size.cmp(&y.cell_size))
            .then_with(|| x.nblocks.cmp(&y.nblocks))
            .then_with(|| yp.cmp(&xp))
            .then_with(|| x.oid.cmp(&y.oid))
    });
}

/// Candidate input for `sift_agg_preagg_visible_parts`.
#[derive(Copy, Clone, Debug, Default)]
pub struct VisiblePartCand {
    pub part_gen: u64,
    pub level: u8,
    pub vis: u32,
    pub cd_bloom: u64,
    pub meets_pend: bool,
    pub seg_has_pdel_and_cd: bool,
}

/// Filters eligible clean/settled parts and writes their indices sorted by ascending `part_gen`.
pub fn select_and_sort_visible_parts(
    cands: &[VisiblePartCand],
    att_bloom: u64,
    is_index_host: bool,
    out_indices: &mut [u32],
) -> usize {
    let mut kept = 0usize;
    for (i, c) in cands.iter().enumerate() {
        if c.level > 0
            && (c.vis == SPV_CLEAN || c.vis == SPV_SETTLED_DV)
            && (att_bloom == 0 || (c.cd_bloom & att_bloom) == 0)
            && !c.meets_pend
            && !(is_index_host && c.seg_has_pdel_and_cd)
            && kept < out_indices.len()
        {
            out_indices[kept] = i as u32;
            kept += 1;
        }
    }
    sift_host::sort::sort_by_key(&mut out_indices[..kept], |&idx| {
        cands[idx as usize].part_gen
    });
    kept
}

#[derive(Debug)]
pub struct LivePartEligibleArgs {
    pub level: u8,
    pub nrows: u32,
    pub granule_rows: u32,
    pub part_flags: u32,
    pub vis: u32,
    pub stored_live: bool,
    pub deletes_heard: bool,
    pub cd_bloom: u64,
    pub att_bloom: u64,
    pub meets_pend: bool,
    pub has_pdel_and_cd: bool,
}
/// Returns `true` if a base part is eligible for `sift_preagg_live_parts`.
#[inline]
pub const fn live_part_eligible(
    LivePartEligibleArgs {
        level,
        nrows,
        granule_rows,
        part_flags,
        vis,
        stored_live,
        deletes_heard,
        cd_bloom,
        att_bloom,
        meets_pend,
        has_pdel_and_cd,
    }: LivePartEligibleArgs,
) -> bool {
    if level == 0
        && !(stored_live && nrows >= granule_rows && (part_flags & SIFT_PART_FLAG_UNFROZEN) == 0)
    {
        return false;
    }
    if vis != SPV_CLEAN
        && vis != SPV_SETTLED_DV
        && !(stored_live && vis == SPV_LIVE_DV && deletes_heard)
    {
        return false;
    }
    !(!stored_live && ((cd_bloom & att_bloom) != 0 || meets_pend || has_pdel_and_cd))
}

/// Checks whether a stored record represents a valid whole-part payload (`whole_part_record_ok`).
#[inline]
pub const fn whole_part_record_ok(
    has_lookup: bool,
    link_mode: u8,
    is_slice: bool,
    rec_granule: u32,
    rec_gran_span: u32,
    desc_ngranules: u32,
    rec_flags: u32,
) -> bool {
    if has_lookup {
        return false;
    }
    link_mode != SIFT_DERIVED_GRANULE_LINKS
        || (!is_slice
            && rec_granule == 0
            && rec_gran_span == desc_ngranules
            && (desc_ngranules == 1
                || (rec_flags & SIFT_DERIVED_PART_PARTIALS) != 0
                || (rec_flags & SIFT_DERIVED_BATCH_DV) == 0))
}

/// Compares two DV bitmasks for exact equality over `nwords` (`dv_gran_matches` / `packed_granule_current`).
#[inline]
pub fn dv_masks_equal(bn: u32, bm: &[u64], dn: u32, dm: &[u64]) -> bool {
    bn == dn && (bn == 0 || bm == dm)
}

/// Decision for the 2-slot `PartBind` (`pb` / `pb_alt`) cache in `preagg_stored.c:fold_derived`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PartBindSlotAction {
    /// Current `pb` is already bound to `(offer_gen, derived_gen, want_tag)`.
    HitCur = 0,
    /// `pb_alt` matches: swap `pb <-> pb_alt` and use without rebinding.
    SwapHitAlt = 1,
    /// Swap `pb <-> pb_alt` to preserve the larger part in `pb_alt`, then bind `pb`.
    SwapAndBind = 2,
    /// Rebind `pb` directly in place.
    BindCur = 3,
}

#[derive(Debug)]
pub struct PartbindSlotActionArgs {
    pub cur_bound_derived: bool,
    pub cur_gen: u64,
    pub cur_part_gen: u64,
    pub cur_sec_tag: u16,
    pub cur_has_pp: bool,
    pub cur_ngranules: u32,
    pub alt_bound_derived: bool,
    pub alt_gen: u64,
    pub alt_part_gen: u64,
    pub alt_sec_tag: u16,
    pub alt_has_pp: bool,
    pub alt_ngranules: u32,
    pub offer_gen: u64,
    pub derived_gen: u64,
    pub want_tag: u16,
}
/// Computes the 2-slot `PartBind` cache action (`preagg_stored.c:fold_derived`).
#[inline]
pub const fn partbind_slot_action(
    PartbindSlotActionArgs {
        cur_bound_derived,
        cur_gen,
        cur_part_gen,
        cur_sec_tag,
        cur_has_pp,
        cur_ngranules,
        alt_bound_derived,
        alt_gen,
        alt_part_gen,
        alt_sec_tag,
        alt_has_pp,
        alt_ngranules,
        offer_gen,
        derived_gen,
        want_tag,
    }: PartbindSlotActionArgs,
) -> PartBindSlotAction {
    let hit_cur = cur_bound_derived
        && cur_gen == offer_gen
        && cur_part_gen == derived_gen
        && cur_has_pp
        && cur_sec_tag == want_tag;
    if hit_cur {
        return PartBindSlotAction::HitCur;
    }
    let hit_alt = alt_bound_derived
        && alt_gen == offer_gen
        && alt_part_gen == derived_gen
        && alt_has_pp
        && alt_sec_tag == want_tag;
    if hit_alt {
        return PartBindSlotAction::SwapHitAlt;
    }
    if cur_bound_derived && (!alt_bound_derived || cur_ngranules >= alt_ngranules) {
        PartBindSlotAction::SwapAndBind
    } else {
        PartBindSlotAction::BindCur
    }
}

/// Summary of one `LivePart` for `fold_derived` live-overlay check and `fold_global`.
#[derive(Copy, Clone, Debug, Default)]
pub struct LivePartCheck {
    pub part_gen: u64,
    pub ngranules: u32,
    pub rec_flags: u32,
    pub has_tail: bool,
    pub has_col_delta: bool,
    pub has_pending: bool,
    pub dv_current: bool,
}

/// Returns `true` if any member part in `parts` requires live overlay (`preagg_stored.c:fold_derived`).
pub fn live_parts_need_overlay(parts: &[LivePartCheck], is_global_record: bool) -> bool {
    parts.iter().any(|p| {
        if is_global_record && (p.rec_flags & SIFT_DERIVED_GLOBAL_MEMBER) == 0 {
            return false;
        }
        p.has_tail
            && ((p.rec_flags & SIFT_DERIVED_BATCH_CD) != 0
                || p.has_col_delta
                || p.has_pending
                || !p.dv_current)
    })
}

/// Collects global-member part generations to skip and total granule count (`preagg_stored.c:fold_global`).
/// Returns `Some((nskip, total_ng))` when `members > 0 && nskip == members`, else `None`.
pub fn collect_global_member_skips(
    parts: &[LivePartCheck],
    members: usize,
    skip_out: &mut [u64],
) -> Option<(usize, u64)> {
    if members == 0 || members > parts.len() {
        return None;
    }
    let mut nskip = 0usize;
    let mut ng = 0u64;
    for p in parts {
        if (p.rec_flags & SIFT_DERIVED_GLOBAL_MEMBER) == 0 {
            continue;
        }
        if nskip >= skip_out.len() {
            return None;
        }
        skip_out[nskip] = p.part_gen;
        nskip += 1;
        ng += u64::from(p.ngranules);
    }
    (nskip == members).then_some((nskip, ng))
}

/// Computes `sift_agg_preagg_base_scan_rows` (`preagg_plan.c`).
#[inline]
pub fn preagg_base_scan_rows(
    is_table: bool,
    rel_rows: f64,
    rel_tuples: f64,
    prune: f64,
    granule_rows: f64,
    has_scan: bool,
    rows_in_units: f64,
) -> f64 {
    let rows = rel_rows.max(1.0);
    if is_table {
        let gran = rel_tuples.min(granule_rows);
        (rel_tuples * prune).max(gran.max(rows))
    } else {
        let src = if has_scan { rows_in_units } else { rel_tuples };
        src.max(rows)
    }
}

/// Matches a lookup raw column name against schema paths (`preagg_plan.c:find_lookup_raw_leaf`).
pub fn find_lookup_raw_leaf(
    group_path: &str,
    name: &str,
    cols: &[(i32, bool, &str)], // (parent, eligible_scalar, path)
) -> i32 {
    if group_path.is_empty() || name.is_empty() {
        return -1;
    }
    for (i, &(_parent, eligible, path)) in cols.iter().enumerate() {
        if !eligible {
            continue;
        }
        if path == name
            || (path.len() == group_path.len() + 1 + name.len()
                && path.starts_with(group_path)
                && path.as_bytes()[group_path.len()] == b'.'
                && &path[group_path.len() + 1..] == name)
        {
            return i as i32;
        }
    }
    -1
}

/// Reference to a single JSONB map member extraction (e.g. `ratings ->> 'overall'`)
/// in a non-unnest aggregate query.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SingleKeyMapRef<'a> {
    pub parent_group_leaf: i32,
    pub value_leaf: i32,
    pub member_key: &'a [u8],
}

/// Summary of one aggregate call for single-key map-unnest soundness checking.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SingleKeyMapAgg {
    pub kind: u32,
    pub uses_extracted_val: bool,
    pub filter_implies_val_notnull: bool,
}

/// Validated single-key JSONB map extraction target for implicit `key = <member_key>` filtering.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct SingleKeyMapResult<'a> {
    pub group_leaf: i32,
    pub value_leaf: i32,
    pub member_key: &'a [u8],
}

/// Verifies that a non-unnest query extracts exactly one JSONB map member key and that every
/// aggregate is sound under missing-key / NULL-value exclusion on a map-unnest preagg.
pub fn classify_single_key_map_query<'a>(
    refs: &[SingleKeyMapRef<'a>],
    aggs: &[SingleKeyMapAgg],
    has_where_val_notnull: bool,
) -> Option<SingleKeyMapResult<'a>> {
    use sift_abi::agg::{SAGG_AVG, SAGG_COUNT, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM};

    let first = *refs.first()?;
    if aggs.is_empty()
        || first.parent_group_leaf < 0
        || first.value_leaf < 0
        || first.member_key.is_empty()
    {
        return None;
    }
    for r in &refs[1..] {
        if r.parent_group_leaf != first.parent_group_leaf
            || r.value_leaf != first.value_leaf
            || r.member_key != first.member_key
        {
            return None;
        }
    }
    if !has_where_val_notnull {
        for a in aggs {
            if a.kind == SAGG_GROUPING || a.filter_implies_val_notnull {
                continue;
            }
            let null_ignoring_val_agg = a.uses_extracted_val
                && matches!(
                    a.kind,
                    SAGG_AVG | SAGG_SUM | SAGG_MIN | SAGG_MAX | SAGG_COUNT
                );
            if !null_ignoring_val_agg {
                return None;
            }
        }
    }
    Some(SingleKeyMapResult {
        group_leaf: first.parent_group_leaf,
        value_leaf: first.value_leaf,
        member_key: first.member_key,
    })
}

/// Checks whether a candidate preagg matches the query's unnest/group-leaf shape
/// (`preagg_plan.c:preagg_cand_matches_query`).
#[inline]
pub const fn preagg_cand_matches_query(
    is_list_lookup: bool,
    has_unnest: bool,
    cand_group_leaf: i32,
    elem_unnest: bool,
    query_group_leaf: i32,
) -> bool {
    if !elem_unnest {
        if is_list_lookup {
            return false;
        }
        if has_unnest {
            return query_group_leaf >= 0 && cand_group_leaf == query_group_leaf;
        }
        return true;
    }
    if is_list_lookup || has_unnest {
        return cand_group_leaf == query_group_leaf;
    }
    true
}

/// Analyzes lookup cubes to compute `(lookup_out_mask, has_overall_rollup)`
/// (`preagg_plan.c:preagg_plan_cand_load_lookup`).
pub fn analyze_lookup_cubes(
    lookup_ncols: i32,
    raw_leaves: [i32; 2],
    cube_flags: &[u8],
    cube_dim_leaves: &[&[u16]],
) -> (u8, bool) {
    let mut out_mask = 0u8;
    if let Some(first_dims) = cube_dim_leaves.first() {
        for &dl in *first_dims {
            let dl_i = i32::from(dl);
            if dl_i >= lookup_ncols {
                let out_idx = dl_i - lookup_ncols;
                if (0..2).contains(&out_idx) {
                    out_mask |= 1u8 << (out_idx as u32);
                }
            }
        }
    }
    let mut has_overall_rollup = false;
    for (&flags, dims) in cube_flags.iter().zip(cube_dim_leaves.iter()) {
        let mut indep = (flags & SIFT_PCUBE_PER_FACT) != 0;
        if indep {
            for &dl in *dims {
                let dl_i = i32::from(dl);
                if dl_i >= lookup_ncols || dl_i == raw_leaves[0] || dl_i == raw_leaves[1] {
                    indep = false;
                    break;
                }
            }
        }
        if indep {
            has_overall_rollup = true;
            break;
        }
    }
    (out_mask, has_overall_rollup)
}

#[derive(Debug)]
pub struct PreaggCandBeatsBestArgs {
    pub base_rows: f64,
    pub cand_rows: f64,
    pub cand_coverage: f64,
    pub cand_rank: f64,
    pub cand_oid: u32,
    pub best_rows: f64,
    pub best_coverage: f64,
    pub best_rank: f64,
    pub best_oid: u32,
}
/// Returns `true` if candidate `(cand_rows, cand_coverage, cand_rank, cand_oid)` beats the
/// current best preagg candidate (`preagg_plan.c:sift_agg_preagg_choose`).
#[inline]
pub fn preagg_cand_beats_best(
    PreaggCandBeatsBestArgs {
        base_rows,
        cand_rows,
        cand_coverage,
        cand_rank,
        cand_oid,
        best_rows,
        best_coverage,
        best_rank,
        best_oid,
    }: PreaggCandBeatsBestArgs,
) -> bool {
    if cand_rows >= base_rows {
        return false;
    }
    if best_rows == base_rows {
        return true;
    }
    let cand_cov = cand_coverage > 0.0;
    let best_cov = best_coverage > 0.0;
    if cand_cov && !best_cov {
        return true;
    }
    if cand_cov != best_cov {
        return false;
    }
    match cand_rank.partial_cmp(&best_rank) {
        Some(Ordering::Less) => true,
        Some(Ordering::Equal) => match cand_rows.partial_cmp(&best_rows) {
            Some(Ordering::Less) => true,
            Some(Ordering::Equal) => cand_oid < best_oid,
            _ => false,
        },
        _ => false,
    }
}

/// Classifies pre-lookup visibility/granularity fallback reason for `sift_agg_preagg_try_stored`.
/// Returns `0` (`SIFT_PREAGG_FB_NONE`) when eligible to proceed, else the `SiftPreaggFallbackReason`.
#[inline]
pub const fn stored_try_precheck_reason(
    vis_per_row: bool,
    is_granule_grain: bool,
    has_dv_blk: bool,
    dv_unsettled: bool,
    granule_visible: bool,
    live_inserts_visible: bool,
) -> u32 {
    if vis_per_row {
        15 // SIFT_PREAGG_FB_PER_ROW_VIS
    } else if !is_granule_grain && has_dv_blk && dv_unsettled {
        9 // SIFT_PREAGG_FB_DV_UNSETTLED
    } else if !granule_visible && !live_inserts_visible {
        16 // SIFT_PREAGG_FB_GRANULE_NOT_VISIBLE
    } else {
        0 // SIFT_PREAGG_FB_NONE
    }
}

#[cfg(test)]
mod single_key_map_tests {
    use super::*;
    use sift_abi::agg::{
        SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX,
        SAGG_MIN, SAGG_SUM,
    };

    #[test]
    fn q09_single_key_ratings_overall_matches_map_unnest_preagg() {
        let refs = [
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"overall",
            },
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"overall",
            },
        ];
        // Exact Q09 P_panel_overall_total aggregates:
        // avg(val), count(val), count(distinct property_id) FILTER (WHERE val IS NOT NULL),
        // count(id) FILTER (WHERE val >= 8 / < 6 / > 6 AND < 8 / <= 6).
        let aggs = [
            SingleKeyMapAgg {
                kind: SAGG_AVG,
                uses_extracted_val: true,
                filter_implies_val_notnull: false,
            },
            SingleKeyMapAgg {
                kind: SAGG_COUNT,
                uses_extracted_val: true,
                filter_implies_val_notnull: false,
            },
            SingleKeyMapAgg {
                kind: SAGG_COUNT_DISTINCT,
                uses_extracted_val: false,
                filter_implies_val_notnull: true,
            },
            SingleKeyMapAgg {
                kind: SAGG_COUNT,
                uses_extracted_val: false,
                filter_implies_val_notnull: true,
            },
            SingleKeyMapAgg {
                kind: SAGG_COUNT,
                uses_extracted_val: false,
                filter_implies_val_notnull: true,
            },
            SingleKeyMapAgg {
                kind: SAGG_COUNT,
                uses_extracted_val: false,
                filter_implies_val_notnull: true,
            },
            SingleKeyMapAgg {
                kind: SAGG_COUNT,
                uses_extracted_val: false,
                filter_implies_val_notnull: true,
            },
        ];
        let matched = classify_single_key_map_query(&refs, &aggs, false)
            .expect("Q09 single-key ratings->>'overall' should be eligible");
        assert_eq!(matched.group_leaf, 10);
        assert_eq!(matched.value_leaf, 12);
        assert_eq!(matched.member_key, b"overall");

        // Matching map-unnest preagg (unnest='ratings.*', group_leaf=10) must match even when !elem_unnest.
        assert!(preagg_cand_matches_query(
            false,
            true,
            10,
            false,
            matched.group_leaf
        ));
        // Mismatched group_leaf (e.g. unnest='sentiment.opinions[]', group_leaf=20) must NOT match.
        assert!(!preagg_cand_matches_query(
            false,
            true,
            20,
            false,
            matched.group_leaf
        ));
        // List-lookup preagg must NEVER match non-unnest single-key query.
        assert!(!preagg_cand_matches_query(
            true,
            true,
            10,
            false,
            matched.group_leaf
        ));
        // Plain non-unnest preagg remains eligible to compete on cost.
        assert!(preagg_cand_matches_query(
            false,
            false,
            -1,
            false,
            matched.group_leaf
        ));
        // Legacy non-unnest query without single-key extraction (query_group_leaf = -1) rejects unnest preagg.
        assert!(!preagg_cand_matches_query(false, true, 10, false, -1));
    }

    #[test]
    fn unguarded_count_star_and_fact_aggs_rejected_without_notnull_where() {
        let refs = [SingleKeyMapRef {
            parent_group_leaf: 10,
            value_leaf: 12,
            member_key: b"overall",
        }];
        let unsafe_cases: &[(&str, SingleKeyMapAgg)] = &[
            (
                "count(*) without WHERE IS NOT NULL",
                SingleKeyMapAgg {
                    kind: SAGG_COUNT_STAR,
                    uses_extracted_val: false,
                    filter_implies_val_notnull: false,
                },
            ),
            (
                "count(id) without FILTER or WHERE IS NOT NULL",
                SingleKeyMapAgg {
                    kind: SAGG_COUNT,
                    uses_extracted_val: false,
                    filter_implies_val_notnull: false,
                },
            ),
            (
                "count(distinct property_id) without FILTER or WHERE IS NOT NULL",
                SingleKeyMapAgg {
                    kind: SAGG_COUNT_DISTINCT,
                    uses_extracted_val: false,
                    filter_implies_val_notnull: false,
                },
            ),
        ];
        for &(label, bad_agg) in unsafe_cases {
            let aggs = [
                SingleKeyMapAgg {
                    kind: SAGG_AVG,
                    uses_extracted_val: true,
                    filter_implies_val_notnull: false,
                },
                bad_agg,
            ];
            assert!(
                classify_single_key_map_query(&refs, &aggs, false).is_none(),
                "expected rejection for {label}"
            );
            // With explicit WHERE (ratings->>'overall') IS NOT NULL, rows lacking 'overall'
            // are already filtered out, so count(*) / count(id) / count(distinct) are sound.
            assert!(
                classify_single_key_map_query(&refs, &aggs, true).is_some(),
                "expected acceptance with WHERE IS NOT NULL for {label}"
            );
        }
    }

    #[test]
    fn multiple_distinct_keys_and_invalid_refs_rejected() {
        let aggs = [
            SingleKeyMapAgg {
                kind: SAGG_AVG,
                uses_extracted_val: true,
                filter_implies_val_notnull: false,
            },
            SingleKeyMapAgg {
                kind: SAGG_SUM,
                uses_extracted_val: true,
                filter_implies_val_notnull: false,
            },
            SingleKeyMapAgg {
                kind: SAGG_MIN,
                uses_extracted_val: true,
                filter_implies_val_notnull: false,
            },
            SingleKeyMapAgg {
                kind: SAGG_MAX,
                uses_extracted_val: true,
                filter_implies_val_notnull: false,
            },
            SingleKeyMapAgg {
                kind: SAGG_GROUPING,
                uses_extracted_val: false,
                filter_implies_val_notnull: false,
            },
        ];

        // Multiple distinct keys ratings->>'a' and ratings->>'b' must be rejected.
        let multi_key_refs = [
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"a",
            },
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"b",
            },
        ];
        assert!(classify_single_key_map_query(&multi_key_refs, &aggs, true).is_none());

        // Different parent group leaves must be rejected.
        let diff_group_refs = [
            SingleKeyMapRef {
                parent_group_leaf: 10,
                value_leaf: 12,
                member_key: b"overall",
            },
            SingleKeyMapRef {
                parent_group_leaf: 20,
                value_leaf: 22,
                member_key: b"overall",
            },
        ];
        assert!(classify_single_key_map_query(&diff_group_refs, &aggs, true).is_none());

        // Empty key or no refs or no aggs must be rejected.
        assert!(classify_single_key_map_query(&[], &aggs, true).is_none());
        let empty_key = [SingleKeyMapRef {
            parent_group_leaf: 10,
            value_leaf: 12,
            member_key: b"",
        }];
        assert!(classify_single_key_map_query(&empty_key, &aggs, true).is_none());
        let valid_ref = [SingleKeyMapRef {
            parent_group_leaf: 10,
            value_leaf: 12,
            member_key: b"overall",
        }];
        assert!(classify_single_key_map_query(&valid_ref, &[], true).is_none());
    }
}
