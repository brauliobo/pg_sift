//! Pure-Rust two-level aggregate planning, costing, label formatting, and spine classification
//! (`src/agg/two/{plan,label,spine}.c`).

use sift_abi::agg::{
    SAGG_ARG_MAX, SAGG_ARG_MIN, SAGG_C_BOOL, SAGG_C_I32, SAGG_C_I64, SAGG_COUNT,
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
};
use sift_abi::pg::{INT2OID, INT4OID, INT8OID, NUMERICOID};

pub const ARM_READ_STORED: u32 = 2;

/// `TwoDimKind` discriminants matching `src/agg/two/ffi.h`.
pub const DIM_KIND_INNER: i32 = 0;
pub const DIM_KIND_SPINE_LEFT: i32 = 1;
pub const DIM_KIND_LEFT: i32 = 2;
pub const DIM_KIND_SEMI: i32 = 3;
pub const DIM_KIND_ANTI: i32 = 4;

/// PG-version-independent join type tags passed from `src/agg/two/spine.c`.
pub const JOIN_TAG_INNER: u8 = 0;
pub const JOIN_TAG_LEFT: u8 = 1;
pub const JOIN_TAG_RIGHT: u8 = 2;
pub const JOIN_TAG_SEMI: u8 = 3;
pub const JOIN_TAG_RIGHT_SEMI: u8 = 4;
pub const JOIN_TAG_ANTI: u8 = 5;
pub const JOIN_TAG_RIGHT_ANTI: u8 = 6;

/// `CellRead` discriminants matching `src/agg/two/label.c`.
pub const CELL_READ_ROW: u8 = 0;
pub const CELL_READ_KEY: u8 = 1;
pub const CELL_READ_INNER: u8 = 2;
pub const CELL_READ_EXPR: u8 = 3;

/// Per-arm cell observation passed to [`reduce_cell_read`].
pub const ARM_CELL_NULL_CONST: u8 = 0;
pub const ARM_CELL_MISSING: u8 = 1;
pub const ARM_CELL_AGGREF: u8 = 2;
pub const ARM_CELL_ROW_ID: u8 = 3;
pub const ARM_CELL_GROUPED: u8 = 4;

/// `sift_two_plan_sort` disposition codes.
pub const SORT_KEEP_GROUP: u8 = 0;
pub const SORT_USE_QUERY: u8 = 1;
pub const SORT_CLEAR: u8 = 2;

/// `add_arm` query-shape rejection codes (`0` = OK).
pub const ARM_SHAPE_OK: u8 = 0;
pub const ARM_SHAPE_NOT_AGG: u8 = 1;
pub const ARM_SHAPE_OFFSET_FENCE: u8 = 2;
pub const ARM_SHAPE_UNORDERED_LIMIT: u8 = 3;

/// `compile_agg` post-input action codes.
pub const AGG_ACT_REJECT: u8 = 0;
pub const AGG_ACT_NATIVE: u8 = 1;
pub const AGG_ACT_GEN: u8 = 2;
pub const AGG_ACT_NATIVE_FUSE_DIST: u8 = 3;

/// Per-arm cost inputs collected in `build_two_path` (`src/agg/two/plan.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoArmCostEntry {
    pub path_rows: f64,
    pub rel_rows: f64,
    pub arm_cost: f64,
    pub arm_fold: f64,
    pub raw_arm_cost: f64,
    pub raw_arm_fold: f64,
    pub sum_read: f64,
    pub read: u32,
    pub sum_oid: u32,
}

/// Per-dim cost inputs collected in `build_two_path` (`src/agg/two/plan.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoDimCostEntry {
    pub total_cost: f64,
    pub rows: f64,
    pub npairs: i32,
    pub _pad: i32,
}

/// Fold-cost inputs (`fold_cost` in `src/agg/two/plan.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoFoldCostInput {
    pub join_startup: f64,
    pub join_per_tuple: f64,
    pub test_startup: f64,
    pub test_per_tuple: f64,
    pub has_having: bool,
    pub having_sel: f64,
    pub cells: f64,
    pub groups: f64,
    pub spill_cost: f64,
}

/// Intermediate summary produced by [`accumulate_two_arm_costs`] before checking `worth_stored`
/// and `sift_two_gen_fits`.
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoArmCostSummary {
    pub cells: f64,
    pub fold_cells: f64,
    pub raw_fold_cells: f64,
    pub pg_cells: f64,
    pub startup: f64,
    pub raw_startup: f64,
    pub richest: f64,
    pub raw_richest: f64,
    pub richest_rows: f64,
    pub raw_richest_rows: f64,
    pub dup_summary_read: f64,
}

/// Final two-level path cost breakdown.
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoPathCostFinal {
    pub startup: f64,
    pub total: f64,
    pub cells: f64,
    pub fold_cells: f64,
    pub groups_est: u32,
}

#[derive(Debug)]
pub struct CheckArmQueryShapeArgs {
    pub has_group_clause: bool,
    pub has_aggs: bool,
    pub has_grouping_sets: bool,
    pub has_distinct: bool,
    pub has_window_funcs: bool,
    pub has_target_srfs: bool,
    pub has_set_ops: bool,
    pub has_limit_count: bool,
    pub has_offset_zero_fence: bool,
    pub has_sort_clause: bool,
}
/// Checks whether a subquery arm's shape is eligible for two-level planning (`add_arm`).
#[inline]
#[must_use]
pub const fn check_arm_query_shape(
    CheckArmQueryShapeArgs {
        has_group_clause,
        has_aggs,
        has_grouping_sets,
        has_distinct,
        has_window_funcs,
        has_target_srfs,
        has_set_ops,
        has_limit_count,
        has_offset_zero_fence,
        has_sort_clause,
    }: CheckArmQueryShapeArgs,
) -> u8 {
    if (!has_group_clause && !has_aggs)
        || has_grouping_sets
        || has_distinct
        || has_window_funcs
        || has_target_srfs
        || has_set_ops
    {
        return ARM_SHAPE_NOT_AGG;
    }
    if !has_limit_count && has_offset_zero_fence {
        return ARM_SHAPE_OFFSET_FENCE;
    }
    if has_limit_count && !has_sort_clause {
        return ARM_SHAPE_UNORDERED_LIMIT;
    }
    ARM_SHAPE_OK
}

/// Builds a grouping-set bitmask from key indices (`compile_sets` in `src/agg/two/plan.c`).
/// Returns `None` if any index is `< 0` or `>= 32`.
#[must_use]
pub fn build_grouping_set_mask(key_indices: &[i32]) -> Option<u32> {
    let mut mask = 0u32;
    for &k in key_indices {
        if !(0..32).contains(&k) {
            return None;
        }
        mask |= 1u32 << (k as u32);
    }
    Some(mask)
}

#[derive(Debug)]
pub struct IsNumericGenAggArgs<'a0> {
    pub in_pg_catalog: bool,
    pub name: &'a0 [u8],
    pub has_order: bool,
    pub is_normal_kind: bool,
    pub is_variadic: bool,
    pub nargs: i32,
    pub arg_is_row: bool,
    pub has_distinct: bool,
}
/// Checks `numeric_gen_agg` (`src/agg/two/plan.c`).
#[must_use]
pub fn is_numeric_gen_agg(
    IsNumericGenAggArgs {
        in_pg_catalog,
        name,
        has_order,
        is_normal_kind,
        is_variadic,
        nargs,
        arg_is_row,
        has_distinct,
    }: IsNumericGenAggArgs<'_>,
) -> bool {
    if !in_pg_catalog
        || name.is_empty()
        || has_order
        || !is_normal_kind
        || is_variadic
        || nargs != 1
        || arg_is_row
    {
        return false;
    }
    if matches!(
        name,
        b"stddev" | b"stddev_samp" | b"stddev_pop" | b"variance" | b"var_samp" | b"var_pop"
    ) {
        return true;
    }
    has_distinct && matches!(name, b"min" | b"max")
}

/// Checks whether an outer aggregate kind from `sift_agg_agg_kind` passes the initial shape gate.
#[inline]
#[must_use]
pub const fn two_agg_kind_shape_ok(kind: u32, nargs: i32, arg_is_row: bool) -> bool {
    if kind == SAGG_ARG_MAX || kind == SAGG_ARG_MIN {
        return false;
    }
    kind == SAGG_COUNT_STAR || (nargs == 1 && !arg_is_row)
}

/// Classifies the final action for an outer aggregate with an argument (`compile_agg`).
#[inline]
#[must_use]
pub const fn classify_two_agg_arg(
    is_gen: bool,
    kind: u32,
    arg_typid: u32,
    kind_takes: bool,
    order_ok: bool,
    type_native: bool,
) -> u8 {
    if is_gen {
        return if matches!(arg_typid, NUMERICOID | INT2OID | INT4OID | INT8OID) {
            AGG_ACT_GEN
        } else {
            AGG_ACT_REJECT
        };
    }
    if !kind_takes || !order_ok {
        return AGG_ACT_REJECT;
    }
    if !type_native {
        if arg_typid != NUMERICOID {
            return AGG_ACT_REJECT;
        }
        if kind != SAGG_COUNT && kind != SAGG_COUNT_DISTINCT {
            return AGG_ACT_GEN;
        }
    }
    if kind == SAGG_COUNT_DISTINCT {
        AGG_ACT_NATIVE_FUSE_DIST
    } else {
        AGG_ACT_NATIVE
    }
}

/// Accumulates per-arm costs and deduplicates stored summary read costs (`build_two_path`).
#[must_use]
pub fn accumulate_two_arm_costs(arms: &[TwoArmCostEntry]) -> TwoArmCostSummary {
    let mut s = TwoArmCostSummary::default();
    let mut seen_summaries = [0u32; 32];
    let mut nseen = 0usize;

    for a in arms {
        s.cells += a.path_rows;
        s.pg_cells += a.rel_rows;
        if a.read == ARM_READ_STORED && a.sum_oid != 0 && a.sum_read > 0.0 {
            if seen_summaries[..nseen].contains(&a.sum_oid) {
                s.dup_summary_read += a.sum_read;
            } else if nseen < seen_summaries.len() {
                seen_summaries[nseen] = a.sum_oid;
                nseen += 1;
            }
        }
        s.startup += a.arm_cost;
        if a.arm_cost > s.richest {
            s.richest = a.arm_cost;
            s.richest_rows = a.arm_fold;
        }
        s.raw_startup += a.raw_arm_cost;
        if a.raw_arm_cost > s.raw_richest {
            s.raw_richest = a.raw_arm_cost;
            s.raw_richest_rows = a.raw_arm_fold;
        }
        s.fold_cells += a.arm_fold;
        s.raw_fold_cells += a.raw_arm_fold;
    }
    s
}

/// Computes `fold_cost` (`src/agg/two/plan.c`): post-join/HAVING evaluation + group spill cost.
#[must_use]
pub fn compute_fold_cost(inp: &TwoFoldCostInput) -> f64 {
    let denom = if !inp.has_having {
        1.0
    } else {
        inp.having_sel.max(1.0 / inp.cells.max(1.0))
    };
    let groups = (inp.groups / denom).min(inp.cells.max(1.0));
    inp.join_startup
        + inp.test_startup
        + inp.cells * inp.join_per_tuple
        + groups * inp.test_per_tuple
        + inp.spill_cost
}

#[derive(Debug)]
pub struct CombineArmAndDimCostsArgs<'a0, 'a1> {
    pub sum: &'a0 TwoArmCostSummary,
    pub use_stored: bool,
    pub arms_stream: bool,
    pub shared_savings: f64,
    pub dim_cache_cost: f64,
    pub dims: &'a1 [TwoDimCostEntry],
    pub input_rows: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
}
/// Computes the startup cost prior to `sift_two_gen_fits` and outer-dim row scaling.
/// Returns `(startup_before_fold, scaled_cells, scaled_fold_cells)`.
#[must_use]
pub fn combine_arm_and_dim_costs(
    CombineArmAndDimCostsArgs {
        sum,
        use_stored,
        arms_stream,
        shared_savings,
        dim_cache_cost,
        dims,
        input_rows,
        cpu_tuple_cost,
        cpu_operator_cost,
    }: CombineArmAndDimCostsArgs<'_, '_>,
) -> (f64, f64, f64) {
    let (base_startup, richest, richest_rows, mut fold_cells, dup_read) = if use_stored {
        (
            sum.startup,
            sum.richest,
            sum.richest_rows,
            sum.fold_cells,
            sum.dup_summary_read,
        )
    } else {
        (
            sum.raw_startup,
            sum.raw_richest,
            sum.raw_richest_rows,
            sum.raw_fold_cells,
            0.0,
        )
    };
    let mut startup = if arms_stream {
        richest + (fold_cells - richest_rows).max(0.0) * cpu_tuple_cost
    } else {
        (base_startup - dup_read - shared_savings).max(0.0)
    } + dim_cache_cost;

    for d in dims {
        startup += d.total_cost + (d.rows + fold_cells) * cpu_operator_cost * (d.npairs as f64);
    }
    let mut cells = sum.cells;
    if !dims.is_empty() {
        let denom = sum.pg_cells.max(1.0);
        cells = input_rows * cells / denom;
        fold_cells = input_rows * fold_cells / denom;
    }
    (startup, cells, fold_cells)
}

#[derive(Debug)]
pub struct FinalizeTwoPathCostArgs {
    pub startup_before_fold: f64,
    pub cells: f64,
    pub fold_cells: f64,
    pub fold_extra_cost: f64,
    pub nkeys: i32,
    pub naggs: i32,
    pub sorted: bool,
    pub groups: f64,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
}
/// Finalizes startup, total cost, and `groups_est` for `build_two_path`.
#[must_use]
pub fn finalize_two_path_cost(
    FinalizeTwoPathCostArgs {
        startup_before_fold,
        cells,
        fold_cells,
        fold_extra_cost,
        nkeys,
        naggs,
        sorted,
        groups,
        cpu_operator_cost,
        cpu_tuple_cost,
    }: FinalizeTwoPathCostArgs,
) -> TwoPathCostFinal {
    let mut startup = startup_before_fold
        + fold_cells * cpu_operator_cost * ((nkeys + naggs) as f64)
        + fold_extra_cost;
    if sorted && groups > 1.0 {
        startup += 2.0 * cpu_operator_cost * groups * groups.log2();
    }
    let groups_est = groups.clamp(0.0, i32::MAX as f64) as u32;
    TwoPathCostFinal {
        startup,
        total: startup + groups * cpu_tuple_cost,
        cells,
        fold_cells,
        groups_est,
    }
}

/// Reduces per-arm cell classifications into a single `CellRead` (`cell_read` in `label.c`).
#[must_use]
pub fn reduce_cell_read(arms: &[u8]) -> u8 {
    let mut r = CELL_READ_ROW;
    let mut any = false;
    for &st in arms {
        match st {
            ARM_CELL_NULL_CONST => continue,
            ARM_CELL_MISSING => return CELL_READ_EXPR,
            ARM_CELL_AGGREF => return CELL_READ_INNER,
            ARM_CELL_ROW_ID => {
                any = true;
            }
            ARM_CELL_GROUPED => {
                any = true;
                r = CELL_READ_KEY;
            }
            _ => {
                any = true;
                r = CELL_READ_EXPR;
            }
        }
    }
    if any { r } else { CELL_READ_KEY }
}

/// Formats the EXPLAIN label of an outer aggregate (`agg_label` in `src/agg/two/label.c`).
#[must_use]
pub fn format_agg_label(
    is_aggref: bool,
    aggstar: bool,
    has_distinct: bool,
    cell_read: u8,
    is_int8: bool,
    fn_name: Option<&str>,
) -> String {
    if !is_aggref {
        return "grouping()".to_owned();
    }
    if aggstar {
        return "count(*)".to_owned();
    }
    let Some(name) = fn_name else {
        return "(aggregate)".to_owned();
    };
    if name == "count" && !has_distinct && cell_read == CELL_READ_ROW {
        return "count(*)".to_owned();
    }
    if name == "count" && has_distinct && (cell_read == CELL_READ_ROW || cell_read == CELL_READ_KEY)
    {
        return if cell_read == CELL_READ_ROW {
            "count(DISTINCT row)".to_owned()
        } else {
            "count(DISTINCT key)".to_owned()
        };
    }
    let read_str = match cell_read {
        CELL_READ_INNER => "inner",
        CELL_READ_EXPR => "expression",
        CELL_READ_ROW => "row",
        _ => "key",
    };
    let dist_str = if has_distinct { "DISTINCT " } else { "" };
    let int8_str = if name == "sum" && is_int8 {
        " int8"
    } else {
        ""
    };
    format!("{name}({dist_str}{read_str}{int8_str})")
}

/// Decides how `sift_two_plan_sort` updates `t->sort` / `t->sorted`.
#[inline]
#[must_use]
pub const fn plan_sort_decision(
    has_grouping_sets: bool,
    has_sort_clause: bool,
    all_matched: bool,
    nkeys: i32,
    has_distinct: bool,
    has_window: bool,
) -> u8 {
    if has_grouping_sets || !has_sort_clause {
        return SORT_KEEP_GROUP;
    }
    if all_matched && nkeys > 0 {
        SORT_USE_QUERY
    } else if !has_distinct && !has_window {
        SORT_CLEAR
    } else {
        SORT_KEEP_GROUP
    }
}

/// Checks whether a `SiftAggClass` is eligible for `sift_two_dist_fuse_key`.
#[inline]
#[must_use]
pub const fn dist_fuse_class_ok(cls: u32) -> bool {
    matches!(cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_BOOL)
}

/// Classifies one join step in `decompose_join` (`src/agg/two/spine.c`).
/// Returns `TwoDimKind` (`0..=4`) or `-1` if unsupported.
#[inline]
#[must_use]
pub const fn classify_join_dim_kind(
    join_tag: u8,
    in_outer: bool,
    in_inner: bool,
    is_unique_dim: bool,
    is_direct_arms: bool,
) -> i32 {
    if in_outer == in_inner {
        return -1;
    }
    match join_tag {
        JOIN_TAG_INNER => {
            if is_unique_dim {
                DIM_KIND_SEMI
            } else {
                DIM_KIND_INNER
            }
        }
        JOIN_TAG_LEFT if in_outer => DIM_KIND_LEFT,
        JOIN_TAG_RIGHT if in_inner => DIM_KIND_LEFT,
        JOIN_TAG_LEFT if in_inner && is_direct_arms => DIM_KIND_SPINE_LEFT,
        JOIN_TAG_RIGHT if in_outer && is_direct_arms => DIM_KIND_SPINE_LEFT,
        JOIN_TAG_SEMI if in_outer => DIM_KIND_SEMI,
        JOIN_TAG_RIGHT_SEMI if in_inner => DIM_KIND_SEMI,
        JOIN_TAG_ANTI if in_outer => DIM_KIND_ANTI,
        JOIN_TAG_RIGHT_ANTI if in_inner => DIM_KIND_ANTI,
        _ => -1,
    }
}

/// Resolves `vars_side` (`src/agg/two/spine.c`) from per-Var side tags (`-2` = invalid/unknown,
/// `0` = arms/earlier, `> 0` = dim side). Returns `-1` if mixed or invalid, `0` if empty.
#[must_use]
pub fn resolve_vars_side(var_sides: &[i32]) -> i32 {
    let mut side = -1;
    for &s in var_sides {
        if s == -2 || (side >= 0 && s != side) {
            return -1;
        }
        side = s;
    }
    if side < 0 { 0 } else { side }
}

/// Checks whether every Var in a join qual belongs to arms or dims `<= dim_idx` (`in_step_rels`).
#[must_use]
pub fn vars_in_step_rels(var_sides: &[i32], dim_idx: i32) -> bool {
    var_sides
        .iter()
        .all(|&s| s >= 0 && (s == 0 || s - 1 <= dim_idx))
}

/// Checks dimension attribute-count and hash-budget limits (`try_join_path` in `spine.c`).
#[must_use]
pub fn join_dims_within_budget(
    rows: &[f64],
    widths: &[i32],
    nattrs: &[i32],
    hash_budget: f64,
) -> bool {
    let mut attrs = 0i64;
    let mut total_bytes = 0.0f64;
    for ((&r, &w), &na) in rows.iter().zip(widths.iter()).zip(nattrs.iter()) {
        attrs += i64::from(na);
        total_bytes += r * f64::from(w + 64);
        if attrs > i64::from(i16::MAX) || total_bytes > hash_budget {
            return false;
        }
    }
    true
}
