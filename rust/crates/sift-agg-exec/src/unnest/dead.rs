//! Pure-Rust dead-LEFT dim classification, dead-lookup binding, recordset layout/tie-break,
//! and test-dim key validation (`src/agg/unnest/{cells_two_dead,recordset,test_dim}.c`).

use crate::agg_tail::SAGG_SRC_DIM;
use crate::unnest::plan::{SAGG_SRC_ATTR, SAGG_SRC_ELEM};
use sift_abi::agg::{SAGG_C_I32, SAGG_C_I64};
use sift_abi::pg::{
    BOOLOID, BPCHAROID, DATEOID, INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID, UUIDOID, VARCHAROID,
};

use crate::unnest::exists::ELEM_FN_EACH;
use crate::unnest::exists::ELEM_FN_MEMBERS;
use crate::unnest::plan::SAGG_J_INNER_EQUI;
use crate::unnest::plan::SAGG_J_LEFT_EQUI;
use crate::unnest::plan::SAGG_J_RANGE_SMALL;
use crate::unnest::plan::SAGG_J_SEMI_EQUI;

/// Per-dim metadata input to [`classify_two_filter_dims`].
#[derive(Copy, Clone, Debug, Default)]
pub struct TwoFilterDimMeta {
    pub mode: u32,
    pub nkeys: i32,
    pub npay: i32,
    pub ftype0_cls: u32,
    pub fatt0: i32,
    pub first_row: bool,
    pub probed: bool,
    pub has_on: bool,
    pub is_routed: bool,
    pub is_dead_candidate: bool,
    pub fact_probe_normal: bool,
    pub fact_probe_repeated: bool,
    pub _pad: u8,
}

/// Output of [`classify_two_filter_dims`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TwoFilterDimsResult {
    pub ok: bool,
    pub dead_left: i32,
    pub lookup_dims: u32,
}

/// Finds the first unguarded dead-LEFT dimension (`sift_agg_two_dead_left_dim`).
#[must_use]
pub fn find_dead_left_dim(ndims: usize, ok_mask: u32, guard_dims: &[u32]) -> i32 {
    let all_guards = guard_dims.iter().take(ndims).fold(0u32, |acc, &g| acc | g);
    for d in 0..ndims.min(32) {
        let bit = 1u32 << (d as u32);
        if (ok_mask & bit) != 0 && (all_guards & bit) == 0 {
            return d as i32;
        }
    }
    -1
}

/// Finds the first unused unguarded LEFT dimension (`sift_two_unused_left_dim`).
#[must_use]
pub fn find_unused_left_dim(
    key_raises: bool,
    ndims: usize,
    guard_dims: &[u32],
    eligible_mask: u32,
) -> i32 {
    if key_raises {
        return -1;
    }
    find_dead_left_dim(ndims, eligible_mask, guard_dims)
}

/// Classifies all inner star dimensions for two-level preagg planning
/// (`sift_agg_two_filter_dims_ok` in `src/agg/unnest/cells_two_dead.c`).
#[must_use]
pub fn classify_two_filter_dims(
    dims: &[TwoFilterDimMeta],
    unused_left_dim: i32,
) -> TwoFilterDimsResult {
    let mut has_range = false;
    let mut lookup_dims = 0u32;
    let mut dead_left = -1i32;

    for (d, dm) in dims.iter().enumerate() {
        let di = d as i32;
        let const_inner =
            (dm.mode == SAGG_J_INNER_EQUI || dm.mode == SAGG_J_SEMI_EQUI) && dm.nkeys == 0;
        let lookup = dm.mode == SAGG_J_INNER_EQUI
            && dm.npay > 0
            && (const_inner || dm.ftype0_cls == SAGG_C_I32 || dm.ftype0_cls == SAGG_C_I64);
        let routed = dm.is_routed && dm.npay == 0;

        if dead_left < 0 && (di == unused_left_dim || dm.is_dead_candidate) {
            dead_left = di;
            continue;
        }
        let fact_probe_ok = if lookup || routed {
            dm.fact_probe_repeated
        } else {
            dm.fact_probe_normal
        };
        if dm.first_row || dm.probed || (!const_inner && !fact_probe_ok) || dm.has_on {
            return TwoFilterDimsResult {
                ok: false,
                dead_left,
                lookup_dims: 0,
            };
        }
        if dm.mode == SAGG_J_RANGE_SMALL {
            if has_range || dm.fatt0 <= 0 {
                return TwoFilterDimsResult {
                    ok: false,
                    dead_left,
                    lookup_dims: 0,
                };
            }
            has_range = true;
        } else if (dm.mode == SAGG_J_INNER_EQUI || dm.mode == SAGG_J_SEMI_EQUI) && dm.npay == 0 {
            continue;
        } else if lookup {
            if d < 32 {
                lookup_dims |= 1u32 << (d as u32);
            }
        } else {
            return TwoFilterDimsResult {
                ok: false,
                dead_left,
                lookup_dims: 0,
            };
        }
    }
    TwoFilterDimsResult {
        ok: true,
        dead_left,
        lookup_dims,
    }
}

/// Checks whether a `jexpr` dim payload column is injective (`sift_two_jexpr_injective_dim_pay`).
#[inline]
#[must_use]
pub const fn jexpr_injective_col_ok(
    derive: i32,
    src: u32,
    dim: i32,
    slot: i32,
    typid: u32,
    lookup_dims: u32,
    max_pay: i32,
) -> bool {
    if derive != 0
        || src != SAGG_SRC_DIM
        || dim < 0
        || dim >= 32
        || ((lookup_dims >> (dim as u32)) & 1) == 0
        || slot < 0
        || slot >= max_pay
    {
        return false;
    }
    matches!(
        typid,
        TEXTOID
            | VARCHAROID
            | BPCHAROID
            | INT2OID
            | INT4OID
            | INT8OID
            | BOOLOID
            | DATEOID
            | UUIDOID
    )
}

fn lookup_attnum_in(slot: i16, slots: &[i16], attnums: &[i16]) -> i16 {
    for (&s, &a) in slots.iter().zip(attnums.iter()) {
        if s == slot {
            return a;
        }
    }
    0
}

#[derive(Debug)]
pub struct BindDeadLookupAttnumsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub key_mask: u32,
    pub nkeys: usize,
    pub npay: usize,
    pub dim_probed: bool,
    pub scan_parameterized: bool,
    pub scan_has_limit_one: bool,
    pub dim_kcol: &'a0 [i16],
    pub dim_pcol: &'a1 [i16],
    pub scan_key_slot: &'a2 [i16],
    pub scan_key_attnum: &'a3 [i16],
    pub scan_out_slot: &'a4 [i16],
    pub scan_out_attnum: &'a5 [i16],
    pub unique_keys: &'a6 [i32],
    pub bound_key_attnum: &'a7 mut [i16],
    pub bound_out_attnum: &'a8 mut [i16],
}
/// Binds dead-lookup key and payload attribute numbers (`sift_two_bind_dead_lookup_plan`).
#[must_use]
pub fn bind_dead_lookup_attnums(
    BindDeadLookupAttnumsArgs {
        key_mask,
        nkeys,
        npay,
        dim_probed,
        scan_parameterized,
        scan_has_limit_one,
        dim_kcol,
        dim_pcol,
        scan_key_slot,
        scan_key_attnum,
        scan_out_slot,
        scan_out_attnum,
        unique_keys,
        bound_key_attnum,
        bound_out_attnum,
    }: BindDeadLookupAttnumsArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    if nkeys > 31 || key_mask != ((1u32 << (nkeys as u32)) - 1) {
        return false;
    }
    if scan_parameterized != dim_probed || (scan_parameterized && !scan_has_limit_one) {
        return false;
    }
    if dim_kcol.len() < nkeys
        || bound_key_attnum.len() < nkeys
        || dim_pcol.len() < npay
        || bound_out_attnum.len() < npay
    {
        return false;
    }
    for k in 0..nkeys {
        let att = if scan_parameterized {
            lookup_attnum_in(dim_kcol[k], scan_key_slot, scan_key_attnum)
        } else {
            lookup_attnum_in(dim_kcol[k], scan_out_slot, scan_out_attnum)
        };
        if att == 0 || (!unique_keys.is_empty() && !unique_keys.contains(&i32::from(att))) {
            return false;
        }
        bound_key_attnum[k] = att;
    }
    for p in 0..npay {
        let att = lookup_attnum_in(dim_pcol[p], scan_out_slot, scan_out_attnum);
        if att == 0 {
            return false;
        }
        bound_out_attnum[p] = att;
    }
    true
}

/// Layout computed for `SiftAggRecFn` (`sift_agg_recfn_new` in `src/agg/unnest/recordset.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RecFnLayout {
    pub kind_slot: i32,
    pub desc_natts: i32,
    pub has_late: bool,
}

/// Computes `SiftAggRecFn` descriptor size, kind slot, and late-cast flag.
#[must_use]
pub fn compute_recfn_layout(
    fn_kind: u32,
    ncols: i32,
    ord_slot: i32,
    col_types: &[u32],
    col_kinds: &[bool],
) -> RecFnLayout {
    let n = (ncols.max(0) as usize)
        .min(col_types.len())
        .min(col_kinds.len());
    let mut kind_slot = -1i32;
    if fn_kind >= ELEM_FN_EACH {
        for (i, &is_kind) in col_kinds.iter().enumerate().take(n).skip(2) {
            if is_kind {
                kind_slot = i as i32;
            }
        }
    }
    let desc_natts = if fn_kind == ELEM_FN_MEMBERS {
        1
    } else if fn_kind >= ELEM_FN_EACH {
        2
    } else {
        ncols - if ord_slot >= 0 { 1 } else { 0 }
    };
    let mut has_late = false;
    if fn_kind == ELEM_FN_MEMBERS {
        for (c, &ty) in col_types.iter().enumerate().take(n) {
            if (c as i32) != ord_slot && ty != TEXTOID {
                has_late = true;
                break;
            }
        }
    }
    RecFnLayout {
        kind_slot,
        desc_natts,
        has_late,
    }
}

/// Checks whether a float8 value converted from `numeric` requires exact-ordering tie-breaking
/// against integer constants `|k| < 2^52` (`each_value` in `src/agg/unnest/recordset.c`).
#[inline]
#[must_use]
pub fn numeric_f8_needs_tiebreak(fv: f64) -> bool {
    fv.is_finite() && fv.abs() < ((1i64 << 52) as f64) && fv.floor() == fv
}

/// Nudges an inexact integer-valued float8 by 1 ULP in the direction of `cmp` (`> 0` => `+inf`,
/// `<= 0` => `-inf`), preserving exact ordering against integer constants `|k| < 2^52`.
#[inline]
#[must_use]
pub fn numeric_f8_tiebreak(fv: f64, cmp: i32) -> f64 {
    if cmp > 0 {
        fv.next_up()
    } else {
        fv.next_down()
    }
}

#[derive(Debug)]
pub struct TestDimOuterHeaderOkArgs {
    pub md: i32,
    pub nmain: i32,
    pub dim_rels_len: i32,
    pub mode: u32,
    pub first_row: bool,
    pub probed: bool,
    pub has_on: bool,
    pub nkeys: i32,
}
/// Checks whether an outer dimension `md` meets the header prerequisites for `test_dim_outer_ok`
/// (`src/agg/unnest/test_dim.c`).
#[inline]
#[must_use]
pub const fn test_dim_outer_header_ok(
    TestDimOuterHeaderOkArgs {
        md,
        nmain,
        dim_rels_len,
        mode,
        first_row,
        probed,
        has_on,
        nkeys,
    }: TestDimOuterHeaderOkArgs,
) -> bool {
    md >= 0
        && md < nmain
        && md < dim_rels_len
        && (mode == SAGG_J_INNER_EQUI || mode == SAGG_J_LEFT_EQUI)
        && !first_row
        && !probed
        && !has_on
        && nkeys > 0
}

#[derive(Debug)]
pub struct TestDimOuterKeyOkArgs {
    pub kx: i32,
    pub kres: i32,
    pub fsrc: u32,
    pub fatt: i32,
    pub fatt_is_json: bool,
    pub ftype: u32,
    pub has_relid: bool,
    pub kvarno: u32,
    pub kvarno_in_drel: bool,
}
/// Checks one key of `mxd` in `test_dim_outer_ok`.
#[inline]
#[must_use]
pub const fn test_dim_outer_key_ok(
    TestDimOuterKeyOkArgs {
        kx,
        kres,
        fsrc,
        fatt,
        fatt_is_json,
        ftype,
        has_relid,
        kvarno,
        kvarno_in_drel,
    }: TestDimOuterKeyOkArgs,
) -> bool {
    kx == 0
        && kres == 0
        && fsrc == SAGG_SRC_ATTR
        && fatt > 0
        && !fatt_is_json
        && ftype != JSONBOID
        && if has_relid {
            kvarno == 0
        } else {
            kvarno_in_drel
        }
}

/// Checks a non-expression key in `test_dim_keys_ok` (`src/agg/unnest/test_dim.c`).
/// Returns `0` = invalid, `1` = valid immediately, `2` = valid only if `test_dim_outer_ok(fdim)`.
#[inline]
#[must_use]
pub const fn test_dim_direct_key_status(
    fsrc: u32,
    fatt: i32,
    fatt_is_json: bool,
    ftype: u32,
    fdim: i32,
    td_dim: i32,
    cur_dim: i32,
) -> u8 {
    if fsrc == SAGG_SRC_ELEM {
        return 1;
    }
    if fsrc == SAGG_SRC_ATTR && fatt > 0 && !fatt_is_json && ftype != JSONBOID {
        return 1;
    }
    if fsrc == SAGG_SRC_DIM {
        if fdim >= td_dim && fdim < cur_dim {
            return 1;
        }
        return 2;
    }
    0
}
