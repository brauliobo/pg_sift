//! Safe Rust scan setup, shortcut planning, and projection sort-plan cost/shape
//! helpers for `src/col/f2/agg/scan.c` and `src/col/f2/agg/proj/sort_plan.c`.

/// `AGG_DCAP_*` bitflags from `src/col/f2/agg/scan_int.h`.
pub const AGG_DCAP_DIST: u8 = 1 << 1;
pub const AGG_DCAP_COUNT: u8 = 1 << 3;
pub const AGG_DCAP_BLOCK: u8 = 1 << 7;

pub use crate::scan::fill_engine::AGG_DCAP_FILTER;
/// `SAGG_COUNT` and `SAGG_COUNT_DISTINCT` from `src/agg/engine.h`.
pub use sift_abi::agg::{SAGG_COUNT, SAGG_COUNT_DISTINCT};

/// `SC_*` shortcut flags from `src/col/f2/agg/scan.c`.
pub const SC_STAT: u32 = 1 << 0;
pub const SC_CUBES: u32 = 1 << 1;
pub const SC_PREAGG: u32 = 1 << 2;
pub const SC_PAR: u32 = 1 << 3;
pub const SC_PIN: u32 = 1 << 4;
pub const SC_DICT: u32 = 1 << 5;

/// `SIFT_COLT_*` and `SIFT_COLTAG_*` from `src/col/api/leaf.h`.
pub use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_TEXT, SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER, SIFT_COLTAG_STRING,
};

/// Returns the JSON tag for a leaf's logical column type (`scan.c:type_of_leaf_value`).
#[inline]
pub const fn leaf_json_tag(col_type: u8) -> u8 {
    if col_type == SIFT_COLT_BOOL {
        SIFT_COLTAG_BOOLEAN
    } else if col_type == SIFT_COLT_TEXT {
        SIFT_COLTAG_STRING
    } else {
        SIFT_COLTAG_NUMBER
    }
}

/// Computes the dictionary-domain capability of argvec slot `v` (`scan.c:vec_dict_cap`).
#[inline]
pub const fn vec_dict_cap(has_ext: bool, v: i32, fvec: i32, naggs: i32, agg_kind: u32) -> u8 {
    if has_ext {
        return AGG_DCAP_BLOCK;
    }
    if v >= fvec {
        return AGG_DCAP_FILTER;
    }
    if v < naggs {
        if agg_kind == SAGG_COUNT_DISTINCT {
            AGG_DCAP_DIST
        } else if agg_kind == SAGG_COUNT {
            AGG_DCAP_COUNT
        } else {
            AGG_DCAP_BLOCK
        }
    } else if v < 2 * naggs {
        AGG_DCAP_BLOCK
    } else {
        AGG_DCAP_DIST
    }
}

#[derive(Debug)]
pub struct AggScanShortcutsArgs {
    pub has_bq: bool,
    pub has_ext: bool,
    pub star_ok: bool,
    pub part_whole: bool,
    pub tid_range: bool,
    pub has_cpu_rows: bool,
    pub nkeys: i32,
    pub chunked: bool,
    pub can_part_dict: bool,
}
/// Computes the enabled `SC_*` shortcut bitmask for an `AggScan` (`scan.c:agg_scan_shortcuts`).
pub const fn agg_scan_shortcuts(
    has_emit: bool,
    has_gate: bool,
    has_scope_member: bool,
    has_pipe: bool,
    has_rows: bool,
    has_group: bool,
    AggScanShortcutsArgs {
        has_bq,
        has_ext,
        star_ok,
        part_whole,
        tid_range,
        has_cpu_rows,
        nkeys,
        chunked,
        can_part_dict,
    }: AggScanShortcutsArgs,
) -> u32 {
    let direct = !has_emit && !has_gate && !has_scope_member;
    let cube_direct = !has_emit && !has_gate;
    let solo = direct && !chunked && !tid_range && !has_cpu_rows;
    let plain = !has_emit && !has_pipe && !has_rows;
    let star_preagg = !has_emit && !has_rows && has_ext && star_ok;
    let mut sc = 0u32;
    if plain && nkeys == 0 && part_whole {
        sc |= SC_STAT;
    }
    if cube_direct && (plain || star_preagg) && !chunked && has_group {
        sc |= SC_CUBES;
    }
    if (sc & SC_CUBES) != 0 && !tid_range {
        sc |= SC_PREAGG;
    }
    if solo && !has_pipe && (has_group != has_rows) {
        sc |= SC_PAR;
    }
    if solo && !has_rows && has_group && !has_bq {
        sc |= SC_PIN;
    }
    if can_part_dict {
        sc |= SC_DICT;
    }
    sc
}

/// Extracts `n` bits from `live` starting at `off` (word-aligned) into `dst` and
/// zeroes any tail/trailing words (`scan.c:sift_f2_agg_vet_slice`).
#[inline]
pub fn copy_vet_slice_mask(live: &[u64], off: usize, n: usize, dst: &mut [u64]) {
    dst.fill(0);
    if n == 0 {
        return;
    }
    let words = n.div_ceil(64).min(dst.len());
    let start_word = off >> 6;
    for (w, slot) in dst.iter_mut().take(words).enumerate() {
        *slot = live.get(start_word + w).copied().unwrap_or(0);
    }
    let rem = n & 63;
    if rem != 0 && words > 0 {
        dst[words - 1] &= (1u64 << rem) - 1;
    }
}

/// Computes `sort_plan.c` residual read-row estimate and checks whether it fits within
/// `max_rows` (`SORT_RESIDUAL_MAX_ROWS`).
#[inline]
pub fn sort_plan_residual_read_rows(
    limit: i32,
    rel_rows: f64,
    has_residual: bool,
    residual_sel: f64,
    sel_min: f64,
    max_rows: f64,
) -> (f64, bool) {
    let base = if limit < 0 {
        rel_rows
    } else {
        f64::from(limit)
    };
    if !has_residual {
        return (base, true);
    }
    let read_rows = base / residual_sel.max(sel_min);
    (read_rows, read_rows <= max_rows)
}

#[derive(Debug)]
pub struct SortPlanPathCostsArgs {
    pub is_table: bool,
    pub is_ios: bool,
    pub base_rows: f64,
    pub read_rows: f64,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub table_fetch_cost_per_row: f64,
    pub index_fetched_pages: f64,
    pub allvisfrac: f64,
    pub spc_random: f64,
}
/// Computes `(startup_cost, total_cost)` for a projection sort path (`sort_plan.c:add_sort_path`).
#[inline]
pub fn sort_plan_path_costs(
    SortPlanPathCostsArgs {
        is_table,
        is_ios,
        base_rows,
        read_rows,
        cpu_operator_cost,
        cpu_tuple_cost,
        table_fetch_cost_per_row,
        index_fetched_pages,
        allvisfrac,
        spc_random,
    }: SortPlanPathCostsArgs,
) -> (f64, f64) {
    let startup_cost = 100.0 * cpu_operator_cost + base_rows * cpu_tuple_cost;
    let fetch_cost = if is_table {
        if is_ios {
            0.0
        } else {
            read_rows * table_fetch_cost_per_row
        }
    } else {
        let frac = if is_ios { 1.0 - allvisfrac } else { 1.0 };
        if frac <= 0.0 || read_rows <= 0.0 {
            0.0
        } else {
            index_fetched_pages * frac * spc_random
        }
    };
    let total_cost = startup_cost + read_rows * cpu_tuple_cost + fetch_cost;
    (startup_cost, total_cost)
}

/// Maps a heap attribute number to its store attribute number (`sort_plan.c:store_att`).
#[inline]
pub fn sort_plan_store_att(is_table: bool, store_natts: i32, indexkeys: &[i32], attno: i16) -> i32 {
    let want = i32::from(attno);
    if is_table {
        return if want <= store_natts { want } else { 0 };
    }
    for (i, &k) in indexkeys.iter().enumerate() {
        if k == want {
            return (i + 1) as i32;
        }
    }
    0
}
