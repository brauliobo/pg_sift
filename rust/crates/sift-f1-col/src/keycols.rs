#![forbid(unsafe_code)]

//! Auto-selection advisors for `key_columns`, `preagg` cube dimensions/measures,
//! `gorder` columns, `point_tid_columns`, and `key_cut` (`src/col/f1/keycols/*`).

use sift_col_api::{ColKind, ColSchema, ColStore, ColType};

/// Retention/addition thresholds matching `src/col/api/rel.h`.
pub const SIFT_COL_AUTO_KEEP_PCT: u32 = 50;
pub const SIFT_COL_AUTO_ADD_PCT: u32 = 40;
pub const SIFT_AUTO_CUBE_MAX_DIMS: usize = 8;
pub const SIFT_AUTO_GORDER_MAX: usize = 3;

/// Catalog/sample statistics for one leaf column (`col/f1/keycols/stats.c`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColStatsInput {
    pub leaf: usize,
    pub ndistinct: f64,
    pub correlation: f64,
    pub avg_width: i32,
    pub null_frac: f64,
    pub is_fk: bool,
    pub is_unique: bool,
    pub nrows: f64,
}

/// Complete set of automatically selected Format 1 index options.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AutoChoicePlan {
    pub key_columns: Vec<usize>,
    pub preagg_dims: Vec<usize>,
    pub preagg_measures: Vec<usize>,
    pub gorder_columns: Vec<usize>,
    pub gorder_group_col: Option<usize>,
    pub point_tid_columns: Vec<usize>,
    pub key_cut_leaf: Option<usize>,
}

/// Selects `key_columns` (FK / `*_id` / unique integer or text columns with moderate cardinality).
pub fn choose_key_columns(schema: &ColSchema, stats: &[ColStatsInput]) -> Vec<usize> {
    let mut out = Vec::new();
    for st in stats {
        let Some(def) = schema.cols.get(st.leaf) else {
            continue;
        };
        if def.kind != ColKind::Scalar || def.parent >= 0 || def.lane != 0 {
            continue;
        }
        let name_looks_key = def
            .name
            .as_deref()
            .is_some_and(|n| n == "id" || n.ends_with("_id") || n.ends_with("_key"));
        let key_type = matches!(def.store, ColStore::Int | ColStore::Str);
        if !key_type {
            continue;
        }
        if st.is_unique || st.is_fk || (name_looks_key && st.ndistinct >= 16.0) {
            out.push(st.leaf);
        }
    }
    out
}

/// Decides whether a key column should be retained (`>= 50%` unit coverage) or added (`< 40%` cube coverage).
#[inline]
pub const fn redecide_key_column(
    unit_keylist_pct: u32,
    cube_cover_pct: u32,
    currently_on: bool,
) -> bool {
    if currently_on {
        unit_keylist_pct >= SIFT_COL_AUTO_KEEP_PCT && cube_cover_pct < SIFT_COL_AUTO_KEEP_PCT
    } else {
        cube_cover_pct < SIFT_COL_AUTO_ADD_PCT
    }
}

/// Selects `preagg` cube dimensions (low-to-moderate cardinality) and numeric measures.
pub fn choose_preagg_cube(schema: &ColSchema, stats: &[ColStatsInput]) -> (Vec<usize>, Vec<usize>) {
    let mut dim_candidates: Vec<(usize, f64)> = Vec::new();
    let mut measures = Vec::new();
    for st in stats {
        let Some(def) = schema.cols.get(st.leaf) else {
            continue;
        };
        if def.kind != ColKind::Scalar || def.parent >= 0 || def.is_present() {
            continue;
        }
        if st.ndistinct >= 2.0 && st.ndistinct <= 512.0 && st.null_frac < 0.95 {
            dim_candidates.push((st.leaf, st.ndistinct));
        }
        let numeric_measure = matches!(
            def.col_type,
            ColType::Int2
                | ColType::Int4
                | ColType::Int8
                | ColType::Float4
                | ColType::Float8
                | ColType::Numeric
                | ColType::Money
        ) && !st.is_unique
            && !st.is_fk;
        if numeric_measure {
            measures.push(st.leaf);
        }
    }
    dim_candidates.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let dims: Vec<usize> = dim_candidates
        .into_iter()
        .take(SIFT_AUTO_CUBE_MAX_DIMS)
        .map(|(l, _)| l)
        .collect();
    (dims, measures)
}

/// Selects `order_array_columns` (timestamps, dates, and low-correlation high-cardinality keys)
/// and optional `order_array_group` column (`col/f1/keycols/gorder.c`).
pub fn choose_gorder_columns(
    schema: &ColSchema,
    stats: &[ColStatsInput],
) -> (Vec<usize>, Option<usize>) {
    let mut gorder = Vec::new();
    let mut group_col = None;

    for st in stats {
        let Some(def) = schema.cols.get(st.leaf) else {
            continue;
        };
        if def.kind != ColKind::Scalar || def.parent >= 0 {
            continue;
        }
        if matches!(
            def.col_type,
            ColType::Timestamp | ColType::Timestamptz | ColType::Date
        ) && st.ndistinct > 32.0
        {
            gorder.push(st.leaf);
        } else if st.is_fk
            && def.store == ColStore::Int
            && st.ndistinct >= 2.0
            && st.ndistinct <= 10_000.0
            && group_col.is_none()
        {
            group_col = Some(st.leaf);
        }
    }
    gorder.truncate(SIFT_AUTO_GORDER_MAX);
    (gorder, group_col)
}

/// Selects `point_tid_columns` (unique or near-unique integer/text columns, `col/f1/keycols/point.c`).
pub fn choose_point_tid_columns(schema: &ColSchema, stats: &[ColStatsInput]) -> Vec<usize> {
    stats
        .iter()
        .filter(|st| {
            schema.cols.get(st.leaf).is_some_and(|d| {
                d.kind == ColKind::Scalar
                    && d.parent < 0
                    && matches!(d.store, ColStore::Int | ColStore::Str)
            }) && (st.is_unique || (st.nrows > 0.0 && st.ndistinct >= st.nrows * 0.8))
        })
        .map(|st| st.leaf)
        .collect()
}

/// Detects a tenant/scope leading integer key suitable for `key_cut` (`sift_col_scope_key`).
pub fn choose_key_cut(schema: &ColSchema, stats: &[ColStatsInput]) -> Option<usize> {
    let first = stats.first()?;
    let def = schema.cols.get(first.leaf)?;
    if def.kind == ColKind::Scalar
        && def.parent < 0
        && def.store == ColStore::Int
        && !first.is_unique
        && (first.is_fk || first.correlation.abs() < 0.7)
        && first.ndistinct >= 4.0
        && first.nrows >= first.ndistinct * 8.0
    {
        Some(first.leaf)
    } else {
        None
    }
}

/// Computes the full [`AutoChoicePlan`] from `schema` and `stats`.
pub fn plan_auto_choices(schema: &ColSchema, stats: &[ColStatsInput]) -> AutoChoicePlan {
    let key_columns = choose_key_columns(schema, stats);
    let (preagg_dims, preagg_measures) = choose_preagg_cube(schema, stats);
    let (gorder_columns, gorder_group_col) = choose_gorder_columns(schema, stats);
    let point_tid_columns = choose_point_tid_columns(schema, stats);
    let key_cut_leaf = choose_key_cut(schema, stats);
    AutoChoicePlan {
        key_columns,
        preagg_dims,
        preagg_measures,
        gorder_columns,
        gorder_group_col,
        point_tid_columns,
        key_cut_leaf,
    }
}

/// Formats a human-readable `NOTICE` summary matching `col/f1/build/choices.c`.
pub fn format_choices_summary(schema: &ColSchema, plan: &AutoChoicePlan) -> String {
    let mut parts = Vec::new();
    let lists: [(&str, &[usize]); 4] = [
        ("key_columns", &plan.key_columns),
        ("preagg", &plan.preagg_dims),
        ("order_array_columns", &plan.gorder_columns),
        ("point_tid_columns", &plan.point_tid_columns),
    ];
    for (opt, cols) in lists {
        if !cols.is_empty() {
            let joined = cols
                .iter()
                .filter_map(|&c| schema.cols.get(c).and_then(|d| d.name.as_deref()))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!("{opt}='auto: {joined}'"));
        }
    }
    if let Some(kc) = plan.key_cut_leaf
        && let Some(name) = schema.cols.get(kc).and_then(|d| d.name.as_deref())
    {
        parts.push(format!("key_cut='auto: {name}'"));
    }
    parts.join("; ")
}
