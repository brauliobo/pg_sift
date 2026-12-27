//! Safe Rust cube/aggregate/granule binding and miss tracking for `src/col/f2/agg/preagg.c`
//! (`#![forbid(unsafe_code)]`).

use crate::map_preagg::contract_emit::{
    SAGG_C_F64, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING,
    SIFT_PCUBE_ELEMENTS, SIFT_PDIM_INT64, SIFT_PMEAS_F4, agg_class_for_oid,
};

pub use sift_abi::col::{
    SIFT_COLK_SCALAR, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR,
};

pub use sift_abi::col::{
    SIFT_COLT_BOOL, SIFT_COLT_INT2, SIFT_COLT_INT8, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT,
};

pub use sift_abi::col::{SIFT_COLD_ASTEXT, SIFT_COLD_DERIVED, SIFT_COLD_LOSSY};

pub use sift_abi::format::SIFT_PDIM_NULLFLAG;
pub const SIFT_PMEAS_NUM64: u8 = 2;
pub(crate) const SIFT_PSK_KLL: u8 = 4;

pub use sift_abi::agg::{
    SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};

pub const ASRC_ROWS: u32 = 0;
pub const ASRC_MEAS: u32 = 1;
pub const ASRC_DIM: u32 = 2;
pub const ASRC_DIST: u32 = 3;
pub const ASRC_HLL: u32 = 4;
pub const ASRC_DIM_DIST: u32 = 5;
pub const ASRC_NONE: u32 = 8;

pub use sift_abi::pg::{
    BOOLOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, TEXTOID,
};

pub use crate::preagg_pred::{SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT};

/// Flat snapshot of a `SiftColDef` for pure-Rust predicates.
#[derive(Copy, Clone, Debug)]
pub struct ColDefInfo {
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub col_type: u8,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub has_path: bool,
}

impl ColDefInfo {
    #[inline]
    pub(crate) const fn is_wide(self) -> bool {
        self.lanes > 1
    }

    #[inline]
    pub(crate) const fn has_kinds(self) -> bool {
        self.store != SIFT_COLS_VAR
            && self.has_path
            && self.lane == 0
            && (self.flags & SIFT_COLD_DERIVED) == 0
    }

    #[inline]
    pub(crate) const fn is_plain(self) -> bool {
        self.parent < 0
            && self.lane == 0
            && !self.is_wide()
            && (self.flags & SIFT_COLD_LOSSY) == 0
            && !self.has_path
    }

    #[inline]
    pub(crate) const fn is_path_scalar(self) -> bool {
        self.kind == SIFT_COLK_SCALAR
            && self.has_kinds()
            && (self.flags & (SIFT_COLD_LOSSY | SIFT_COLD_ASTEXT)) == 0
    }

    #[inline]
    pub(crate) const fn is_path_astext_scalar(self) -> bool {
        self.kind == SIFT_COLK_SCALAR
            && self.store == SIFT_COLS_STR
            && self.col_type == SIFT_COLT_TEXT
            && (self.flags & SIFT_COLD_ASTEXT) != 0
            && self.has_kinds()
            && (self.flags & SIFT_COLD_LOSSY) == 0
    }
}

/// Pure Rust equivalent of `sift_agg_preagg_row_dim` (`preagg.c`).
#[inline]
pub const fn preagg_row_dim(d: ColDefInfo) -> bool {
    d.is_plain() || (d.parent < 0 && (d.is_path_scalar() || d.is_path_astext_scalar()))
}

/// Pure Rust equivalent of `sift_agg_preagg_path_count` (`preagg.c`).
#[inline]
pub const fn preagg_path_count(
    typid: u32,
    jtype: bool,
    jsonb_cast: bool,
    jint: bool,
    d: ColDefInfo,
) -> bool {
    if d.parent >= 0
        || jtype
        || (!d.is_path_scalar()
            && !(d.is_path_astext_scalar() && typid == TEXTOID && !jsonb_cast && !jint))
    {
        return false;
    }
    if typid == TEXTOID {
        return d.col_type == SIFT_COLT_TEXT;
    }
    if typid == BOOLOID {
        return d.col_type == SIFT_COLT_BOOL;
    }
    (jint || jsonb_cast)
        && d.store == SIFT_COLS_INT
        && d.col_type >= SIFT_COLT_INT2
        && d.col_type <= SIFT_COLT_INT8
}

/// Pure Rust equivalent of `path_measure` (`preagg.c`).
#[inline]
pub const fn preagg_path_measure(typid: u32, scale: i32, jtype: bool, d: ColDefInfo) -> bool {
    if jtype || !d.is_path_scalar() {
        return false;
    }
    if typid == FLOAT8OID && d.store == SIFT_COLS_F8 {
        return true;
    }
    if typid == FLOAT4OID && d.store == SIFT_COLS_F4 {
        return true;
    }
    d.store == SIFT_COLS_INT
        && d.col_type >= SIFT_COLT_INT2
        && d.col_type <= SIFT_COLT_INT8
        && (typid == INT2OID
            || typid == INT4OID
            || typid == INT8OID
            || (typid == NUMERICOID && scale == 0))
}

/// Finds a cube dimension matching `(leaf, kind)` (`preagg.c:find_dim`).
#[inline]
pub fn find_cube_dim(dim_leaf: &[u16], dim_kind: &[u8], leaf: i32, kind: u8) -> i32 {
    if leaf < 0 {
        return -1;
    }
    let target = leaf as u16;
    for (d, (&dl, &dk)) in dim_leaf.iter().zip(dim_kind.iter()).enumerate() {
        if dl == target && dk == kind {
            return d as i32;
        }
    }
    -1
}

/// Finds a cube measure matching `(leaf, is_float, scaled)` (`preagg.c:find_meas`).
#[inline]
pub fn find_cube_meas(
    meas_leaf: &[u16],
    meas_kind: &[u8],
    leaf: i32,
    is_float: bool,
    scaled: bool,
) -> i32 {
    if leaf < 0 {
        return -1;
    }
    let target = leaf as u16;
    for (m, (&ml, &mk)) in meas_leaf.iter().zip(meas_kind.iter()).enumerate() {
        if ml == target && (mk >= SIFT_PMEAS_F4) == is_float && (mk == SIFT_PMEAS_NUM64) == scaled {
            return m as i32;
        }
    }
    -1
}

/// Pure Rust decision result for `bind_agg` (`preagg.c`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PreaggAggBindDecision {
    pub src: u32,
    pub idx: i32,
    pub leaf: i32,
    pub dist_kind: u8,
    pub check_linear: bool,
}

impl PreaggAggBindDecision {
    #[inline]
    const fn simple(src: u32, idx: i32, leaf: i32) -> Self {
        Self {
            src,
            idx,
            leaf,
            dist_kind: 0,
            check_linear: false,
        }
    }
}

/// Input parameters for [`bind_preagg_agg_core`].
#[derive(Copy, Clone, Debug)]
pub struct PreaggBindAggInput<'a> {
    pub agg_kind: u32,
    pub arg_typid: u32,
    pub arg_scale: i32,
    pub arg_jleaf: i32,
    pub arg_jtype: bool,
    pub arg_jsonb_cast: bool,
    pub arg_jint: bool,
    pub arg_derive: i32,
    pub phys_leaf: i32,
    pub col_def: Option<ColDefInfo>,
    pub dim_kind_for_col: u8,
    pub dist_idx: i32,
    pub cube_flags: u8,
    pub dim_leaf: &'a [u16],
    pub dim_kind: &'a [u8],
    pub meas_leaf: &'a [u16],
    pub meas_kind: &'a [u8],
    pub sketch_leaves: &'a [u16],
    pub sketch_kinds: &'a [u8],
    pub exact_float: bool,
}

/// Pure Rust equivalent of `bind_agg` (`preagg.c`), after the conditional-agg check.
pub fn bind_preagg_agg_core(inp: &PreaggBindAggInput<'_>) -> Option<PreaggAggBindDecision> {
    if inp.agg_kind == SAGG_GROUPING {
        return Some(PreaggAggBindDecision::simple(ASRC_NONE, 0, -1));
    }
    if inp.agg_kind == SAGG_COUNT_STAR {
        return Some(PreaggAggBindDecision::simple(ASRC_ROWS, 0, -1));
    }
    let d = inp.col_def?;
    let elements = (inp.cube_flags & SIFT_PCUBE_ELEMENTS) != 0;
    let is_count_like = matches!(
        inp.agg_kind,
        SAGG_COUNT | SAGG_COUNT_DISTINCT | SAGG_BOOL_OR | SAGG_BOOL_AND
    );
    if inp.phys_leaf < 0 {
        return None;
    }
    if inp.arg_jleaf > 0 {
        if (d.parent >= 0) != elements {
            return None;
        }
        let ok_m = preagg_path_measure(inp.arg_typid, inp.arg_scale, inp.arg_jtype, d);
        let ok_c = is_count_like
            && preagg_path_count(
                inp.arg_typid,
                inp.arg_jtype,
                inp.arg_jsonb_cast,
                inp.arg_jint,
                d,
            );
        if !ok_m && !ok_c {
            return None;
        }
    } else if elements || !d.is_plain() {
        return None;
    }

    if inp.agg_kind == SAGG_GEN_PG {
        let target = inp.phys_leaf as u16;
        for (k, (&sl, &sk)) in inp
            .sketch_leaves
            .iter()
            .zip(inp.sketch_kinds.iter())
            .enumerate()
        {
            if sl == target && sk < SIFT_PSK_KLL {
                return Some(PreaggAggBindDecision::simple(
                    ASRC_HLL,
                    k as i32,
                    inp.phys_leaf,
                ));
            }
        }
        return None;
    }

    let cls = agg_class_for_oid(inp.arg_typid);
    let is_float = cls == SAGG_C_F64;
    let numeric = inp.arg_typid == NUMERICOID;

    if inp.agg_kind == SAGG_COUNT_DISTINCT {
        let dk = inp.dim_kind_for_col;
        let dim = find_cube_dim(inp.dim_leaf, inp.dim_kind, inp.phys_leaf, dk);
        if dk == 0
            || (numeric && i32::from(d.scale) != inp.arg_scale)
            || (inp.dist_idx < 0 && dim < 0)
        {
            return None;
        }
        return Some(PreaggAggBindDecision {
            src: if inp.dist_idx >= 0 {
                ASRC_DIST
            } else {
                ASRC_DIM_DIST
            },
            idx: if inp.dist_idx >= 0 { inp.dist_idx } else { dim },
            leaf: inp.phys_leaf,
            dist_kind: dk,
            check_linear: false,
        });
    }

    if inp.exact_float && is_float && (inp.agg_kind == SAGG_SUM || inp.agg_kind == SAGG_AVG) {
        return None;
    }

    if inp.agg_kind == SAGG_BOOL_OR || inp.agg_kind == SAGG_BOOL_AND {
        let m = find_cube_meas(inp.meas_leaf, inp.meas_kind, inp.phys_leaf, false, false);
        if m >= 0 {
            return Some(PreaggAggBindDecision::simple(ASRC_MEAS, m, inp.phys_leaf));
        }
        let dim = find_cube_dim(inp.dim_leaf, inp.dim_kind, inp.phys_leaf, SIFT_PDIM_INT64);
        if dim >= 0 {
            return Some(PreaggAggBindDecision::simple(ASRC_DIM, dim, inp.phys_leaf));
        }
        return None;
    }

    let m = find_cube_meas(
        inp.meas_leaf,
        inp.meas_kind,
        inp.phys_leaf,
        is_float,
        numeric && inp.arg_jleaf == 0,
    );
    if m >= 0 {
        if numeric
            && inp.meas_kind[m as usize] == SIFT_PMEAS_NUM64
            && i32::from(d.scale) != inp.arg_scale
        {
            return None;
        }
        return Some(PreaggAggBindDecision {
            src: ASRC_MEAS,
            idx: m,
            leaf: inp.phys_leaf,
            dist_kind: 0,
            check_linear: true,
        });
    }

    if inp.agg_kind == SAGG_COUNT {
        let dim = find_cube_dim(
            inp.dim_leaf,
            inp.dim_kind,
            inp.phys_leaf,
            inp.dim_kind_for_col,
        );
        if dim >= 0 {
            return Some(PreaggAggBindDecision::simple(ASRC_DIM, dim, inp.phys_leaf));
        }
        let nf = find_cube_dim(
            inp.dim_leaf,
            inp.dim_kind,
            inp.phys_leaf,
            SIFT_PDIM_NULLFLAG,
        );
        if nf >= 0 {
            return Some(PreaggAggBindDecision::simple(ASRC_DIM, nf, inp.phys_leaf));
        }
    }

    if !is_float
        && inp.arg_derive == 0
        && matches!(inp.agg_kind, SAGG_MIN | SAGG_MAX | SAGG_SUM | SAGG_AVG)
        && (!numeric || i32::from(d.scale) == inp.arg_scale)
    {
        let dim = find_cube_dim(inp.dim_leaf, inp.dim_kind, inp.phys_leaf, SIFT_PDIM_INT64);
        if dim >= 0 {
            return Some(PreaggAggBindDecision::simple(ASRC_DIM, dim, inp.phys_leaf));
        }
    }

    None
}

/// Pure Rust equivalent of `hybrid_range_pred_ok` (`preagg.c`).
#[inline]
pub fn hybrid_range_pred_ok(
    op: u32,
    nvals: i32,
    val_isnull: bool,
    val_overflow: bool,
    val_f64: f64,
    d: ColDefInfo,
) -> bool {
    if !matches!(
        op,
        SIFT_COL_CMP_GE | SIFT_COL_CMP_GT | SIFT_COL_CMP_LE | SIFT_COL_CMP_LT
    ) {
        return false;
    }
    if nvals != 1 || val_isnull || val_overflow {
        return false;
    }
    if !d.is_plain() || d.has_kinds() {
        return false;
    }
    if d.store == SIFT_COLS_INT {
        return true;
    }
    (d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8) && !val_f64.is_nan()
}

/// Pure Rust equivalent of `sift_agg_dict_gen` (`preagg.c`).
#[inline]
pub const fn preagg_dict_gen(relid: u32, part_gen: u64) -> u64 {
    if part_gen == 0 {
        0
    } else {
        ((relid as u64) << 32) ^ part_gen
    }
}

/// Chooses the miss slug for `sift_agg_preagg_finish` (`preagg.c`).
#[inline]
pub const fn preagg_finish_slug(tid_range: bool, nfilters: i32, cubeable: bool) -> &'static [u8] {
    if tid_range {
        b"tid_range\0"
    } else if nfilters != 0 {
        b"filter_clause\0"
    } else if !cubeable {
        b"query_not_in_cube\0"
    } else {
        b"qual_not_in_cube\0"
    }
}

/// Decides whether candidate cube beats current best during `sift_agg_preagg_bind_part`.
#[inline]
pub fn preagg_part_cube_better(
    has_best: bool,
    best_has_residual: bool,
    best_cost: f64,
    cand_has_residual: bool,
    cand_cost: f64,
) -> bool {
    if has_best && !best_has_residual && cand_has_residual {
        return false;
    }
    !has_best || (best_has_residual && !cand_has_residual) || cand_cost < best_cost
}

/// Pure Rust check for whether excluded dead rows can be subtracted (`preagg.c:sift_agg_preagg_try_granule`).
#[inline]
pub const fn preagg_excl_subtractable(
    nexcl: i32,
    has_dist: bool,
    has_dict_dist: bool,
    has_cond_stream: bool,
    reads_float_sum: u32,
    exact_float: bool,
) -> bool {
    if nexcl <= 0 {
        return true;
    }
    !((has_dist && has_dict_dist) || has_cond_stream || (reads_float_sum != 0 && exact_float))
}
