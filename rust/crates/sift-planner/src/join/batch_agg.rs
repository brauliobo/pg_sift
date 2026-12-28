//! Pure-Rust Batch Aggregate planner classification, costing, spec compilation,
//! and vectorized column evaluation (`src/agg/join/batch_agg.c`).

pub use crate::analytical_plan::OID_INT8;
pub use crate::fusion_safety::{OID_BOOL, OID_NUMERIC};
use sift_abi::agg::{
    SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_BOOL, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_GEN_PG, SAGG_MAX, SAGG_MIN, SVEC_BOOL, SVEC_DATUM, SVEC_DICT32, SVEC_F64, SVEC_NUM64,
    SVEC_NUM256,
};

pub use sift_abi::agg::{SAGG_AVG, SAGG_C_TEXT, SAGG_SUM, SVEC_I32, SVEC_I64};

pub const SIFT_AGG_SCALE_DATUM: i16 = -1;

pub const BAGG_EVAL_USE_SRC: i32 = 0;
pub const BAGG_EVAL_DONE_VEC: i32 = 1;

/// Input to [`bagg_classify_agg`].
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct BaggClassifyIn {
    pub agglevelsup: u32,
    pub aggkind_normal: bool,
    pub has_order: bool,
    pub has_directargs: bool,
    pub aggvariadic: bool,
    pub has_filter: bool,
    pub filter_ok: bool,
    pub plain_kind_ok: bool,
    pub plain_kind: u32,
    pub nargs: i32,
    pub arg_ok: bool,
    pub arg_typid: u32,
    pub arg_class: u32,
    pub arg_native: bool,
    pub distinct_type_ok: bool,
    pub distinct_coll_ok: bool,
    pub has_distinct: bool,
    pub text_bytes_eq: bool,
}

/// Output of [`bagg_classify_agg`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BaggClassifyOut {
    pub ok: bool,
    pub kind: u32,
    pub arg_typid: u32,
    pub is_gen: bool,
}

/// Classifies one `Aggref` for `Sift Batch Aggregate` (`classify_agg` in `batch_agg.c`).
pub(crate) fn bagg_classify_agg(inp: &BaggClassifyIn) -> BaggClassifyOut {
    let mut out = BaggClassifyOut::default();
    if inp.agglevelsup != 0
        || !inp.aggkind_normal
        || inp.has_order
        || inp.has_directargs
        || inp.aggvariadic
    {
        return out;
    }
    if inp.has_filter && !inp.filter_ok {
        return out;
    }
    if !inp.plain_kind_ok {
        return out;
    }

    let mut kind = inp.plain_kind;
    let mut arg_typid = 0u32;
    let mut is_gen = false;

    if kind == SAGG_COUNT_STAR {
        if inp.has_filter {
            kind = SAGG_COUNT;
            arg_typid = OID_INT8;
        }
    } else {
        if inp.nargs != 1 || !inp.arg_ok {
            return out;
        }
        arg_typid = inp.arg_typid;
        if kind == SAGG_COUNT_DISTINCT {
            if !inp.distinct_type_ok || !inp.distinct_coll_ok {
                return out;
            }
        } else if kind == SAGG_COUNT {
            // COUNT(x) works for any type.
        } else if matches!(kind, SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX) {
            if !inp.arg_native || arg_typid == OID_NUMERIC {
                if arg_typid == OID_NUMERIC && !inp.has_distinct {
                    is_gen = true;
                } else {
                    return out;
                }
            } else if (matches!(kind, SAGG_SUM | SAGG_AVG)
                && matches!(inp.arg_class, SAGG_C_TEXT | SAGG_C_BOOL))
                || (matches!(kind, SAGG_MIN | SAGG_MAX)
                    && inp.arg_class == SAGG_C_TEXT
                    && !inp.text_bytes_eq)
            {
                return out;
            }
        } else if matches!(kind, SAGG_BOOL_OR | SAGG_BOOL_AND) {
            if arg_typid != OID_BOOL {
                return out;
            }
        } else {
            return out;
        }
    }

    out.ok = true;
    out.kind = if is_gen { SAGG_GEN_PG } else { kind };
    out.arg_typid = arg_typid;
    out.is_gen = is_gen;
    out
}

/// Classifies an `Aggref` from packed boolean `flags` + scalar arguments.
pub fn bagg_classify_agg_packed(
    flags: u32,
    agglevelsup: u32,
    plain_kind: u32,
    nargs: i32,
    arg_typid: u32,
    arg_class: u32,
) -> BaggClassifyOut {
    let b = |bit: u32| (flags & (1u32 << bit)) != 0;
    bagg_classify_agg(&BaggClassifyIn {
        agglevelsup,
        aggkind_normal: b(0),
        has_order: b(1),
        has_directargs: b(2),
        aggvariadic: b(3),
        has_filter: b(4),
        filter_ok: b(5),
        plain_kind_ok: b(6),
        plain_kind,
        nargs,
        arg_ok: b(7),
        arg_typid,
        arg_class,
        arg_native: b(8),
        distinct_type_ok: b(9),
        distinct_coll_ok: b(10),
        has_distinct: b(11),
        text_bytes_eq: b(12),
    })
}

/// Evaluates `sift_agg_batch_agg_paths` planner eligibility gates (`batch_agg.c`).
#[inline]
pub const fn bagg_plan_gate_ok(
    fail_flags: u32,
    in_ncols: i32,
    max_cols: i32,
    nkeys: i32,
    max_keys: i32,
) -> bool {
    fail_flags == 0 && in_ncols <= max_cols && nkeys <= max_keys
}

#[derive(Debug)]
pub struct BaggPlanCostsArgs {
    pub in_total_cost: f64,
    pub cpu_operator_cost: f64,
    pub cpu_tuple_cost: f64,
    pub nkeys: i32,
    pub naggs: i32,
    pub in_ncols: i32,
    pub in_rows: f64,
    pub direct_rows: f64,
    pub groups: f64,
}
/// Computes `(startup_cost, total_cost)` for `sift_agg_batch_agg_paths`.
#[inline]
pub fn bagg_plan_costs(
    BaggPlanCostsArgs {
        in_total_cost,
        cpu_operator_cost,
        cpu_tuple_cost,
        nkeys,
        naggs,
        in_ncols,
        in_rows,
        direct_rows,
        groups,
    }: BaggPlanCostsArgs,
) -> (f64, f64) {
    let ops = (nkeys + naggs).max(1) as f64;
    let startup = in_total_cost
        + cpu_operator_cost * ops * 0.4 * in_rows
        + (cpu_tuple_cost + cpu_operator_cost * f64::from(in_ncols)) * (in_rows - direct_rows);
    let total = startup + cpu_tuple_cost * 0.5 * groups;
    (startup, total)
}

/// Cell size in bytes for a `SiftVecType`.
#[inline]
pub(crate) const fn bagg_vec_cell_size(vt: u32) -> usize {
    if vt == SVEC_BOOL {
        1
    } else if vt == SVEC_I32 || vt == SVEC_DICT32 {
        4
    } else if matches!(vt, SVEC_I64 | SVEC_F64 | SVEC_NUM64 | SVEC_DATUM) {
        8
    } else if vt == SVEC_NUM256 {
        32
    } else {
        16
    }
}

/// Compiled vector/buffer plan for one key or aggregate column (`init_col_eval` + `bagg_begin`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BaggColPlan {
    pub vtype: u32,
    pub cell_size: usize,
    pub need_buf: bool,
    pub is_count_filt: bool,
    pub scale: i16,
    pub attno: i16,
}

#[derive(Debug)]
pub struct BaggCompileColArgs {
    pub is_agg: bool,
    pub idx: i32,
    pub kind: u32,
    pub typid: u32,
    pub type_native: bool,
    pub native_vtype: u32,
    pub direct_resno: i32,
    pub has_arg: bool,
    pub has_filt: bool,
    pub is_gen: bool,
}
/// Compiles `BaggColPlan` for one key or aggregate column.
pub const fn bagg_compile_col(
    BaggCompileColArgs {
        is_agg,
        idx,
        kind,
        typid,
        type_native,
        native_vtype,
        direct_resno,
        has_arg,
        has_filt,
        is_gen,
    }: BaggCompileColArgs,
) -> BaggColPlan {
    let is_count_filt = is_agg && kind == SAGG_COUNT && !has_arg && has_filt;
    let force_datum = is_agg && is_gen;
    let vtype = if force_datum || typid == 0 || !type_native {
        SVEC_DATUM
    } else {
        native_vtype
    };
    let need_buf = direct_resno == 0 || has_filt || force_datum || is_count_filt;
    let scale = if is_agg {
        if kind == SAGG_COUNT_STAR || typid == 0 {
            0
        } else if is_gen || !type_native {
            SIFT_AGG_SCALE_DATUM
        } else {
            0
        }
    } else if type_native {
        0
    } else {
        SIFT_AGG_SCALE_DATUM
    };
    let attno = if is_agg && kind == SAGG_COUNT_STAR {
        0
    } else {
        (idx + 1) as i16
    };
    BaggColPlan {
        vtype,
        cell_size: bagg_vec_cell_size(vtype),
        need_buf,
        is_count_filt,
        scale,
        attno,
    }
}

/// Computes `dst_valid[w] = (src_all_valid ? !0 : src_valid[w]) & active_mask[w]` for filtered direct pass-through.
pub fn bagg_mask_direct_valid(
    n: u16,
    src_all_valid: bool,
    src_valid: &[u64],
    active_mask: &[u64],
    dst_valid: &mut [u64],
) {
    let nwords = (n as usize)
        .div_ceil(64)
        .min(dst_valid.len())
        .min(active_mask.len());
    for w in 0..nwords {
        let sv = if src_all_valid {
            u64::MAX
        } else {
            src_valid.get(w).copied().unwrap_or(0)
        };
        dst_valid[w] = sv & active_mask[w];
    }
}

/// Evaluates `COUNT(*) FILTER (WHERE ...)` directly into `i64` data and valid bitmap (no PG expr eval).
pub fn bagg_fill_count_filt(
    n: u16,
    active_mask: Option<&[u64]>,
    dst_i64: &mut [i64],
    dst_valid: &mut [u64],
) {
    dst_valid.fill(0);
    let nwords = (n as usize).div_ceil(64).min(dst_valid.len());
    let tail_mask = if (n & 63) == 0 {
        u64::MAX
    } else {
        (1u64 << (n & 63)) - 1
    };
    for (w, dst) in dst_valid.iter_mut().enumerate().take(nwords) {
        let mut bits = match active_mask {
            Some(m) => m.get(w).copied().unwrap_or(0),
            None => {
                if w + 1 < nwords {
                    u64::MAX
                } else {
                    tail_mask
                }
            }
        };
        *dst = bits;
        while bits != 0 {
            let b = bits.trailing_zeros();
            let r = w * 64 + b as usize;
            if r < dst_i64.len() {
                dst_i64[r] = 1;
            }
            bits &= bits - 1;
        }
    }
}

/// Extracts active row indices from `active_mask` (or `0..n`) into `rows_out` and clears `dst_valid`.
pub fn bagg_extract_active_rows(
    n: u16,
    active_mask: Option<&[u64]>,
    dst_valid: &mut [u64],
    rows_out: &mut [u16],
) -> u16 {
    dst_valid.fill(0);
    let nwords = (n as usize).div_ceil(64);
    let tail_mask = if (n & 63) == 0 {
        u64::MAX
    } else {
        (1u64 << (n & 63)) - 1
    };
    let mut out_len = 0usize;
    for w in 0..nwords {
        let mut bits = match active_mask {
            Some(m) => m.get(w).copied().unwrap_or(0),
            None => {
                if w + 1 < nwords {
                    u64::MAX
                } else {
                    tail_mask
                }
            }
        };
        while bits != 0 {
            let b = bits.trailing_zeros();
            let r = (w * 64 + b as usize) as u16;
            if out_len < rows_out.len() {
                rows_out[out_len] = r;
                out_len += 1;
            }
            bits &= bits - 1;
        }
    }
    out_len as u16
}
