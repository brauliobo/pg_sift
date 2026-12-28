//! Safe Rust helpers for unnest cells/month/recordset/exists/test_dim, Top-N payload/slots,
//! and parallel scan stats/rebalancing (`src/agg/unnest/{month_shift,cells,recordset,
//! exists_lookup,array_test,test_dim}.c`, `src/agg/topn/{node,tbl_src}.c`,
//! `src/agg/par/{node_pg,exec_pg_ext}.c`).

use crate::unnest::plan::SAGG_J_RANGE_SMALL;
use crate::unnest::plan::SAGG_SRC_ATTR;
use sift_abi::agg::{SAGG_COUNT_DISTINCT, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_STRVIEW};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INTERVALOID, NUMERICOID,
    TEXTOID, VARCHAROID,
};
pub(crate) const F_FLOAT8_JSONB: u32 = 2580;
const F_NUMERIC_JSONB: u32 = 3449;
pub(crate) const F_INT2_JSONB: u32 = 3450;
pub(crate) const F_INT4_JSONB: u32 = 3451;
pub(crate) const F_INT8_JSONB: u32 = 3452;

pub(crate) const SAGG_SRC_DIM: u32 = 1;
const SAGG_V_NUMERIC: u32 = 5;
pub(crate) use sift_abi::agg::SAGG_V_INT2;
pub(crate) const SAGG_V_INT4: u32 = 7;
pub(crate) const SAGG_V_INT8: u32 = 8;

pub(crate) const SIFT_AGG_SCALE_DATUM: i32 = -1;
const SIFT_AGG_JOINED_DIM: i32 = 16;

#[derive(Debug)]
pub struct IsPlainDateColArgs {
    pub derive: i32,
    pub src: u32,
    pub attno: i32,
    pub scale: i32,
    pub jleaf: i32,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jmember: i32,
    pub jint: bool,
    pub typid: u32,
}
/// Checks whether a `SiftAggCol` is a plain native `DATE` table attribute (`month_shift.c`).
#[inline]
pub const fn is_plain_date_col(
    IsPlainDateColArgs {
        derive,
        src,
        attno,
        scale,
        jleaf,
        jtype,
        jsonb_cast,
        jmember,
        jint,
        typid,
    }: IsPlainDateColArgs,
) -> bool {
    derive == 0
        && src == SAGG_SRC_ATTR
        && attno > 0
        && scale == 0
        && jleaf == 0
        && !jtype
        && !jsonb_cast
        && jmember == 0
        && !jint
        && typid == DATEOID
}

#[derive(Debug)]
pub struct RdimIvPayOkArgs {
    pub derive: i32,
    pub src: u32,
    pub dim: i32,
    pub rdim: i32,
    pub slot: i32,
    pub typid: u32,
    pub scale: i32,
    pub rdim_mode: u32,
    pub rdim_npay: i32,
    pub rdim_ptype: u32,
}
/// Checks whether a `SiftAggCol` is a valid range-dim interval/int4 payload column (`month_shift.c`).
#[inline]
pub const fn rdim_iv_pay_ok(
    RdimIvPayOkArgs {
        derive,
        src,
        dim,
        rdim,
        slot,
        typid,
        scale,
        rdim_mode,
        rdim_npay,
        rdim_ptype,
    }: RdimIvPayOkArgs,
) -> bool {
    derive == 0
        && src == SAGG_SRC_DIM
        && dim == rdim
        && slot >= 0
        && (typid == INTERVALOID || typid == INT4OID)
        && (scale == 0 || scale == SIFT_AGG_SCALE_DATUM)
        && rdim_mode == SAGG_J_RANGE_SMALL
        && slot < rdim_npay
        && rdim_ptype == typid
}

/// Checks `two_key_input` dim branch (`src/agg/unnest/cells.c`).
#[inline]
pub const fn two_key_input_dim_ok(
    derive: i32,
    src: u32,
    dim: i32,
    lookup_dims: u32,
    slot: i32,
    max_pay: i32,
) -> bool {
    derive == 0
        && src == SAGG_SRC_DIM
        && dim >= 0
        && dim < 32
        && ((lookup_dims >> (dim as u32)) & 1) != 0
        && slot >= 0
        && slot < max_pay
}

/// Checks `filter_dist_only_notnull` (`src/agg/unnest/cells.c`).
pub fn filter_dist_only_notnull(
    fclause_1based: i32,
    agg_fclauses: &[i32],
    agg_kinds: &[u32],
) -> bool {
    let mut used = false;
    for (&fc, &k) in agg_fclauses.iter().zip(agg_kinds.iter()) {
        if fc != fclause_1based {
            continue;
        }
        if k != SAGG_COUNT_DISTINCT {
            return false;
        }
        used = true;
    }
    used
}

/// Classification of one `GROUP BY` key in `sift_agg_elem_cells_ok_f2` (`src/agg/unnest/cells.c`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum CellsKeyAction {
    /// Accepted directly (rdim/ldim/kdim/attr without extra check).
    Accept = 0,
    /// Key is a `SIFT_AGG_JOINED_DIM` `jexpr` slot.
    CheckJexpr = 1,
    /// Key is a `derive > 0` without bin (try month_expr_derive or derive_f2_ok).
    CheckDerive = 2,
    /// Fall back to `sift_agg_cells_month_key_ok` / `col_dims`.
    CheckMonthOrColDims = 3,
}

#[derive(Debug)]
pub struct CellsF2ClassifyKeyArgs {
    pub allow_month: bool,
    pub rdim: i32,
    pub ldim: i32,
    pub kdim: i32,
    pub derive: i32,
    pub src: u32,
    pub dim: i32,
    pub scale: i32,
    pub is_native: bool,
    pub is_generic: bool,
    pub has_bin: bool,
    pub attr_key_ok: bool,
}
/// Classifies one key in `sift_agg_elem_cells_ok_f2` (`src/agg/unnest/cells.c`).
pub const fn cells_f2_classify_key(
    CellsF2ClassifyKeyArgs {
        allow_month,
        rdim,
        ldim,
        kdim,
        derive,
        src,
        dim,
        scale,
        is_native,
        is_generic,
        has_bin,
        attr_key_ok,
    }: CellsF2ClassifyKeyArgs,
) -> CellsKeyAction {
    if rdim >= 0
        && derive == 0
        && src == SAGG_SRC_DIM
        && dim == rdim
        && scale == 0
        && is_native
        && !is_generic
        && !has_bin
    {
        return CellsKeyAction::Accept;
    }
    if allow_month
        && ldim >= 0
        && derive == 0
        && src == SAGG_SRC_DIM
        && dim == ldim
        && (scale == 0 || scale == SIFT_AGG_SCALE_DATUM)
        && !has_bin
    {
        return CellsKeyAction::Accept;
    }
    if allow_month
        && kdim >= 0
        && derive == 0
        && src == SAGG_SRC_DIM
        && dim == kdim
        && (scale == 0 || scale == SIFT_AGG_SCALE_DATUM)
        && !has_bin
    {
        return CellsKeyAction::Accept;
    }
    if allow_month && derive == 0 && src == SAGG_SRC_DIM && dim == SIFT_AGG_JOINED_DIM && !has_bin {
        return CellsKeyAction::CheckJexpr;
    }
    if allow_month && derive > 0 && !has_bin {
        return CellsKeyAction::CheckDerive;
    }
    if allow_month && attr_key_ok && !has_bin {
        return CellsKeyAction::Accept;
    }
    CellsKeyAction::CheckMonthOrColDims
}

/// Maps `SiftAggValueRead` + `typid` to the PG jsonb cast function OID (`recordset.c`).
#[inline]
pub const fn recfn_value_cast_fn(vread: u32, typid: u32) -> u32 {
    match vread {
        SAGG_V_NUMERIC => F_NUMERIC_JSONB,
        SAGG_V_INT2 => F_INT2_JSONB,
        SAGG_V_INT4 => F_INT4_JSONB,
        SAGG_V_INT8 => F_INT8_JSONB,
        _ => match typid {
            INT2OID => F_INT2_JSONB,
            INT4OID => F_INT4_JSONB,
            INT8OID => F_INT8_JSONB,
            _ => F_FLOAT8_JSONB,
        },
    }
}

/// Maps a recordset column OID to its `SiftVecType` (`sift_agg_recfn_next`).
#[inline]
pub const fn recfn_col_vec_type(typid: u32, agg_cls: u32) -> u32 {
    use sift_abi::agg::{SAGG_C_F64, SAGG_C_TEXT};

    if typid == NUMERICOID {
        SVEC_DATUM
    } else if agg_cls == SAGG_C_F64 {
        SVEC_F64
    } else if agg_cls == SAGG_C_TEXT {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    }
}

/// Checks element/lookup base-type compatibility (`types_compatible` in `exists_lookup.c`).
#[inline]
pub const fn exists_types_compatible(
    fn_type: u32,
    fn_base: u32,
    lk_type: u32,
    lk_base: u32,
) -> bool {
    if fn_base != fn_type || lk_base != lk_type {
        return false;
    }
    let fn_int = matches!(fn_type, INT2OID | INT4OID | INT8OID);
    let lk_int = matches!(lk_type, INT2OID | INT4OID | INT8OID);
    let fn_txt = matches!(fn_type, TEXTOID | VARCHAROID);
    let lk_txt = matches!(lk_type, TEXTOID | VARCHAROID);
    let fn_flt = matches!(fn_type, FLOAT4OID | FLOAT8OID);
    let lk_flt = matches!(lk_type, FLOAT4OID | FLOAT8OID);
    (fn_int && lk_int)
        || (fn_txt && lk_txt)
        || (fn_flt && lk_flt)
        || (fn_type == BOOLOID && lk_type == BOOLOID)
}

/// Checks array element OID eligibility (`elem_type_ok` in `array_test.c`).
#[inline]
pub const fn array_elem_type_ok(typid: u32) -> bool {
    matches!(typid, TEXTOID | INT2OID | INT4OID | INT8OID)
}

/// Checks `test_dim_keys_ok` rcol attribute eligibility (`src/agg/unnest/test_dim.c`).
#[inline]
pub const fn test_dim_rcol_attr_ok(
    src: u32,
    jmember: i32,
    jint: bool,
    jleaf: i32,
    jtype: bool,
    is_json_vatt: bool,
    typid: u32,
) -> bool {
    src == SAGG_SRC_ATTR
        && jmember == 0
        && !jint
        && ((jleaf == 0 && !jtype && !is_json_vatt)
            || (jtype && typid == BOOLOID)
            || (jleaf > 0 && !jtype && typid == INT8OID))
}

/// Computes `tournament_rows` count (`src/agg/topn/node.c`): returns `Some(rows)` when valid.
#[inline]
pub const fn topn_tournament_rows(limit: i64, offset: i64, max_k: i64) -> Option<u64> {
    if limit < 0 || offset < 0 {
        return None;
    }
    let Some(sum) = limit.checked_add(offset) else {
        return None;
    };
    if sum > max_k {
        return None;
    }
    Some(if limit == 0 { 0 } else { sum as u64 })
}

/// Partitions `attnos` into key columns vs payload columns (`topn_sort_rows` in `topn/node.c`).
/// Returns `npayload`.
pub fn topn_partition_payload(
    attnos: &[i16],
    key_att: &[i16],
    keycol_out: &mut [i32],
    payload_out: &mut [i16],
    payload_pos_out: &mut [i32],
) -> usize {
    let nkeys = key_att.len();
    let mut npay = 0usize;
    for (i, &att) in attnos.iter().enumerate() {
        let k = key_att.iter().position(|&ka| ka == att).unwrap_or(nkeys);
        keycol_out[i] = (k + 1) as i32;
        if k == nkeys {
            payload_out[npay] = att;
            payload_pos_out[npay] = i as i32;
            npay += 1;
        }
    }
    npay
}

/// Computes `part_spec.groups_est` and `scan_spec.groups_est` (`sift_agg_par_engine_make`).
#[inline]
pub const fn par_groups_est_split(
    groups_est: u64,
    radix_nparts: u32,
    share: u64,
    scan_group_bytes: u64,
) -> (u64, u64) {
    let np = if radix_nparts > 0 {
        radix_nparts as u64
    } else {
        1
    };
    let part_est = groups_est / np;
    let cap = match share.checked_div(scan_group_bytes) {
        Some(c) => c,
        None => groups_est,
    };
    let scan_est = if groups_est < cap { groups_est } else { cap };
    (part_est, scan_est)
}
