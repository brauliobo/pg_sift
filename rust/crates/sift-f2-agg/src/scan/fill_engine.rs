//! Safe Rust staged column-fill, raise-gating, and JSON-type lookup engine for
//! `src/col/f2/agg/scan_fill.c` (`#![forbid(unsafe_code)]`).

pub const SAGG_STAGE_UNCAST_WHERE: u8 = 0;
pub const SAGG_STAGE_WHERE: u8 = 1;
pub const SAGG_STAGE_JOIN: u8 = 2;
pub const SAGG_STAGE_GROUP_FILTER: u8 = 3;
pub const SAGG_STAGE_ARG: u8 = 4;

pub use crate::scan::plan::AGG_DCAP_DIST;
pub use sift_abi::col::{SIFT_COLTAG_BOOLEAN, SIFT_COLTAG_NUMBER};

pub(crate) const AGG_DCAP_GROUP: u8 = 1 << 0;
pub const AGG_DCAP_FILTER: u8 = 1 << 2;

/// Maps a JSONB tag + null flag + base tag to its PostgreSQL `jsonb_typeof` name.
#[inline]
pub const fn json_type_name(isnull: bool, tag: u8, jbase: u8) -> Option<&'static [u8]> {
    let ty = if isnull || tag == SIFT_COLTAG_NUMBER || tag == SIFT_COLTAG_BOOLEAN {
        tag
    } else {
        jbase
    };
    match ty {
        1 => Some(b"string"),
        2 => Some(b"number"),
        3 => Some(b"boolean"),
        4 => Some(b"object"),
        5 => Some(b"array"),
        7 => Some(b"null"),
        _ => None,
    }
}

/// Evaluates whether a column is gated exclusively behind FILTER clauses (`scan_fill.c:only_gated`).
#[inline]
pub const fn col_only_gated(
    gates: u64,
    fcol_used: bool,
    ungated: bool,
    jmember: i32,
    json: bool,
    jtype: bool,
) -> bool {
    (gates != 0 || fcol_used) && !ungated && (jmember > 0 || (json && !jtype))
}

/// Evaluates whether a column is elided by batch-level zone proofs (`scan_int.h:sift_f2_agg_col_elided`).
#[inline]
pub const fn col_is_elided(
    non_filter_use: bool,
    fclause_reads: u64,
    batch_filter_all_true: u64,
) -> bool {
    !non_filter_use && fclause_reads != 0 && (fclause_reads & !batch_filter_all_true) == 0
}

/// Evaluates dictionary-cap statistics increments for a dict-coded batch (`sift_f2_agg_fill_col`).
#[inline]
pub const fn dict_batch_stat_flags(dict_caps: u8) -> (bool, bool, bool) {
    let share = dict_caps & (AGG_DCAP_GROUP | AGG_DCAP_DIST | AGG_DCAP_FILTER);
    (
        (dict_caps & AGG_DCAP_GROUP) != 0,
        (dict_caps & AGG_DCAP_DIST) != 0,
        (share & share.wrapping_sub(1)) != 0,
    )
}

/// Applies `mask` intersection onto a column's validity bitmap (`sift_f2_agg_fill_col` text path).
pub fn intersect_valid_with_mask(valid: &mut [u64], mask: &[u64], valid_bits: bool) {
    let n = valid.len().min(mask.len());
    for w in 0..n {
        valid[w] = if valid_bits {
            valid[w] & mask[w]
        } else {
            mask[w]
        };
    }
}

/// Collects which leaf IDs need deferred decoding for column `i` (`sift_f2_agg_ensure_col_leaves`).
pub fn collect_col_deferred_leaves(
    col_leaf: i32,
    jmember: i32,
    member_group: i32,
    member_length: bool,
    json: bool,
    jtype: bool,
    lane_leaves: &[i32],
    mut view_needs_load: impl FnMut(i32, bool) -> bool,
    out_leaves: &mut [i32],
) -> usize {
    if col_leaf < 0 || out_leaves.is_empty() {
        return 0;
    }
    let mut nl = 0usize;
    if jmember > 0 && member_group >= 0 && !member_length {
        if view_needs_load(member_group, false) {
            out_leaves[nl] = member_group;
            nl += 1;
        }
    } else {
        let need_xpay = json && !jtype;
        if view_needs_load(col_leaf, need_xpay) && nl < out_leaves.len() {
            out_leaves[nl] = col_leaf;
            nl += 1;
        }
        for &lf in lane_leaves {
            if lf >= 0 && view_needs_load(lf, false) && nl < out_leaves.len() {
                out_leaves[nl] = lf;
                nl += 1;
            }
        }
    }
    nl
}

/// Aggregates per-column raise bitmasks into `rows` and `where_rows` (`sift_f2_agg_fold_prepare`).
pub fn aggregate_raise_masks(
    n: usize,
    ncols: usize,
    where_only: bool,
    rows_out: &mut [u64],
    mut where_out: Option<&mut [u64]>,
    mut col_info: impl FnMut(
        usize,
    )
        -> Option<(bool, [u64; sift_vec::VEC_WORDS], [u64; sift_vec::VEC_WORDS])>,
) {
    let nwords = n.div_ceil(64).min(rows_out.len()).min(sift_vec::VEC_WORDS);
    for k in 0..ncols {
        let Some((is_where, col_raises, cast_mask)) = col_info(k) else {
            continue;
        };
        if where_only && !is_where {
            continue;
        }
        for w in 0..nwords {
            let hit = col_raises[w] & cast_mask[w];
            rows_out[w] |= hit;
            if let Some(ref mut wh) = where_out
                && is_where
                && w < wh.len()
            {
                wh[w] |= hit;
            }
        }
    }
}

/// Finds the lowest active row index in a bitmask across `n` rows.
pub fn first_set_row(mask: &[u64], n: usize) -> Option<usize> {
    let nwords = n.div_ceil(64).min(mask.len());
    for (w, &bits) in mask[..nwords].iter().enumerate() {
        if bits != 0 {
            let r = w * 64 + bits.trailing_zeros() as usize;
            if r < n {
                return Some(r);
            }
        }
    }
    None
}

/// Finds the first raising column in row `row_i` prioritizing WHERE columns before kept-row columns
/// (`sift_f2_agg_raise_at`).
pub fn find_first_raising_col(
    ncols: usize,
    row_i: usize,
    mut col_raises_row: impl FnMut(usize, usize) -> (bool, bool),
) -> Option<usize> {
    for want_where in [true, false] {
        for k in 0..ncols {
            let (is_where, raises) = col_raises_row(k, row_i);
            if is_where == want_where && raises {
                return Some(k);
            }
        }
    }
    None
}

/// Maps `SiftAggClass` to `SiftVecType` (`sift_f2_agg_cols_setup`).
#[inline]
pub const fn agg_class_vec_type(cls: u32) -> u32 {
    use sift_abi::agg::{
        SAGG_C_DATUM, SAGG_C_F64, SAGG_C_TEXT, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_STRVIEW,
    };
    match cls {
        SAGG_C_F64 => SVEC_F64,
        SAGG_C_TEXT => SVEC_STRVIEW,
        SAGG_C_DATUM => SVEC_DATUM,
        _ => SVEC_I64,
    }
}
