//! Safe Rust logic for `src/col/f2/agg/two_preagg_cohort.c` and `src/col/f2/agg/two_preagg_shared.c`:
//! - Civil-date whole-month day count (`whole_month_days`)
//! - Month-only plan check (`plan_is_month_only`)
//! - Cohort stored-vs-stream pricing (`cohort_arm_best_cube`, `cohort_worth_stored_decision`)
//! - Pair rollup cube matching and open-addressing hash-free `RollupCellIndex` (`verify_null_sub_with_bins`)
//! - Distinct ref capacity (`dist_ref_capacity`) and per-arm `WholeGenSet` (`whole_gens`/`whole_ht`).

use crate::f2_root::check_aux_preagg::{
    PDIM_MONTH, PDIST_DICT_BM, PDIST_I64_COUNTED, PDIST_I64_DELTA, PDIST_I64_DELTA_C,
    PDIST_I64_FIXED, PDIST_I64_LIST, PDIST_INLINE_I64, PDIST_INLINE_U32, PDIST_U32_LIST,
};
use std::collections::HashSet;

use super::super::preagg::plan_live::find_unused_dim;

const PDIM_TS_DAY: u8 = 5;
const PDIM_TS_MONTH: u8 = 6;
const PDIM_DATE_DAY: u8 = 12;
const PDIM_DATE_MONTH: u8 = 13;

const PREAGG_CELL_DECODE_SCALE: f64 = 3.75;
const PREAGG_PAGE_READ_WORK: f64 = 750.0;
const PREAGG_STORED_WORK_COST: f64 = 0.000192;
const TWO_STREAM_BASE_PAGE_COST: f64 = 0.4;
const TWO_STREAM_ROW_COST: f64 = 0.011;

const PDIST_MODE_MASK: u8 = 0x0F;
const PAG_DIST_PACKED_MAX: u32 = 8192;

/// Convert PostgreSQL `DateADT` (days since 2000-01-01) to Gregorian `(year, month, day)`.
/// Matches PostgreSQL `j2date(d + POSTGRES_EPOCH_JDATE)`.
#[inline]
fn pg_day_to_ymd(pg_day: i32) -> (i32, i32, i32) {
    // Days since 0000-03-01 (Howard Hinnant algorithm): 2000-01-01 is 719468 + 10957 = 730425.
    let z = i64::from(pg_day) + 730_425;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let mut y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    (y as i32, m as i32, d as i32)
}

/// Convert Gregorian `(year, month, day)` to PostgreSQL `DateADT` (days since 2000-01-01).
#[inline]
fn ymd_to_pg_day(year: i32, month: i32, day: i32) -> i32 {
    let mut y = i64::from(year);
    if month <= 2 {
        y -= 1;
    }
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let z = era * 146_097 + (doe as i64);
    (z - 730_425) as i32
}

/// Counts days covered by whole calendar months inside `[lo_day, hi_day]` (`two_preagg_cohort.c:whole_month_days`).
pub fn whole_month_days(lo_day: f64, hi_day: f64) -> f64 {
    if hi_day < lo_day {
        return 0.0;
    }
    let (mut y, mut m, d) = pg_day_to_ymd(lo_day as i32);
    if d > 1 {
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    let ms = ymd_to_pg_day(y, m, 1);
    let (ey, em, _) = pg_day_to_ymd((hi_day as i32).wrapping_add(1));
    let me = ymd_to_pg_day(ey, em, 1);
    if me > ms { f64::from(me - ms) } else { 0.0 }
}

/// Checks whether a set of flattened dim kinds across cubes has at least one month dim and zero day dims
/// (`two_preagg_cohort.c:sift_preagg_plan_is_month_only`).
pub fn plan_kinds_month_only(dim_kinds: &[u8]) -> bool {
    let mut saw_month = false;
    let mut saw_day = false;
    for &k in dim_kinds {
        if k == PDIM_MONTH || k == PDIM_TS_MONTH || k == PDIM_DATE_MONTH {
            saw_month = true;
        } else if k == PDIM_TS_DAY || k == PDIM_DATE_DAY {
            saw_day = true;
        }
    }
    saw_month && !saw_day
}

#[inline]
pub fn live_data_blocks(
    total_derived_bytes: f64,
    sample_part_bytes: f64,
    total_blocks: f64,
    fixed_blocks: f64,
    blcksz: f64,
) -> f64 {
    let avail = (total_blocks - fixed_blocks).max(0.0);
    let parts = (total_derived_bytes / sample_part_bytes).max(1.0);
    let part_blocks = (sample_part_bytes / blcksz).ceil();
    (parts * part_blocks).min(avail)
}

#[inline]
fn cube_read_cells(cells: f64, blocks: u32, lead_keys: u32, lead_sel: f64) -> f64 {
    let kpb = if blocks > 0 {
        f64::from(lead_keys) / f64::from(blocks)
    } else {
        0.0
    };
    if kpb <= 0.0 || lead_sel >= 1.0 {
        return cells;
    }
    cells * (1.0 - (1.0 - lead_sel.max(0.0)).powf(kpb))
}

#[inline]
fn stored_read_work(pages: f64, decode_work: f64) -> f64 {
    pages * PREAGG_PAGE_READ_WORK + decode_work
}

#[derive(Debug)]
pub struct EvalStoredArmCubesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub total_derived_bytes: f64,
    pub sample_part_bytes: f64,
    pub total_blocks: f64,
    pub meta_slab_end: f64,
    pub blcksz: f64,
    pub star_sel: f64,
    pub cov_share: f64,
    pub cube_cells: &'a0 [f64],
    pub soa_blocks: &'a1 [u32],
    pub lead_keys: &'a2 [u32],
    pub arm_best: &'a3 mut f64,
    pub arm_work: &'a4 mut f64,
    pub arm_pages: &'a5 mut f64,
}
/// Evaluates all cubes in a stored candidate and updates `(arm_best, arm_work, arm_pages)`
/// (`two_preagg_cohort.c:arm_best_stored_candidate`).
pub fn eval_stored_arm_cubes(
    EvalStoredArmCubesArgs {
        total_derived_bytes,
        sample_part_bytes,
        total_blocks,
        meta_slab_end,
        blcksz,
        star_sel,
        cov_share,
        cube_cells,
        soa_blocks,
        lead_keys,
        arm_best,
        arm_work,
        arm_pages,
    }: EvalStoredArmCubesArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    if sample_part_bytes <= 0.0 || cov_share <= 0.0 {
        return false;
    }
    let fixed_blocks = meta_slab_end.min(total_blocks);
    // Reading a narrow time slice touches the root metadata page plus a small
    // directory head and per-part metadata proportional to `cov_share`, not the
    // entire `meta_slab_end`.
    let meta_read_blocks =
        (fixed_blocks.min(2.0) + fixed_blocks * cov_share.clamp(0.0, 1.0)).min(fixed_blocks);
    let data_blocks = live_data_blocks(
        total_derived_bytes,
        sample_part_bytes,
        total_blocks,
        fixed_blocks,
        blcksz,
    );
    let parts = (total_derived_bytes / sample_part_bytes).max(1.0);
    let nc = cube_cells.len().min(soa_blocks.len()).min(lead_keys.len());
    let mut improved = false;
    for k in 0..nc {
        let cells = cube_cells[k] * parts * cov_share;
        let read_cells = cube_read_cells(cells, soa_blocks[k], lead_keys[k], star_sel);
        let block_share = if cells > 0.0 { read_cells / cells } else { 1.0 };
        let nblocks = meta_read_blocks + data_blocks * cov_share * block_share;
        let w = read_cells * (0.85 * PREAGG_CELL_DECODE_SCALE);
        let total = stored_read_work(nblocks, w);
        if *arm_best < 0.0 || total < *arm_best {
            *arm_best = total;
            *arm_work = w;
            *arm_pages = nblocks;
            improved = true;
        }
    }
    improved
}

/// Floors `star_sel` against a conservative fraction of an active scope route's
/// granule share so underestimated star CTEs do not collapse streaming cost.
#[inline]
pub fn cohort_star_sel_with_route_share(star_sel: f64, route_share: f64) -> f64 {
    let sel = star_sel.clamp(0.0, 1.0);
    if route_share > 0.0 && route_share < 1.0 {
        sel.max((route_share * 0.25).clamp(0.0, 1.0))
    } else {
        sel
    }
}

#[derive(Debug)]
pub struct CohortWorthStoredDecisionArgs {
    pub base_rows: f64,
    pub stream_blocks: f64,
    pub star_sel: f64,
    pub range_share: f64,
    pub dead_probe_cost: f64,
    pub pages: f64,
    pub decode_work: f64,
    pub window_days: f64,
    pub full_days: f64,
    pub n_unserved: i32,
    pub n_month_only: i32,
}
/// Plan-time stored-vs-stream decision (`two_preagg_cohort.c:sift_f2_preagg_cohort_worth_stored`).
pub fn cohort_worth_stored_decision(
    CohortWorthStoredDecisionArgs {
        base_rows,
        stream_blocks,
        star_sel,
        range_share,
        dead_probe_cost,
        pages,
        decode_work,
        window_days,
        full_days,
        n_unserved,
        n_month_only,
    }: CohortWorthStoredDecisionArgs,
) -> bool {
    let mut streamed: f64 = if n_unserved > 0 { 1.0 } else { 0.0 };
    if window_days > 0.0 && full_days < window_days && n_month_only > 0 {
        streamed = streamed.max(1.0 - full_days / window_days);
    }
    let stream_cost = stream_blocks * (0.08 + 0.92 * star_sel) * TWO_STREAM_BASE_PAGE_COST
        + star_sel * base_rows * range_share * (TWO_STREAM_ROW_COST + dead_probe_cost);
    let stored_cost =
        stored_read_work(pages, decode_work) * PREAGG_STORED_WORK_COST + streamed * stream_cost;
    stored_cost <= stream_cost
}

#[derive(Debug)]
pub struct MatchPairRollupDimsArgs<'a2, 'a3, 'a4, 'a5> {
    pub rcd_bin_meas: u8,
    pub rcd_bin_cut: [u64; 2],
    pub rcd_leaves: &'a2 [u16],
    pub rcd_kinds: &'a3 [u8],
    pub kind_mask: u8,
    pub sub_dim: usize,
    pub dim_map_out: &'a4 mut [i32],
    pub parent_dim_out: &'a5 mut [i32],
}
/// Matches a rollup cube (`rcd`) against `cd` with `sub_dim` dropped (`two_preagg_cohort.c:find_pair_rollup_cube`).
pub fn match_pair_rollup_dims(
    cd_flags: u8,
    cd_bin_meas: u8,
    cd_bin_cut: [u64; 2],
    cd_leaves: &[u16],
    cd_kinds: &[u8],
    rcd_flags: u8,
    MatchPairRollupDimsArgs {
        rcd_bin_meas,
        rcd_bin_cut,
        rcd_leaves,
        rcd_kinds,
        kind_mask,
        sub_dim,
        dim_map_out,
        parent_dim_out,
    }: MatchPairRollupDimsArgs<'_, '_, '_, '_>,
) -> bool {
    if cd_leaves.is_empty()
        || rcd_leaves.len() != cd_leaves.len() - 1
        || (rcd_flags & kind_mask) != (cd_flags & kind_mask)
        || rcd_bin_meas != cd_bin_meas
        || rcd_bin_cut != cd_bin_cut
    {
        return false;
    }
    let mut used = 0u32;
    for d in 0..cd_leaves.len() {
        if d == sub_dim {
            if d < dim_map_out.len() {
                dim_map_out[d] = -1;
            }
            continue;
        }
        let hit = find_unused_dim(
            rcd_leaves,
            rcd_kinds,
            used,
            i32::from(cd_leaves[d]),
            cd_kinds[d],
        );
        if hit < 0 {
            return false;
        }
        let hu = hit as usize;
        if d < dim_map_out.len() {
            dim_map_out[d] = hit;
        }
        if hu < parent_dim_out.len() {
            parent_dim_out[hu] = d as i32;
        }
        used |= 1u32 << (hit as u32);
    }
    true
}

const ROLLUP_HASH_MUL: u64 = 0xD6E8_FEB8_6659_FD93;

#[inline]
fn hash_rollup_key(nm: u16, keys: &[i64]) -> u64 {
    let mut h = u64::from(nm).wrapping_add(0x9E37_79B9_7F4A_7C15);
    for &k in keys {
        h = (h ^ (k as u64)).wrapping_mul(ROLLUP_HASH_MUL);
    }
    h ^= h >> 32;
    h = h.wrapping_mul(ROLLUP_HASH_MUL);
    h ^ (h >> 32)
}

#[derive(Copy, Clone, Debug)]
struct RollupEntry {
    hash: u64,
    rc: u32,
    nm: u16,
}

/// Safe open-addressed hash table + `sum_fcnt` array for
/// `two_preagg_cohort.c:verify_null_sub_with_bins`.
///
/// Hashes and compares only `nm` + `keys[0..ndims]` with power-of-2 linear probing
/// and packed `ndims`-stride key storage.
#[derive(Debug, Default)]
pub struct RollupCellIndex {
    ndims: usize,
    slots: Vec<u32>,
    entries: Vec<RollupEntry>,
    entry_keys: Vec<i64>,
    sum_fcnt: Vec<u64>,
}

impl RollupCellIndex {
    pub fn new(ndims: usize, nrcells: usize) -> Self {
        let ndims = ndims.min(16);
        let cap = if nrcells == 0 {
            0
        } else {
            nrcells.saturating_mul(2).next_power_of_two().max(16)
        };
        Self {
            ndims,
            slots: vec![0u32; cap],
            entries: Vec::with_capacity(nrcells),
            entry_keys: Vec::with_capacity(nrcells.saturating_mul(ndims)),
            sum_fcnt: vec![0u64; nrcells],
        }
    }

    #[cold]
    #[inline(never)]
    fn grow(&mut self) {
        let new_cap = if self.slots.is_empty() {
            16
        } else {
            self.slots.len() * 2
        };
        let mut new_slots = vec![0u32; new_cap];
        let mask = new_cap - 1;
        for (idx, entry) in self.entries.iter().enumerate() {
            let mut pos = (entry.hash as usize) & mask;
            while new_slots[pos] != 0 {
                pos = (pos + 1) & mask;
            }
            new_slots[pos] = (idx as u32) + 1;
        }
        self.slots = new_slots;
    }

    #[inline]
    fn insert_canonical(&mut self, rc: u32, nm: u16, keys: &[i64]) {
        if (self.entries.len() + 1) * 2 > self.slots.len() {
            self.grow();
        }
        let ndims = self.ndims;
        let h = hash_rollup_key(nm, keys);
        let mask = self.slots.len() - 1;
        let mut pos = (h as usize) & mask;
        loop {
            let raw = self.slots[pos];
            if raw == 0 {
                let idx = self.entries.len() as u32;
                self.entries.push(RollupEntry { hash: h, rc, nm });
                self.entry_keys.extend_from_slice(keys);
                self.slots[pos] = idx + 1;
                return;
            }
            let idx = (raw - 1) as usize;
            let e = self.entries[idx];
            if e.hash == h && e.nm == nm {
                let base = idx * ndims;
                if self.entry_keys[base..base + ndims] == *keys {
                    return;
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    #[inline]
    fn lookup_canonical(&self, nm: u16, keys: &[i64]) -> Option<u32> {
        if self.slots.is_empty() {
            return None;
        }
        let ndims = self.ndims;
        let h = hash_rollup_key(nm, keys);
        let mask = self.slots.len() - 1;
        let mut pos = (h as usize) & mask;
        loop {
            let raw = self.slots[pos];
            if raw == 0 {
                return None;
            }
            let idx = (raw - 1) as usize;
            let e = self.entries[idx];
            if e.hash == h && e.nm == nm {
                let base = idx * ndims;
                if self.entry_keys[base..base + ndims] == *keys {
                    return Some(e.rc);
                }
            }
            pos = (pos + 1) & mask;
        }
    }

    #[inline]
    pub fn insert_rollup(&mut self, rc: u32, nm: u16, keys: &[i64]) {
        if nm == 0 && keys.len() >= self.ndims {
            self.insert_canonical(rc, 0, &keys[..self.ndims]);
            return;
        }
        let mut arr = [0i64; 16];
        for d in 0..self.ndims.min(keys.len()) {
            if ((nm >> d) & 1) == 0 {
                arr[d] = keys[d];
            }
        }
        self.insert_canonical(rc, nm, &arr[..self.ndims]);
    }

    #[inline]
    pub fn project_and_lookup(
        &self,
        cd_ndims: usize,
        grp_nm: u16,
        grp_keys: &[i64],
        sub_dim: usize,
        dim_map: &[i32],
    ) -> Option<u32> {
        let mut nm = 0u16;
        let mut arr = [0i64; 16];
        for d in 0..cd_ndims.min(grp_keys.len()).min(dim_map.len()) {
            if d == sub_dim {
                continue;
            }
            let rd = dim_map[d];
            if rd < 0 || (rd as usize) >= self.ndims {
                continue;
            }
            let rdu = rd as usize;
            if ((grp_nm >> d) & 1) != 0 {
                nm |= 1u16 << (rdu as u32);
            } else {
                arr[rdu] = grp_keys[d];
            }
        }
        self.lookup_canonical(nm, &arr[..self.ndims])
    }

    pub fn add_fcnt(
        &mut self,
        cd_ndims: usize,
        grp_nm: u16,
        grp_keys: &[i64],
        sub_dim: usize,
        dim_map: &[i32],
        fcnt: u64,
    ) {
        if let Some(rc) = self.project_and_lookup(cd_ndims, grp_nm, grp_keys, sub_dim, dim_map)
            && let Some(slot) = self.sum_fcnt.get_mut(rc as usize)
        {
            *slot = slot.wrapping_add(fcnt);
        }
    }

    #[inline]
    pub fn sum_fcnt_of(&self, rc: u32) -> u64 {
        self.sum_fcnt.get(rc as usize).copied().unwrap_or(0)
    }
}

/// Computes distinct-value capacity for a `SiftPreaggDistRef` (`two_preagg_shared.c:two_preagg_dist_capacity`).
#[inline]
pub fn dist_ref_capacity(mode: u8, len: u16, count: u8) -> u32 {
    match mode & PDIST_MODE_MASK {
        PDIST_U32_LIST => u32::from(len) / 4,
        PDIST_I64_LIST => u32::from(count),
        PDIST_INLINE_I64 | PDIST_INLINE_U32 => 1,
        PDIST_I64_DELTA | PDIST_I64_DELTA_C | PDIST_I64_COUNTED => {
            if count != 0 {
                u32::from(count)
            } else {
                u32::from(len).min(PAG_DIST_PACKED_MAX)
            }
        }
        PDIST_I64_FIXED => (u32::from(len) / 8).min(PAG_DIST_PACKED_MAX),
        PDIST_DICT_BM => u32::from(len) * 8,
        _ => 0,
    }
}

/// Safe Rust replacement for per-arm `whole_gens` + `whole_ht` open-addressing hash set
/// (`two_preagg_shared.c:two_preagg_shared_arm_whole_{done,add}`).
#[derive(Debug, Default)]
pub struct WholeGenSet {
    seen: HashSet<u64>,
    ordered: Vec<u64>,
}

impl WholeGenSet {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn contains(&self, gen_id: u64) -> bool {
        self.seen.contains(&gen_id)
    }

    #[inline]
    pub fn insert(&mut self, gen_id: u64) {
        if self.seen.insert(gen_id) {
            self.ordered.push(gen_id);
        }
    }

    #[inline]
    pub fn slice(&self) -> &[u64] {
        &self.ordered
    }
}

/// Whether `sift_two_stream_cov` should prefer lazy B-tree dimension probing
/// over eager keyed-dimension materialization (and bypass the `outer_keeps_cubes`
/// veto).
///
/// When stored preagg already covered granules (`has_cov && any_covered`), the
/// stream only scans the uncovered tail granules; eagerly opening a keyed
/// dimension runs its outer subplan across the full query range for all
/// granules, paying ~900+ buffer hits and ~17-25 ms to serve a handful of
/// uncovered granules.
#[inline]
pub const fn stream_cov_prefer_lazy_star(has_cov: bool, any_covered: bool) -> bool {
    has_cov && any_covered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_day_small_star_sel_granule_preagg_keeps_stored_arms() {
        let range_share = 2.0 / 730.0;
        let star_sel = 14.0 / 3000.0;
        let (mut arm_best, mut arm_work, mut arm_pages) = (-1.0, 0.0, 0.0);
        assert!(eval_stored_arm_cubes(EvalStoredArmCubesArgs {
            total_derived_bytes: 64_000_000.0,
            sample_part_bytes: 6_400_000.0,
            total_blocks: 10_000.0,
            meta_slab_end: 300.0,
            blcksz: 8192.0,
            star_sel,
            cov_share: range_share,
            cube_cells: &[1_000_000.0],
            soa_blocks: &[500],
            lead_keys: &[3000],
            arm_best: &mut arm_best,
            arm_work: &mut arm_work,
            arm_pages: &mut arm_pages,
        }));

        let stream_blocks = 500.0 + (100_000.0 - 500.0) * range_share;
        assert!(
            cohort_worth_stored_decision(CohortWorthStoredDecisionArgs {
                base_rows: 3_000_000.0,
                stream_blocks,
                star_sel,
                range_share,
                dead_probe_cost: 0.0,
                pages: arm_pages,
                decode_work: arm_work * 3.0,
                window_days: 2.0,
                full_days: 0.0,
                n_unserved: 0,
                n_month_only: 0,
            }),
            "2-day granule preagg cohort with underestimated star_sel should keep stored arms (arm_pages={arm_pages}, arm_work={arm_work})"
        );
    }

    #[test]
    fn two_day_month_only_or_unserved_arm_still_streams() {
        let range_share = 2.0 / 730.0;
        let star_sel = 14.0 / 3000.0;
        let stream_blocks = 500.0 + (100_000.0 - 500.0) * range_share;
        assert!(!cohort_worth_stored_decision(
            CohortWorthStoredDecisionArgs {
                base_rows: 3_000_000.0,
                stream_blocks,
                star_sel,
                range_share,
                dead_probe_cost: 0.0,
                pages: 10.0,
                decode_work: 5_000.0,
                window_days: 2.0,
                full_days: 0.0,
                n_unserved: 0,
                n_month_only: 1,
            }
        ));
        assert!(!cohort_worth_stored_decision(
            CohortWorthStoredDecisionArgs {
                base_rows: 3_000_000.0,
                stream_blocks,
                star_sel,
                range_share,
                dead_probe_cost: 0.0,
                pages: 10.0,
                decode_work: 5_000.0,
                window_days: 2.0,
                full_days: 0.0,
                n_unserved: 1,
                n_month_only: 0,
            }
        ));
    }

    #[test]
    fn full_range_meta_slab_accounting_unchanged() {
        let (mut arm_best, mut arm_work, mut arm_pages) = (-1.0, 0.0, 0.0);
        assert!(eval_stored_arm_cubes(EvalStoredArmCubesArgs {
            total_derived_bytes: 16_384.0,
            sample_part_bytes: 8_192.0,
            total_blocks: 100.0,
            meta_slab_end: 40.0,
            blcksz: 8192.0,
            star_sel: 1.0,
            cov_share: 1.0,
            cube_cells: &[100.0],
            soa_blocks: &[4],
            lead_keys: &[20],
            arm_best: &mut arm_best,
            arm_work: &mut arm_work,
            arm_pages: &mut arm_pages,
        }));
        assert!((arm_pages - 42.0).abs() < 1e-9, "expected 40 fixed + 2 data blocks, got {arm_pages}");
    }

    #[test]
    fn route_share_floors_underestimated_star_sel() {
        let raw = 14.0 / 3000.0;
        let floored = cohort_star_sel_with_route_share(raw, 0.20);
        assert!((floored - 0.05).abs() < 1e-12);
        // Unpruned / unknown route share (1.0) or zero does not distort star_sel.
        assert!((cohort_star_sel_with_route_share(raw, 1.0) - raw).abs() < 1e-12);
        assert!((cohort_star_sel_with_route_share(raw, 0.0) - raw).abs() < 1e-12);
        // Larger star_sel is preserved.
        assert!((cohort_star_sel_with_route_share(0.30, 0.20) - 0.30).abs() < 1e-12);
    }

    #[test]
    fn two_day_wide_span_narrow_slice_keeps_stored_arms() {
        // Reproduces Q11/Q74: 4-day window over an 8572-day span (range_share ~ 0.000467),
        // small stream_blocks (~16.4), route_share-floored star_sel (~0.0116), granule preagg.
        let range_share = 4.0 / 8572.0;
        let star_sel = cohort_star_sel_with_route_share(0.004, 0.046515);
        let (mut arm_best, mut arm_work, mut arm_pages) = (-1.0, 0.0, 0.0);
        assert!(eval_stored_arm_cubes(EvalStoredArmCubesArgs {
            total_derived_bytes: 64_000_000.0,
            sample_part_bytes: 6_400_000.0,
            total_blocks: 10_000.0,
            meta_slab_end: 200.0,
            blcksz: 8192.0,
            star_sel,
            cov_share: range_share,
            cube_cells: &[100_000.0],
            soa_blocks: &[500],
            lead_keys: &[3000],
            arm_best: &mut arm_best,
            arm_work: &mut arm_work,
            arm_pages: &mut arm_pages,
        }));
        assert!(
            cohort_worth_stored_decision(CohortWorthStoredDecisionArgs {
                base_rows: 6_325_547.0,
                stream_blocks: 16.4,
                star_sel,
                range_share,
                dead_probe_cost: 0.0,
                pages: arm_pages,
                decode_work: arm_work * 3.0,
                window_days: 4.0,
                full_days: 0.0,
                n_unserved: 0,
                n_month_only: 0,
            }),
            "narrow 2-day granule preagg slice should keep stored arms (arm_pages={arm_pages}, arm_work={arm_work})"
        );
    }

    #[test]
    fn projected_rollup_star_spec_matches_arm1_spec_key() {
        // Synthetic mirror of `star_read.rs:spec_key` hashing (bound_mask + per-dim bounds)
        // to prove projecting Arm 0's `star` through `dim_map` produces the exact same
        // bound_mask, per-dim bounds, and spec_key as Arm 1's directly-built `star` spec.
        #[derive(Clone, Debug, Default, Eq, PartialEq)]
        struct TestBound {
            has_lo: bool,
            lo: i64,
            has_hi: bool,
            hi: i64,
            require_nonnull: bool,
            require_null: bool,
            spans: Vec<i64>,
        }

        fn hash_spec(ndims: usize, bound_mask: u16, bounds: &[TestBound; 16]) -> u64 {
            let mut h: u64 = u64::from(bound_mask);
            for (d, b) in bounds.iter().enumerate().take(ndims) {
                if (bound_mask & (1u16 << d)) == 0 {
                    continue;
                }
                let head: [i64; 7] = [
                    i64::from(b.has_lo),
                    b.lo,
                    i64::from(b.has_hi),
                    b.hi,
                    i64::from(b.require_nonnull),
                    i64::from(b.require_null),
                    b.spans.len() as i64,
                ];
                for &w in &head {
                    h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (w as u64);
                }
                for &v in &b.spans {
                    h = h.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (v as u64);
                }
            }
            h | 1
        }

        let b_loc = TestBound {
            has_lo: true,
            lo: 10,
            has_hi: true,
            hi: 30,
            require_nonnull: true,
            require_null: false,
            spans: vec![10, 20, 30],
        };
        let b_day = TestBound {
            has_lo: true,
            lo: 9500,
            has_hi: true,
            hi: 9530,
            require_nonnull: true,
            require_null: false,
            spans: Vec::new(),
        };

        // Test all sub_dim positions: end (2), middle (1), start (0).
        let cases: [(&[u16], usize); 3] = [
            (&[100, 200, 300], 2),
            (&[100, 300, 200], 1),
            (&[300, 100, 200], 0),
        ];
        let rcd_leaves = [100u16, 200u16];
        let rcd_kinds = [1u8, 12u8];
        let cd_kinds_for = |sub_dim: usize| match sub_dim {
            2 => [1u8, 12u8, 1u8],
            1 => [1u8, 1u8, 12u8],
            _ => [1u8, 1u8, 12u8],
        };

        // Arm 1's direct spec on rcd ([100, 200]): dim 0 = b_loc, dim 1 = b_day.
        let mut arm1_bounds: [TestBound; 16] = core::array::from_fn(|_| TestBound::default());
        arm1_bounds[0] = b_loc.clone();
        arm1_bounds[1] = b_day.clone();
        let arm1_mask = (1u16 << 0) | (1u16 << 1);
        let arm1_key = hash_spec(2, arm1_mask, &arm1_bounds);

        for (cd_leaves, sub_dim) in cases {
            let cd_kinds = cd_kinds_for(sub_dim);
            let mut dim_map = [-1i32; 3];
            let mut parent_dim = [-1i32; 2];
            assert!(match_pair_rollup_dims(
                0,
                0,
                [0, 0],
                cd_leaves,
                &cd_kinds,
                0,
                MatchPairRollupDimsArgs {
                    rcd_bin_meas: 0,
                    rcd_bin_cut: [0, 0],
                    rcd_leaves: &rcd_leaves,
                    rcd_kinds: &rcd_kinds,
                    kind_mask: 0,
                    sub_dim,
                    dim_map_out: &mut dim_map,
                    parent_dim_out: &mut parent_dim,
                },
            ));

            // Arm 0's star spec has bounds on leaves 100 and 200, NOT on sub_dim (300).
            let mut star_bounds: [TestBound; 16] = core::array::from_fn(|_| TestBound::default());
            let mut star_mask = 0u16;
            for (d, &leaf) in cd_leaves.iter().enumerate() {
                if leaf == 100 {
                    star_mask |= 1u16 << d;
                    star_bounds[d] = b_loc.clone();
                } else if leaf == 200 {
                    star_mask |= 1u16 << d;
                    star_bounds[d] = b_day.clone();
                }
            }
            assert_eq!((star_mask >> sub_dim) & 1, 0);

            // Project Arm 0's star spec through dim_map onto rcd.
            let mut rspec_bounds: [TestBound; 16] = core::array::from_fn(|_| TestBound::default());
            let mut rspec_mask = 0u16;
            for d in 0..cd_leaves.len() {
                if (star_mask & (1u16 << d)) == 0 {
                    continue;
                }
                let rd = dim_map[d];
                assert!(rd >= 0);
                let rdu = rd as usize;
                rspec_mask |= 1u16 << rdu;
                rspec_bounds[rdu] = star_bounds[d].clone();
            }

            assert_eq!(rspec_mask, arm1_mask);
            assert_eq!(rspec_bounds[0], arm1_bounds[0]);
            assert_eq!(rspec_bounds[1], arm1_bounds[1]);
            assert_eq!(hash_spec(2, rspec_mask, &rspec_bounds), arm1_key);
        }
    }

    #[test]
    fn stream_cov_prefer_lazy_star_only_when_preagg_covered_granules() {
        for (has_cov, any_covered, expect) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            assert_eq!(
                stream_cov_prefer_lazy_star(has_cov, any_covered),
                expect,
                "has_cov={has_cov} any_covered={any_covered}"
            );
        }
    }
}
