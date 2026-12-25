//! Pure-Rust raising-safety, cast-safety, overflow, path-flag, and fixed-point
//! constant-parameter proofs for `agg/fuse/safety*` and `agg/jsonb_*`.

use sift_abi::agg::SAGG_VAR_SAMP;
use sift_abi::pg::{FIRST_NORMAL_OID, FLOAT4OID};
use std::collections::BTreeSet;

pub const OID_BOOL: u32 = 16;
pub const OID_TEXT: u32 = 25;
pub const OID_FLOAT8: u32 = 701;
pub const OID_NUMERIC: u32 = 1700;
pub const OID_JSONB: u32 = 3802;

pub use sift_abi::agg::{SAGG_AVG, SAGG_STDDEV_POP, SAGG_SUM};

pub const SAGG_E_UNNEST: u32 = 0;
pub const SAGG_E_RECORDSET: u32 = 1;
pub const SAGG_E_PATH: u32 = 2;
pub const SAGG_E_ELEMS_INT: u32 = 5;
pub const SAGG_E_MEMBERS: u32 = 6;
pub const SAGG_E_EACH: u32 = 7;

pub const SAGG_V_TEXT: u32 = 1;
pub const SAGG_V_CAST: u32 = 3;
pub const SAGG_V_NUMBER: u32 = 4;

pub const SIFT_FUSE_PATHS_DONE: u8 = 0x01;
pub const SIFT_FUSE_PATHS_F8_BOUNDED: u8 = 0x02;
pub const SIFT_FUSE_PATHS_EXACT_OK: u8 = 0x04;
pub const SIFT_FUSE_PATHS_UNNEST_RAISE: u8 = 0x08;
pub const SIFT_FUSE_PATHS_OTHER_RAISE: u8 = 0x10;
pub const SIFT_FUSE_PATHS_FAIL: u8 = 0x20;

pub const FUSE_RAISE_OTHER: u8 = 0x08;

/// Checks whether a `percentile_cont/disc` direct float8 fraction argument cannot raise.
#[inline]
pub fn fuse_safe_pct_directarg(v: f64) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

/// Checks whether a `SiftAggCol`'s JSONB cast is safe or needs `f8_paths` boundedness proof.
/// Returns `(ok, optional_f8_leaf_to_add)`.
#[inline]
pub const fn fuse_col_cast_ok(
    jint: bool,
    jmember: i32,
    jleaf: i32,
    jtype: bool,
    jsonb_cast: bool,
    typid: u32,
) -> (bool, Option<i32>) {
    if jint {
        return (false, None);
    }
    if jmember > 0 {
        if typid == OID_TEXT || typid == OID_JSONB || jtype {
            return (!jsonb_cast, None);
        }
        if typid != OID_FLOAT8 || jleaf <= 0 {
            return (false, None);
        }
        return (true, Some(jleaf - 1));
    }
    if jleaf > 0 && !jtype && typid != OID_TEXT && typid != OID_JSONB {
        if typid != OID_FLOAT8 {
            return (false, None);
        }
        return (true, Some(jleaf - 1));
    }
    (true, None)
}

/// Result of inspecting a `SiftAggXElem` for exactness and float8 boundedness requirements.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct FuseElemCastPlan {
    pub ok: bool,
    pub needs_uncond: bool,
    pub exact_leaves: Vec<i32>,
    pub f8_leaves: Vec<i32>,
}

/// Evaluates `elem_cast_ok` rules on an unnest/recordset/each element specification.
pub fn fuse_elem_cast_check(
    fn_kind: u32,
    group_leaf: i32,
    vread: u32,
    col_kind: &[u8],
    col_leaf: &[i32],
    col_type: &[u32],
) -> FuseElemCastPlan {
    let mut plan = FuseElemCastPlan {
        ok: true,
        needs_uncond: false,
        exact_leaves: Vec::new(),
        f8_leaves: Vec::new(),
    };
    if fn_kind == SAGG_E_UNNEST || fn_kind == SAGG_E_PATH || fn_kind == SAGG_E_ELEMS_INT {
        return plan;
    }
    if group_leaf < 0 {
        plan.ok = false;
        return plan;
    }
    let ncols = col_leaf.len().min(col_kind.len()).min(col_type.len());
    let vleaf = if fn_kind == SAGG_E_EACH && ncols > 1 {
        col_leaf[1]
    } else {
        group_leaf
    };
    if vread >= SAGG_V_CAST && vread != SAGG_V_NUMBER {
        if vread == SAGG_V_CAST && vleaf >= 0 {
            plan.f8_leaves.push(vleaf);
        } else {
            plan.needs_uncond = true;
        }
    }
    plan.exact_leaves.push(group_leaf);
    if fn_kind == SAGG_E_RECORDSET || fn_kind == SAGG_E_MEMBERS || fn_kind == SAGG_E_EACH {
        for c in 0..ncols {
            if col_kind[c] == 0
                && col_leaf[c] >= 0
                && col_type[c] != OID_TEXT
                && col_type[c] != OID_JSONB
            {
                plan.exact_leaves.push(col_leaf[c]);
                if (fn_kind == SAGG_E_RECORDSET || (fn_kind == SAGG_E_EACH && vread == SAGG_V_TEXT))
                    && col_type[c] == OID_FLOAT8
                {
                    plan.f8_leaves.push(col_leaf[c]);
                }
            }
        }
    }
    plan
}

/// Checks whether an aggregate call has floating-point or numeric overflow risk.
#[inline]
pub const fn fuse_agg_overflow_risk(
    folds_overflow: bool,
    typid: u32,
    base_kind: u32,
    kind: u32,
) -> bool {
    folds_overflow
        || (typid == OID_NUMERIC
            && (base_kind == SAGG_SUM
                || base_kind == SAGG_AVG
                || (kind >= SAGG_STDDEV_POP && kind <= SAGG_VAR_SAMP)))
}

/// Packs plan-time fuse path safety proof flags into `SiftAggSpec.fuse_paths_flags`.
#[inline]
pub const fn fuse_pack_path_flags(
    ok: bool,
    f8_bounded: bool,
    exact_ok: bool,
    unnest_raise: bool,
    other_raise: bool,
) -> u8 {
    let mut flags = SIFT_FUSE_PATHS_DONE;
    if !ok {
        flags |= SIFT_FUSE_PATHS_FAIL;
    }
    if f8_bounded {
        flags |= SIFT_FUSE_PATHS_F8_BOUNDED;
    }
    if exact_ok {
        flags |= SIFT_FUSE_PATHS_EXACT_OK;
    }
    if unnest_raise {
        flags |= SIFT_FUSE_PATHS_UNNEST_RAISE;
    }
    if other_raise {
        flags |= SIFT_FUSE_PATHS_OTHER_RAISE;
    }
    flags
}

/// Checks whether pre-computed `fuse_paths_flags` certify an unnest probe as non-raising.
#[inline]
pub const fn fuse_probe_flags_safe(flags: u8) -> bool {
    (flags & SIFT_FUSE_PATHS_DONE) != 0
        && (flags & SIFT_FUSE_PATHS_EXACT_OK) != 0
        && (flags & (SIFT_FUSE_PATHS_FAIL | SIFT_FUSE_PATHS_UNNEST_RAISE)) == 0
}

/// Checks whether an ordering operator and type are built-in and non-user-compared.
#[inline]
pub const fn fuse_sort_op_safe(op: u32, fn_oid: u32, typid: u32, user_compared: bool) -> bool {
    op != 0
        && op < FIRST_NORMAL_OID
        && fn_oid != 0
        && fn_oid < FIRST_NORMAL_OID
        && typid != 0
        && !user_compared
}

/// Fixed-point solver for `sift_agg_fuse_const_params`: determines whether every
/// parameter in `arm_ext_params` is transitively produced by parameterless `InitPlan`s.
pub fn fuse_const_params_fixed_point(
    arm_ext_params: &[u32],
    init_ext_params: &[&[u32]],
    init_set_params: &[&[u32]],
) -> bool {
    if arm_ext_params.is_empty() {
        return true;
    }
    let mut const_params: BTreeSet<u32> = BTreeSet::new();
    let n = init_ext_params.len().min(init_set_params.len());
    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..n {
            if init_ext_params[i].iter().all(|p| const_params.contains(p)) {
                for &pid in init_set_params[i] {
                    if const_params.insert(pid) {
                        changed = true;
                    }
                }
            }
        }
    }
    arm_ext_params.iter().all(|p| const_params.contains(p))
}

/// Classifies a `SiftAggCol` read for `jsonb_order`: returns leaf index (`>= 0`),
/// member read index, or `-1` if the read cannot raise.
#[inline]
pub const fn jsonb_col_raising_read(
    jmember: i32,
    jleaf: i32,
    jtype: bool,
    jint: bool,
    jsonb_cast: bool,
    typid: u32,
    member_read_id: i32,
) -> i32 {
    if jmember > 0 {
        if typid != OID_TEXT && typid != OID_JSONB && (typid != OID_BOOL || jsonb_cast) {
            member_read_id
        } else {
            -1
        }
    } else if jleaf > 0
        && !jtype
        && (typid == OID_FLOAT8 || typid == FLOAT4OID || typid == OID_BOOL || jint)
    {
        jleaf - 1
    } else {
        -1
    }
}
