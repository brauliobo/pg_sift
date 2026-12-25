//! Safe EXPLAIN formatting and structured property planner moved out of
//! `src/agg/explain.c`.
//!
//! Produces a flat stream of [`ExplainOp`] records so the thin PostgreSQL shell
//! replays them against `ExplainState` without callbacks crossing FFI.
//!
//! 100% `#![forbid(unsafe_code)]`.

mod sections;

use core::fmt::Write as _;

pub const VET_NWHY: usize = 6;
pub const AMEM_COUNT: usize = 6;
pub const CACHE_CLS_COUNT: usize = 4;

pub(crate) const VET_WHY_NAMES: [&str; VET_NWHY] = [
    "",
    "not_all_visible_vm",
    "unsettled_inserts",
    "vm_fence_failed",
    "l0_slab",
    "col_delta",
];

/// One PostgreSQL `ExplainState` emission operation.
#[derive(Clone, Debug, PartialEq)]
pub enum ExplainOp {
    OpenGroup {
        label: String,
        labeled: bool,
    },
    CloseGroup {
        label: String,
        labeled: bool,
    },
    PropText {
        prop: String,
        val: String,
    },
    PropInt {
        prop: String,
        unit: Option<String>,
        val: i64,
    },
    PropUInt {
        prop: String,
        unit: Option<String>,
        val: u64,
    },
    PropFloat {
        prop: String,
        unit: Option<String>,
        val: f64,
        ndigits: i32,
    },
}

/// Safe owned snapshot of `SiftAggExplainStats` plus resolved relation names.
#[derive(Clone, Debug, Default)]
pub struct ExplainStats<'a> {
    pub parts_scanned: u64,
    pub parts_pruned_key: u64,
    pub parts_pruned_time: u64,
    pub l0_slabs_read: u64,

    pub cov_direct: u64,
    pub cov_parts: u64,
    pub cov_granules: u64,
    pub cov_residual: u64,
    pub cov_updates: u64,
    pub cov_ignored: u64,
    pub cov_deletes: u64,
    pub cov_inserts: u64,
    pub cov_peak: u64,
    pub cov_reason: &'a str,

    pub global_rollups_used: u64,
    pub unmerged_delta_parts: u64,

    pub grans_scanned: u64,
    pub grans_pruned_zone: u64,
    pub grans_pruned_bloom: u64,
    pub grans_pruned_skip: u64,
    pub grans_pruned_search: u64,
    pub grans_pruned_dict: u64,
    pub grans_pruned_tid: u64,
    pub grans_pruned_router: u64,
    pub grans_preagg: u64,
    pub grans_preagg_delta: u64,
    pub grans_preagg_super: u64,
    pub grans_preagg_net: u64,
    pub grans_except_read: u64,
    pub grans_reread: u64,
    pub src_filters: u64,
    pub point_rows: u64,

    pub bytes_compressed: u64,
    pub bytes_decoded: u64,

    pub cache_hits: [u64; CACHE_CLS_COUNT],
    pub cache_misses: [u64; CACHE_CLS_COUNT],

    pub has_planned_preagg: bool,
    pub has_actual_preagg: bool,
    pub planned_preagg_name: Option<&'a str>,
    pub actual_preagg_name: Option<&'a str>,
    pub actual_preagg_cube: i16,
    pub actual_preagg_cube_set: bool,

    pub cfilt_grans_total: u64,
    pub cfilt_grans_hit: u64,
    pub cfilt_dict: u64,
    pub cfilt_rle: u64,
    pub cfilt_forbit: u64,
    pub cfilt_delta: u64,
    pub cfilt_fsst: u64,
    pub cfilt_alp: u64,

    pub late_mat_early_exits: u64,
    pub late_mat_saved_bytes: u64,
    pub sparse_decodes: u64,
    pub adapt_reorders: u64,

    pub window_granules: u64,
    pub window_parts: u64,
    pub window_batches: u64,
    pub grans_threaded: u64,
    pub grans_replayed: u64,
    pub aio_batches: u64,
    pub aio_blocks: u64,

    pub sip_probes: u64,
    pub sip_passed: u64,
    pub sip_grans_pruned: u64,
    pub sip_bytes: u64,

    pub bm25_hits: u64,
    pub hybrid_col_grans: u64,

    pub peak_mem_bytes: u64,
    pub budget_mem_bytes: u64,
    pub spill_count: u64,
    pub spill_bytes: u64,
    pub spill_partitions: u64,
    pub mem_comp_peak: [u64; AMEM_COUNT],

    pub scope_l2_hits: u64,
    pub scope_topk_ring_rows: u64,
    pub scope_topk_spill_rows: u64,
    pub heap_vet_rows: u64,
    pub log_vet_rows: u64,
    pub heap_vet_blocks: u64,
    pub heap_rows_dead: u64,
    pub heap_vet_why: [u64; VET_NWHY],

    pub group_mode: Option<&'a str>,
    pub par_strategy: Option<&'a str>,
    pub par_morsels_stolen: u64,
    pub par_radix_parts: u64,
    pub par_partial_recs: u64,
    pub par_partial_bytes: u64,
    pub par_ran: bool,
    pub par_escalated: bool,
    pub fallback_reason: Option<&'a str>,

    pub dict_shared_hits: i64,
    pub dict_shared_misses: i64,
    pub dict_mat_elems: u64,
    pub xtest_elems_tested: u64,
    pub dim_probes: u64,
}

/// EXPLAIN rendering flags matching `ExplainState`.
#[derive(Copy, Clone, Debug, Default)]
pub struct ExplainFlags {
    pub is_text: bool,
    pub verbose: bool,
    pub sift_wanted: bool,
}

/// Maps `SiftAggJoinMode` to its EXPLAIN tag suffix (`join_tag`).
#[inline]
pub const fn explain_join_tag(mode: u32) -> &'static str {
    match mode {
        2 | 12 => " (left)",
        3 | 8 => " (semi)",
        4 | 9 => " (anti)",
        6 | 10 => " (preserved)",
        7 => " (full)",
        11 => " (unmatched)",
        _ => "",
    }
}

/// Maps `SiftAggParStrategy` to its human-readable EXPLAIN label.
#[inline]
pub const fn explain_parallel_strategy(strategy: i32) -> Option<&'static str> {
    match strategy {
        0 => Some("Serial execution"),
        1 => Some("Partial aggregation and merge"),
        2 => Some("Repartition groups by hash"),
        3 => Some("Repartition distinct values by hash"),
        4 => Some("Local Top-N and merge"),
        _ => None,
    }
}

/// Formats byte counts identically to `size_text` in `src/agg/explain.c`.
pub fn format_size_text(bytes: i64) -> String {
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", (bytes as f64) / (1024.0 * 1024.0))
    } else {
        format!("{:.0} kB", (bytes as f64) / 1024.0)
    }
}

/// Computes percentage `100.0 * part / whole` (or `0.0` if `whole == 0`).
#[inline]
pub fn pct_of(part: u64, whole: u64) -> f64 {
    if whole != 0 {
        100.0 * (part as f64) / (whole as f64)
    } else {
        0.0
    }
}

/// Formats `Grouping Sets` text string `(a, b), (a), ()`.
pub fn format_grouping_sets_text(keys: &[&str], set_masks: &[u32]) -> String {
    let mut out = String::new();
    for (i, &mask) in set_masks.iter().enumerate() {
        out.push_str(if i > 0 { ", (" } else { "(" });
        let mut first = true;
        for (k, &key) in keys.iter().enumerate() {
            if k < 32 && (mask & (1u32 << k)) != 0 {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                out.push_str(key);
            }
        }
        out.push(')');
    }
    out
}

/// Formats a Top-N sort key label with optional `COLLATE`, `DESC`, and `NULLS FIRST/LAST`.
pub fn format_topn_key_label(
    quoted_name: &str,
    collation_name: Option<&str>,
    desc: bool,
    nulls_first: bool,
) -> String {
    let mut out = String::from(quoted_name);
    if let Some(coll) = collation_name {
        out.push_str(" COLLATE ");
        out.push_str(coll);
    }
    if desc {
        out.push_str(" DESC");
    }
    if desc != nulls_first {
        out.push_str(if nulls_first {
            " NULLS FIRST"
        } else {
            " NULLS LAST"
        });
    }
    out
}

/// Formats heap-check details into text (`explain_vet` text branch).
pub fn format_vet_text(blocks: u64, dead: u64, why: &[u64; VET_NWHY]) -> String {
    let mut out = format!("{blocks} heap blocks, {dead} dead");
    let mut sep = "; ";
    for i in 1..VET_NWHY {
        if why[i] > 0 {
            let _ = write!(out, "{sep}{}={}", VET_WHY_NAMES[i], why[i]);
            sep = ", ";
        }
    }
    out
}

pub(crate) fn emit_vet_structured(
    ops: &mut Vec<ExplainOp>,
    blocks: u64,
    dead: u64,
    why: &[u64; VET_NWHY],
) {
    ops.push(ExplainOp::PropUInt {
        prop: "Heap Blocks Checked".to_owned(),
        unit: None,
        val: blocks,
    });
    ops.push(ExplainOp::PropUInt {
        prop: "Heap Rows Dead".to_owned(),
        unit: None,
        val: dead,
    });
    for i in 1..VET_NWHY {
        ops.push(ExplainOp::PropUInt {
            prop: format!("Heap Rows Checked For {}", VET_WHY_NAMES[i]),
            unit: None,
            val: why[i],
        });
    }
}

/// Emits heap-check EXPLAIN ops (`sift_agg_explain_heap_checks`).
pub fn build_heap_checks_ops(
    is_text: bool,
    blocks: u64,
    dead: u64,
    why: &[u64; VET_NWHY],
) -> Vec<ExplainOp> {
    let mut ops = Vec::with_capacity(if is_text { 1 } else { 7 });
    if is_text {
        ops.push(ExplainOp::PropText {
            prop: "Heap Checks".to_owned(),
            val: format_vet_text(blocks, dead, why),
        });
    } else {
        emit_vet_structured(&mut ops, blocks, dead, why);
    }
    ops
}

/// Emits `Lookup Work` EXPLAIN ops (`explain_lookup_reads`).
#[allow(clippy::too_many_arguments)]
pub fn build_lookup_reads_ops(
    is_text: bool,
    verbose: bool,
    read: i64,
    loaded: i64,
    index_scans: i64,
    rows_shared: i64,
    first_rows: i64,
    probes: i64,
) -> Vec<ExplainOp> {
    let mut ops = Vec::with_capacity(if is_text { 1 } else { 6 });
    let items: [(&str, &str, i64, bool, bool); 6] = [
        ("Lookup Rows Read", "rows read", read, true, false),
        ("Lookup Rows Loaded", "rows loaded", loaded, true, false),
        (
            "Lookup Index Scans",
            "index scans",
            index_scans,
            false,
            true,
        ),
        (
            "Lookup Rows Shared",
            "rows shared",
            rows_shared,
            false,
            true,
        ),
        (
            "First Row Lookup Tables",
            "first row tables",
            first_rows,
            false,
            true,
        ),
        (
            "Child Direct Probes",
            "child direct probes",
            probes,
            false,
            true,
        ),
    ];
    if is_text {
        let mut buf = String::new();
        for &(_, words, v, keep, _) in &items {
            if v != 0 || keep || verbose {
                if !buf.is_empty() {
                    buf.push_str(", ");
                }
                let _ = write!(buf, "{v} {words}");
            }
        }
        if !buf.is_empty() {
            ops.push(ExplainOp::PropText {
                prop: "Lookup Work".to_owned(),
                val: buf,
            });
        }
    } else {
        for &(prop, _, v, _, opt) in &items {
            if !opt || v != 0 {
                ops.push(ExplainOp::PropInt {
                    prop: prop.to_owned(),
                    unit: None,
                    val: v,
                });
            }
        }
    }
    ops
}

/// Formats `Distinct Row Key` comma-separated column list (`sift_agg_explain_rows_counted`).
pub fn format_rows_counted(names: &[&str]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    Some(names.join(", "))
}

/// Formats `Search Condition` OR/AND expression (`search_desc`).
pub fn format_search_desc(index: &str, arms: &[Vec<&str>]) -> String {
    let nested = arms.len() > 1;
    let mut out = String::new();
    for arm in arms {
        let paren = nested && arm.len() > 1;
        if !out.is_empty() {
            out.push_str(" OR ");
        }
        if paren {
            out.push('(');
        }
        for (i, q) in arm.iter().enumerate() {
            if i > 0 {
                out.push_str(" AND ");
            }
            let _ = write!(out, "{index} @@> {q}");
        }
        if paren {
            out.push(')');
        }
    }
    out
}

/// Builds the full `Sift` EXPLAIN command stream (`sift_agg_explain`).
pub fn build_explain_ops(
    flags: ExplainFlags,
    st: &ExplainStats<'_>,
    simd: &str,
    workers_launched: i32,
    workers_planned: i32,
) -> Vec<ExplainOp> {
    let mut ops = Vec::with_capacity(48);
    ops.push(ExplainOp::OpenGroup {
        label: "Sift".to_owned(),
        labeled: true,
    });
    sections::build_storage_and_coverage(&mut ops, flags, st);
    sections::build_granules_and_filters(&mut ops, flags, st);
    sections::build_work_and_exec(&mut ops, flags, st, simd, workers_launched, workers_planned);
    sections::build_io_mem_and_tail(&mut ops, flags, st);
    ops.push(ExplainOp::CloseGroup {
        label: "Sift".to_owned(),
        labeled: true,
    });
    ops
}
