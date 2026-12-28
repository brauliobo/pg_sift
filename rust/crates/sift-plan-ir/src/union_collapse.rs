//! Union-CTE collapse planning, branch classification, range emptiness,
//! guarded-qual analysis, column merge strategy, and scan safety
//! (`src/agg/plan/union_collapse.c`).

pub use crate::flat_rewrite::OID_INT4;
pub use crate::scan_quals::{OID_DATE, OID_TIMESTAMP};
use sift_abi::pg::TIMESTAMPTZOID;
/// PostgreSQL OIDs used by `union_collapse`.
pub const OID_INT8: u32 = 20;
pub const OID_INT4RANGE: u32 = 3904;
pub const OID_TSRANGE: u32 = 3908;
pub const OID_TSTZRANGE: u32 = 3910;
pub const OID_DATERANGE: u32 = 3912;
pub const OID_INT8RANGE: u32 = 3926;

/// B-tree strategy numbers matching PostgreSQL `access/stratnum.h`.
pub const BT_LT: u16 = 1;
pub const BT_LE: u16 = 2;
pub const BT_EQ: u16 = 3;
pub const BT_GE: u16 = 4;
pub const BT_GT: u16 = 5;

/// Maps a scalar key type OID to its corresponding PostgreSQL range type OID (0 if unsupported).
pub const fn range_type_for_type(typid: u32) -> u32 {
    match typid {
        OID_DATE => OID_DATERANGE,
        OID_INT4 => OID_INT4RANGE,
        OID_INT8 => OID_INT8RANGE,
        OID_TIMESTAMP => OID_TSRANGE,
        TIMESTAMPTZOID => OID_TSTZRANGE,
        _ => 0,
    }
}

#[derive(Debug)]
pub struct ConstRangeIsEmptyArgs {
    pub key_type: u32,
    pub has_lo: bool,
    pub lo_inc: bool,
    pub lo_val: i64,
    pub has_hi: bool,
    pub hi_inc: bool,
    pub hi_val: i64,
    pub cmp_result: i32,
}
/// Evaluates whether a finite lower/upper range bound pair represents an empty range.
///
/// For `DATE`, `INT4`, and `INT8`, discrete canonicalization is applied with exact
/// `i128` arithmetic; for other types, `cmp_result` (result of type comparator on
/// `(lower, upper)`) decides emptiness.
pub const fn const_range_is_empty(
    ConstRangeIsEmptyArgs {
        key_type,
        has_lo,
        lo_inc,
        lo_val,
        has_hi,
        hi_inc,
        hi_val,
        cmp_result,
    }: ConstRangeIsEmptyArgs,
) -> bool {
    if !has_lo || !has_hi {
        return false;
    }
    match key_type {
        OID_DATE | OID_INT4 | OID_INT8 => {
            let lo = (lo_val as i128) + (!lo_inc as i128);
            let hi = (hi_val as i128) - (!hi_inc as i128);
            lo > hi
        }
        _ => cmp_result > 0 || (cmp_result == 0 && !(lo_inc && hi_inc)),
    }
}

/// Partitions per-arm qual equivalence-class IDs into `(common_ids, per_arm_residual_positions)`.
///
/// Mirrors PostgreSQL's `common_quals()` with `list_delete` (removing one matching
/// occurrence per arm for each qual in arm 0 that appears in all other arms).
pub fn partition_common_quals(arm_qual_ids: &[Vec<u32>]) -> (Vec<u32>, Vec<Vec<u32>>) {
    if arm_qual_ids.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut rem: Vec<Vec<(u32, u32)>> = arm_qual_ids
        .iter()
        .map(|arm| {
            arm.iter()
                .enumerate()
                .map(|(pos, &id)| (pos as u32, id))
                .collect()
        })
        .collect();
    let mut common = Vec::new();
    let arm0_snapshot: Vec<u32> = arm_qual_ids[0].clone();
    for qid in arm0_snapshot {
        let shared = rem[1..]
            .iter()
            .all(|arm| arm.iter().any(|&(_, id)| id == qid));
        if !shared {
            continue;
        }
        common.push(qid);
        for arm in &mut rem {
            if let Some(idx) = arm.iter().position(|&(_, id)| id == qid) {
                arm.remove(idx);
            }
        }
    }
    let residuals = rem
        .into_iter()
        .map(|arm| arm.into_iter().map(|(pos, _)| pos).collect())
        .collect();
    (common, residuals)
}

/// Extracted properties of one residual qual predicate on one union arm.
#[derive(Copy, Clone, Debug, Default)]
pub struct BranchQualInput {
    pub is_valid_op: bool,
    pub key_ok: bool,
    pub is_range_contained: bool,
    /// `0` = other, `1` = non-null `Const`, `2` = `PARAM_EXTERN`.
    pub rhs_kind: u8,
    pub rhs_type: u32,
    pub btree_strat: u16,
    pub eq_op_match: bool,
}

/// Parsed branch description for one union arm.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ParsedArmBranch {
    pub is_range_val: bool,
    pub range_qual_idx: u8,
    pub is_eq: bool,
    pub eq_qual_idx: u8,
    pub has_lo: bool,
    pub lo_inc: bool,
    pub lo_qual_idx: u8,
    pub has_hi: bool,
    pub hi_inc: bool,
    pub hi_qual_idx: u8,
    pub has_param: bool,
}

/// Collapse join-predicate strategy selected across all union arms.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CollapseMode {
    Reject,
    AllEq,
    ParamUniformBounds { lo_inc: bool, hi_inc: bool },
    RangeValues,
}

/// Parses a single arm's 1..=2 residual quals into a [`ParsedArmBranch`].
pub fn parse_arm_branch(
    quals: &[BranchQualInput],
    key_type: u32,
    range_type: u32,
) -> Option<ParsedArmBranch> {
    if quals.is_empty() || quals.len() > 2 {
        return None;
    }
    let mut b = ParsedArmBranch::default();
    for (idx, q) in quals.iter().enumerate() {
        let qidx = idx as u8;
        if !q.is_valid_op || !q.key_ok {
            return None;
        }
        if q.is_range_contained {
            if range_type == 0 || quals.len() != 1 || q.rhs_kind == 0 || q.rhs_type != range_type {
                return None;
            }
            b.is_range_val = true;
            b.range_qual_idx = qidx;
            b.has_param = q.rhs_kind == 2;
            return Some(b);
        }
        if q.rhs_kind == 0 || q.rhs_type != key_type {
            return None;
        }
        b.has_param |= q.rhs_kind == 2;
        if q.btree_strat == BT_EQ || q.eq_op_match {
            if quals.len() != 1 || b.has_lo || b.has_hi {
                return None;
            }
            b.is_eq = true;
            b.eq_qual_idx = qidx;
            b.has_lo = true;
            b.lo_inc = true;
            b.lo_qual_idx = qidx;
            b.has_hi = true;
            b.hi_inc = true;
            b.hi_qual_idx = qidx;
            return Some(b);
        }
        if q.btree_strat == BT_GE || q.btree_strat == BT_GT {
            if b.has_lo {
                return None;
            }
            b.has_lo = true;
            b.lo_inc = q.btree_strat == BT_GE;
            b.lo_qual_idx = qidx;
        } else if q.btree_strat == BT_LE || q.btree_strat == BT_LT {
            if b.has_hi {
                return None;
            }
            b.has_hi = true;
            b.hi_inc = q.btree_strat == BT_LE;
            b.hi_qual_idx = qidx;
        } else {
            return None;
        }
    }
    (b.has_lo || b.has_hi).then_some(b)
}

/// Selects the collapse strategy across all parsed arm branches.
pub fn select_collapse_mode(
    branches: &[ParsedArmBranch],
    has_range_type: bool,
    has_lo_ge_op: bool,
    has_lo_gt_op: bool,
    has_hi_le_op: bool,
    has_hi_lt_op: bool,
) -> CollapseMode {
    if branches.is_empty() {
        return CollapseMode::Reject;
    }
    let all_eq = branches.iter().all(|b| b.is_eq);
    let any_param = branches.iter().any(|b| b.has_param);
    let all_range_val = branches.iter().all(|b| b.is_range_val);
    let first = branches[0];
    let uniform_bounds = branches.iter().all(|b| {
        !b.is_range_val
            && b.has_lo
            && b.has_hi
            && b.lo_inc == first.lo_inc
            && b.hi_inc == first.hi_inc
    });

    if all_eq {
        return CollapseMode::AllEq;
    }
    if any_param && uniform_bounds {
        let lo_ok = if first.lo_inc {
            has_lo_ge_op
        } else {
            has_lo_gt_op
        };
        let hi_ok = if first.hi_inc {
            has_hi_le_op
        } else {
            has_hi_lt_op
        };
        if lo_ok && hi_ok {
            return CollapseMode::ParamUniformBounds {
                lo_inc: first.lo_inc,
                hi_inc: first.hi_inc,
            };
        }
        return CollapseMode::Reject;
    }
    if !has_range_type || (any_param && !all_range_val) {
        return CollapseMode::Reject;
    }
    CollapseMode::RangeValues
}

/// Input flags for one common qual in `guarded_quals`.
#[derive(Copy, Clone, Debug, Default)]
pub struct CommonQualFlags {
    pub may_raise: bool,
    pub at_join: bool,
    pub has_fact_rel: bool,
    pub raises_at_join_ok: bool,
    pub is_fact_plain_or_nulltest: bool,
    pub is_fact_membership_sublink: bool,
}

/// Result of `plan_guarded_quals`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GuardedQualsPlan {
    pub ok: bool,
    pub has_raising: bool,
    pub raising_idx: u32,
    pub need_exact: bool,
    pub quiet_indices: Vec<u32>,
    pub guard_indices: Vec<u32>,
}

/// Plans `guarded_quals` over common quals.
pub fn plan_guarded_quals(
    quals: &[CommonQualFlags],
    fact_is_part_or_inh: bool,
) -> GuardedQualsPlan {
    let mut quiet = Vec::new();
    let mut raising: Option<usize> = None;

    for (idx, q) in quals.iter().enumerate() {
        if !q.may_raise {
            quiet.push(idx as u32);
        } else if raising.is_some() {
            return GuardedQualsPlan::default();
        } else {
            raising = Some(idx);
        }
    }

    let Some(r_idx) = raising else {
        return GuardedQualsPlan {
            ok: true,
            has_raising: false,
            raising_idx: 0,
            need_exact: false,
            quiet_indices: quiet,
            guard_indices: Vec::new(),
        };
    };

    let rq = quals[r_idx];
    if fact_is_part_or_inh || !rq.has_fact_rel || (rq.at_join && !rq.raises_at_join_ok) {
        return GuardedQualsPlan::default();
    }

    let mut guard = Vec::new();
    let mut need_exact = false;
    for &qi in &quiet {
        let q = quals[qi as usize];
        if q.is_fact_plain_or_nulltest {
            guard.push(qi);
        } else if q.is_fact_membership_sublink {
            need_exact = true;
        } else {
            return GuardedQualsPlan::default();
        }
    }

    GuardedQualsPlan {
        ok: true,
        has_raising: true,
        raising_idx: r_idx as u32,
        need_exact,
        quiet_indices: quiet,
        guard_indices: guard,
    }
}

/// Evaluates `raising_filter_safe`: returns `(safe, exact_safe)`.
pub const fn eval_raising_filter_safe(
    aggs_raise: bool,
    need_exact: bool,
    exact_bounded: bool,
) -> (bool, bool) {
    if !aggs_raise && !need_exact {
        return (true, false);
    }
    if exact_bounded {
        return (true, true);
    }
    (false, false)
}

/// Per-arm flags for `merge_column`.
#[derive(Copy, Clone, Debug, Default)]
pub struct MergeArmColFlags {
    pub resjunk: bool,
    pub type_ok: bool,
    pub eq_to_arm0: bool,
    pub uniform_val_ok: bool,
    pub may_raise_strict: bool,
    pub is_date_shift: bool,
    pub shift_base_eq_first: bool,
    pub expr_eq_shift_base: bool,
    pub zero_shift_raises: bool,
}

/// Strategy decided for merging one output column across union arms.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum MergeColStrategy {
    Reject,
    KeepExpr0,
    CaseWhenGuardExpr0,
    ValuesUniform,
    DayShiftValues,
    IntervalShiftValues { wrapper_arm: u32 },
    BranchCase,
}

/// Plans `merge_column` + `shifted_column` for one output column.
pub fn plan_merge_column(
    arms: &[MergeArmColFlags],
    arm0_may_raise_non_strict: bool,
    col_in_outer_quals: bool,
    is_date_col: bool,
    day_shift_ok: bool,
) -> MergeColStrategy {
    if arms.is_empty() {
        return MergeColStrategy::Reject;
    }
    let mut identical = true;
    let mut uniform_values = true;
    for arm in arms {
        if arm.resjunk || !arm.type_ok {
            return MergeColStrategy::Reject;
        }
        identical &= arm.eq_to_arm0;
        uniform_values &= arm.uniform_val_ok;
    }
    if identical {
        if arm0_may_raise_non_strict && col_in_outer_quals {
            return MergeColStrategy::CaseWhenGuardExpr0;
        }
        return MergeColStrategy::KeepExpr0;
    }
    if arms.iter().any(|a| a.may_raise_strict) {
        return MergeColStrategy::Reject;
    }
    if uniform_values {
        return MergeColStrategy::ValuesUniform;
    }
    if is_date_col {
        if day_shift_ok {
            return MergeColStrategy::DayShiftValues;
        }
        if let Some(first_wrap) = arms.iter().position(|a| a.is_date_shift) {
            let all_shift_ok = arms.iter().all(|a| {
                if a.expr_eq_shift_base {
                    !a.zero_shift_raises
                } else {
                    a.is_date_shift && a.shift_base_eq_first
                }
            });
            if all_shift_ok {
                return MergeColStrategy::IntervalShiftValues {
                    wrapper_arm: first_wrap as u32,
                };
            }
        }
    }
    MergeColStrategy::BranchCase
}

/// Checks `qual_raises_last` and `unsafe_union_scan` for a plan scan node.
pub fn union_scan_is_unsafe(
    is_scan_node: bool,
    is_agg_scan_excl_join_filter: bool,
    in_raising_relations: bool,
    baseline: bool,
    has_ext_param: bool,
    qual_raises: &[bool],
) -> bool {
    if !is_scan_node {
        return false;
    }
    if !baseline && is_agg_scan_excl_join_filter {
        return false;
    }
    if !in_raising_relations {
        return false;
    }
    if !baseline || has_ext_param {
        return true;
    }
    let mut saw_raise = false;
    for &r in qual_raises {
        if r {
            saw_raise = true;
        } else if saw_raise {
            return true;
        }
    }
    false
}
