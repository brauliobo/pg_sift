//! Pure-Rust decision logic for plain `RTE_RELATION` LEFT JOIN EXISTS dimension planning
//! (`src/agg/exists_rel.c`).

use sift_abi::pg::FIRST_NORMAL_OID;

/// Disposition of an ON clause in `add_rel_equi_keys` (`src/agg/exists_rel.c`).
pub const EXISTS_REL_ACT_REJECT: u8 = 0;
pub const EXISTS_REL_ACT_PUSH_BASE: u8 = 1;
pub const EXISTS_REL_ACT_EQUI_A: u8 = 2;
pub const EXISTS_REL_ACT_EQUI_B: u8 = 3;
pub const EXISTS_REL_ACT_ADD_ON: u8 = 4;
pub const EXISTS_REL_ACT_SKIP_LATER_DIM: u8 = 5;

/// `ROLE_NONE` sentinel matching `src/agg/ffi.h`.
pub const ROLE_NONE: i32 = -3;

#[derive(Debug)]
pub struct ClassifyExistsRelClauseArgs {
    pub is_singleton_rel: bool,
    pub may_raise: bool,
    pub is_volatile: bool,
    pub is_op_expr: bool,
    pub nargs: i32,
    pub opno: u32,
    pub opretset: bool,
    pub coll_det: bool,
    pub hashjoinable: bool,
    pub a_key_ok: bool,
    pub b_key_ok: bool,
    pub is_left: bool,
    pub has_later_dim: bool,
}
/// Classifies an ON clause for `add_rel_equi_keys` (`src/agg/exists_rel.c`).
///
/// Mirrors the exact fallback order:
/// 1. Single-rel non-raising non-volatile clause on `relid` -> push into subquery (`PUSH_BASE`).
/// 2. Builtin deterministic hash-joinable binary `OpExpr` with one side keyed on `relid` ->
///    try equi-key on side A or side B (`EQUI_A` / `EQUI_B`).
/// 3. Otherwise -> `match_or_resid`: reject if raising/volatile; skip if `!is_left && has_later_dim`;
///    else append to `jd->on` (`ADD_ON`).
#[inline]
#[must_use]
pub const fn classify_exists_rel_clause(
    ClassifyExistsRelClauseArgs {
        is_singleton_rel,
        may_raise,
        is_volatile,
        is_op_expr,
        nargs,
        opno,
        opretset,
        coll_det,
        hashjoinable,
        a_key_ok,
        b_key_ok,
        is_left,
        has_later_dim,
    }: ClassifyExistsRelClauseArgs,
) -> u8 {
    if is_singleton_rel && !may_raise && !is_volatile {
        return EXISTS_REL_ACT_PUSH_BASE;
    }
    if is_op_expr && nargs == 2 && opno < FIRST_NORMAL_OID && !opretset && coll_det && hashjoinable
    {
        if a_key_ok {
            return EXISTS_REL_ACT_EQUI_A;
        }
        if b_key_ok {
            return EXISTS_REL_ACT_EQUI_B;
        }
    }
    exists_rel_match_or_resid(may_raise, is_volatile, is_left, has_later_dim)
}

/// Computes the fallback action when a clause cannot become an equi-key (`add_rel_match_or_resid`).
#[inline]
#[must_use]
pub const fn exists_rel_match_or_resid(
    may_raise: bool,
    is_volatile: bool,
    is_left: bool,
    has_later_dim: bool,
) -> u8 {
    if may_raise || is_volatile {
        return EXISTS_REL_ACT_REJECT;
    }
    if !is_left && has_later_dim {
        EXISTS_REL_ACT_SKIP_LATER_DIM
    } else {
        EXISTS_REL_ACT_ADD_ON
    }
}

/// Checks whether a probe expression's role and operator allow adding an equi-key.
#[inline]
#[must_use]
pub const fn exists_rel_probe_ok(
    opno: u32,
    role: i32,
    at: i32,
    probe_is_var: bool,
    probe_plan_ok: bool,
) -> bool {
    opno != 0 && role != ROLE_NONE && role < at && (probe_is_var || probe_plan_ok)
}

/// Checks whether any variable role in a clause references an unknown or later dimension (`> at`).
#[must_use]
pub fn exists_rel_has_later_dim(roles: &[i32], at: i32) -> bool {
    roles.iter().any(|&r| r == ROLE_NONE || r > at)
}

/// Computes `SubqueryScanPath` total cost (`subpath->total_cost + cpu_tuple_cost * subpath->rows`).
#[inline]
#[must_use]
pub fn exists_rel_subquery_cost(
    subpath_total_cost: f64,
    subpath_rows: f64,
    cpu_tuple_cost: f64,
) -> f64 {
    subpath_total_cost + cpu_tuple_cost * subpath_rows
}
