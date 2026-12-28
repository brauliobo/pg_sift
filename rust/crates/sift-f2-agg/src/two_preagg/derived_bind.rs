//! Safe Rust cube binding, output matching, and month/day combining helpers
//! for `src/col/f2/agg/two_preagg_derived.c`.

use crate::preagg::source_rank::{preagg_dict_dim, preagg_month_dim, preagg_trunc_stride};
pub use crate::two_preagg::comp_exec::{
    STWO_AGG_BIN_COUNT, STWO_AGG_DIM_COUNT, STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_COL,
    STWO_AGG_ELEM_CNT_STAR, STWO_AGG_ELEM_MINMAX, STWO_AGG_ELEM_SUM, STWO_AGG_ELEM_SUM_AVG,
    STWO_AGG_FACT_AVG, STWO_AGG_FACT_NONNULL,
};

/// `SIFT_DERIVED_LEAF_BASE` from `src/col/f2/preagg/v2.h`.
pub const SIFT_DERIVED_LEAF_BASE: i32 = 0xFF00;
/// `SIFT_PCUBE_ELEMENTS` (`1 << 1`).
pub use sift_abi::format::SIFT_PCUBE_ELEMENTS;
/// `SIFT_PCUBE_KIND` (`SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST`).
pub use sift_abi::format::SIFT_PCUBE_KIND;
/// `SIFT_PCUBE_LIST` (`1 << 2`).
pub use sift_abi::format::SIFT_PCUBE_LIST;
/// `SIFT_PCUBE_PER_FACT` (`1 << 3`).
pub use sift_abi::format::SIFT_PCUBE_PER_FACT;
/// `SIFT_PAG_HAS_DIM_NULLS_ANY` (`1 << 6`).
pub const SIFT_PAG_HAS_DIM_NULLS_ANY: u32 = 1 << 6;

/// `SIFT_PDIM_DICT32` (`2`).
pub use sift_abi::format::SIFT_PDIM_DICT32;
/// `SIFT_PDIM_INT64` (`1`).
pub use sift_abi::format::SIFT_PDIM_INT64;
/// `SIFT_PDIM_NULLFLAG` (`3`).
pub use sift_abi::format::SIFT_PDIM_NULLFLAG;
/// `SIFT_PDIM_MONTH` (`4`).
pub const SIFT_PDIM_MONTH: u8 = 4;

/// `SIFT_PMEAS_F4` (`3`).
pub const SIFT_PMEAS_F4: u8 = 3;

/// `SVEC_I64` (`2`) and `SVEC_STRVIEW` (`7`) from `src/agg/vec.h`.
pub use sift_abi::agg::{SVEC_I64, SVEC_STRVIEW};

/// `SAGG_C_F64` (`3`) from `src/agg/planning.h`.
pub use sift_abi::agg::SAGG_C_F64;
/// `SAGG_SUM` (`2`) from `src/agg/engine.h`.
pub use sift_abi::agg::SAGG_SUM;

/// `SiftTwoAggSrc` discriminants from `src/agg/expr/pg.h`.
pub const STWO_AGG_FACT_COUNT: u8 = sift_abi::agg::FACT_COUNT as u8;
pub(crate) const STWO_AGG_GROUPING: u8 = 12;

/// Decodes a signed `int8` dead-lookup slot (`>= 0x80` -> `-1`).
#[inline]
pub const fn dead_slot(v: i8) -> i32 {
    let u = v as u8;
    if u >= 0x80 { -1 } else { u as i32 }
}

/// Finds the derived-list output index `d` matching dead-lookup payload `pay`.
#[inline]
pub fn output_for_pay(plan_out_attnum: &[i16], hdr_out_attnum: &[i16], pay: i32) -> i32 {
    if pay < 0 || (pay as usize) >= plan_out_attnum.len() {
        return -1;
    }
    let want = plan_out_attnum[pay as usize];
    for (d, &att) in hdr_out_attnum.iter().enumerate() {
        if want == att {
            return d as i32;
        }
    }
    -1
}

/// Finds the derived-list output index for element column `col`.
#[inline]
pub fn output_for_col(
    jexpr_elem_slot: &[i8],
    jexpr_dead_pay: &[i8],
    resid_dead_pay: &[i8],
    plan_out_attnum: &[i16],
    hdr_out_attnum: &[i16],
    col: usize,
) -> i32 {
    for (j, &es) in jexpr_elem_slot.iter().enumerate() {
        if i32::from(es) == col as i32 {
            let pay = jexpr_dead_pay.get(j).copied().map_or(-1, i32::from);
            return output_for_pay(plan_out_attnum, hdr_out_attnum, pay);
        }
    }
    let pay = resid_dead_pay.get(col).copied().map_or(-1, i32::from);
    output_for_pay(plan_out_attnum, hdr_out_attnum, pay)
}

#[derive(Debug)]
pub struct DerivedOutputsMatchArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7> {
    pub jexpr_elem_slot: &'a0 [i8],
    pub jexpr_dead_pay: &'a1 [i8],
    pub resid_dead_pay: &'a2 [i8],
    pub plan_out_attnum: &'a3 [i16],
    pub hdr_out_attnum: &'a4 [i16],
    pub hdr_raw_key_leaf: &'a5 [i32],
    pub raw_elem_cols: u64,
    pub elem_raw_leaf: &'a6 [i32],
    pub elem_phys_leaf: &'a7 [i32],
}
/// Verifies that every dead-lookup output referenced by `jexpr` or `resid` matches
/// the derived-list part header's `out_attnum` and `raw_key_leaf` (`outputs_match`).
pub fn derived_outputs_match(
    DerivedOutputsMatchArgs {
        jexpr_elem_slot,
        jexpr_dead_pay,
        resid_dead_pay,
        plan_out_attnum,
        hdr_out_attnum,
        hdr_raw_key_leaf,
        raw_elem_cols,
        elem_raw_leaf,
        elem_phys_leaf,
    }: DerivedOutputsMatchArgs<'_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    for (j, &es) in jexpr_elem_slot.iter().enumerate() {
        if es < 0 {
            continue;
        }
        let col = dead_slot(es);
        if col < 0 || (col as usize) >= elem_raw_leaf.len() {
            return false;
        }
        let cu = col as usize;
        let out = output_for_col(
            jexpr_elem_slot,
            jexpr_dead_pay,
            resid_dead_pay,
            plan_out_attnum,
            hdr_out_attnum,
            cu,
        );
        let pay = jexpr_dead_pay.get(j).copied().map_or(-1, dead_slot);
        if out < 0
            || pay < 0
            || plan_out_attnum.get(pay as usize) != hdr_out_attnum.get(out as usize)
            || elem_raw_leaf[cu] < 0
            || elem_phys_leaf.get(cu).copied().unwrap_or(-1)
                != hdr_raw_key_leaf.get(out as usize).copied().unwrap_or(-2)
        {
            return false;
        }
    }
    for (c, &raw_leaf) in elem_raw_leaf.iter().enumerate() {
        let out = output_for_col(
            jexpr_elem_slot,
            jexpr_dead_pay,
            resid_dead_pay,
            plan_out_attnum,
            hdr_out_attnum,
            c,
        );
        let pay = resid_dead_pay.get(c).copied().map_or(-1, dead_slot);
        if pay >= 0 && (out < 0 || output_for_pay(plan_out_attnum, hdr_out_attnum, pay) != out) {
            return false;
        }
        if out >= 0
            && (((raw_elem_cols >> (c as u32)) & 1) != 0
                || raw_leaf < 0
                || elem_phys_leaf.get(c).copied().unwrap_or(-1)
                    != hdr_raw_key_leaf.get(out as usize).copied().unwrap_or(-2))
        {
            return false;
        }
    }
    true
}

#[derive(Debug)]
pub struct DerivedListElemLeafArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub mapped: bool,
    pub raw_leaf: i32,
    pub phys_leaf: i32,
    pub jexpr_elem_slot: &'a0 [i8],
    pub jexpr_dead_pay: &'a1 [i8],
    pub resid_dead_pay: &'a2 [i8],
    pub plan_out_attnum: &'a3 [i16],
    pub hdr_out_attnum: &'a4 [i16],
    pub col: usize,
}
/// Resolves the physical or derived leaf id of element column `col`
/// (`sift_derived_list_elem_leaf`).
#[inline]
pub fn derived_list_elem_leaf(
    DerivedListElemLeafArgs {
        mapped,
        raw_leaf,
        phys_leaf,
        jexpr_elem_slot,
        jexpr_dead_pay,
        resid_dead_pay,
        plan_out_attnum,
        hdr_out_attnum,
        col,
    }: DerivedListElemLeafArgs<'_, '_, '_, '_, '_>,
) -> i32 {
    let out = if mapped {
        output_for_col(
            jexpr_elem_slot,
            jexpr_dead_pay,
            resid_dead_pay,
            plan_out_attnum,
            hdr_out_attnum,
            col,
        )
    } else {
        -1
    };
    if out >= 0 {
        SIFT_DERIVED_LEAF_BASE + out
    } else if raw_leaf >= 0 {
        phys_leaf
    } else {
        -1
    }
}

/// Finds a cube dimension matching `leaf`, or `-1` (`sift_agg_preagg_find_dim`).
#[inline]
pub fn find_cube_dim(dim_leaves: &[u16], leaf: i32) -> i32 {
    if leaf < 0 {
        return -1;
    }
    for (d, &dl) in dim_leaves.iter().enumerate() {
        if i32::from(dl) == leaf {
            return d as i32;
        }
    }
    -1
}

/// Finds a cube measure matching `leaf`, or `-1` (`sift_agg_preagg_find_meas`).
#[inline]
pub fn find_cube_meas(meas_leaves: &[u16], leaf: i32) -> i32 {
    if leaf < 0 {
        return -1;
    }
    for (m, &ml) in meas_leaves.iter().enumerate() {
        if i32::from(ml) == leaf {
            return m as i32;
        }
    }
    -1
}

/// Summary of one candidate cube for `bind_nn_check_cube`.
#[derive(Copy, Clone, Debug)]
pub struct NnCheckCubeCand<'a> {
    pub flags: u8,
    pub has_bytes: bool,
    pub dim_leaves: &'a [u16],
}

/// Selects a non-empty cube of `want_kind` that covers every column in `gran_nn_mask`
/// (`bind_nn_check_cube`). Returns `Some((cube_idx, dim_mask))`.
pub fn bind_nn_check_cube(
    part_flags: u32,
    want_kind: u8,
    gran_nn_mask: u64,
    elem_leaves: &[i32],
    cands: &[NnCheckCubeCand<'_>],
) -> Option<(usize, u16)> {
    if (part_flags & SIFT_PAG_HAS_DIM_NULLS_ANY) == 0 {
        return None;
    }
    for (k, cand) in cands.iter().enumerate() {
        if (cand.flags & SIFT_PCUBE_KIND) != want_kind || !cand.has_bytes {
            continue;
        }
        let mut mask = 0u16;
        let mut ok = true;
        let mut m = gran_nn_mask;
        while m != 0 {
            let c = m.trailing_zeros() as usize;
            m &= m - 1;
            let leaf = elem_leaves.get(c).copied().unwrap_or(-1);
            let d = find_cube_dim(cand.dim_leaves, leaf);
            if !(0..16).contains(&d) {
                ok = false;
                break;
            }
            mask |= 1u16 << (d as u32);
        }
        if ok {
            return Some((k, mask));
        }
    }
    None
}

/// Inputs for `bind_dims` pure dimension binding.
#[derive(Copy, Clone, Debug)]
pub struct BindDimsInput<'a> {
    pub is_map: bool,
    pub cd_flags: u8,
    pub dim_leaves: &'a [u16],
    pub dim_kinds: &'a [u8],
    pub dim_is_row_leaf: &'a [bool],
    pub inner_elem_dims: u64,
    pub elem_where_cols: u64,
    pub mapped_elem_where_cols: u64,
    pub mapped_notnull_elem_mask: u64,
    pub mapped_null_elem_mask: u64,
    pub elem_where_multi_cols: u64,
    pub mapped_elem_multi_in_cols: u64,
    pub eev_cols: u64,
    pub elem_leaves: &'a [i32],
    pub elem_vtypes: &'a [u32],
}

/// Result of `bind_dims` pure dimension binding.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BindDimsResult {
    pub key_dim: i32,
    pub nf_dim: i32,
    pub elem_only: bool,
    pub is_list: bool,
    pub reads_lookup: bool,
    pub gran_nn_mask: u64,
    pub nn_check_cube: i32,
    pub nn_check_dim_mask: u16,
}

/// Binds element dimensions and residual cube dimensions (`two_preagg_derived.c:bind_dims`).
pub fn bind_derived_dims(
    inp: &BindDimsInput<'_>,
    part_flags: u32,
    nn_cands: &[NnCheckCubeCand<'_>],
    cdim_out: &mut [i32],
) -> Option<BindDimsResult> {
    let want_kind = if inp.is_map {
        SIFT_PCUBE_ELEMENTS
    } else {
        SIFT_PCUBE_KIND
    };
    let must_dims = inp.inner_elem_dims
        | inp.elem_where_cols
        | inp.mapped_elem_where_cols
        | inp.mapped_null_elem_mask;
    let opt_nn_dims = inp.mapped_notnull_elem_mask & !must_dims;
    let non_single_dims = inp.elem_where_multi_cols
        | inp.mapped_elem_multi_in_cols
        | inp.mapped_notnull_elem_mask
        | inp.mapped_null_elem_mask;
    let req_dims = must_dims | opt_nn_dims;
    let nmust = must_dims.count_ones() as usize;

    if (inp.cd_flags & SIFT_PCUBE_KIND) != want_kind || inp.dim_leaves.len() < nmust {
        return None;
    }
    if (inp.eev_cols & !must_dims) != 0 {
        return None;
    }

    let mut elem_only = !inp.is_map && (inp.cd_flags & SIFT_PCUBE_PER_FACT) == 0;
    let mut gran_nn_mask = 0u64;
    let mut bound_mask = 0u32;

    let nel = inp
        .elem_leaves
        .len()
        .min(inp.elem_vtypes.len())
        .min(cdim_out.len());
    for (c, slot) in cdim_out.iter_mut().take(nel).enumerate() {
        *slot = -1;
        if ((req_dims >> (c as u32)) & 1) == 0 {
            continue;
        }
        let vt = inp.elem_vtypes[c];
        let want = if vt == SVEC_STRVIEW {
            SIFT_PDIM_DICT32
        } else {
            SIFT_PDIM_INT64
        };
        let d = find_cube_dim(inp.dim_leaves, inp.elem_leaves[c]);
        if d < 0 {
            if ((opt_nn_dims >> (c as u32)) & 1) != 0 {
                gran_nn_mask |= 1u64 << (c as u32);
                continue;
            }
            return None;
        }
        let du = d as usize;
        if inp.dim_kinds[du] != want || (vt != SVEC_STRVIEW && vt != SVEC_I64) {
            return None;
        }
        *slot = d;
        bound_mask |= 1u32 << (d as u32);
        if ((inp.inner_elem_dims >> (c as u32)) & 1) == 0
            && ((non_single_dims >> (c as u32)) & 1) != 0
        {
            elem_only = true;
        }
    }

    let (nn_check_cube, nn_check_dim_mask) = if gran_nn_mask != 0 {
        let (k, mask) = bind_nn_check_cube(
            part_flags,
            want_kind,
            gran_nn_mask,
            inp.elem_leaves,
            nn_cands,
        )?;
        (k as i32, mask)
    } else {
        (-1, 0)
    };

    let key_dim = if inp.is_map {
        find_cube_dim(
            inp.dim_leaves,
            inp.elem_leaves.first().copied().unwrap_or(-1),
        )
    } else {
        -1
    };

    let mut nf_dim = -1i32;
    let per_fact = (inp.cd_flags & SIFT_PCUBE_PER_FACT) != 0;
    for d in 0..inp.dim_leaves.len() {
        if ((bound_mask >> (d as u32)) & 1) != 0 {
            continue;
        }
        let kind = inp.dim_kinds[d];
        if kind == SIFT_PDIM_NULLFLAG && nf_dim < 0 {
            nf_dim = d as i32;
        } else if (kind == SIFT_PDIM_INT64
            || preagg_month_dim(kind)
            || preagg_trunc_stride(kind) != 0
            || preagg_dict_dim(kind))
            && (inp.is_map || per_fact)
            && inp.dim_is_row_leaf.get(d).copied().unwrap_or(false)
        {
            continue;
        } else if kind == SIFT_PDIM_INT64 || preagg_dict_dim(kind) {
            elem_only = true;
        } else {
            return None;
        }
    }

    let reads_lookup = (inp.inner_elem_dims
        | inp.mapped_elem_where_cols
        | inp.mapped_notnull_elem_mask
        | inp.mapped_null_elem_mask)
        != 0;
    Some(BindDimsResult {
        key_dim,
        nf_dim,
        elem_only,
        is_list: !inp.is_map,
        reads_lookup,
        gran_nn_mask,
        nn_check_cube,
        nn_check_dim_mask,
    })
}

/// Flattened descriptor for one aggregate in `bind_aggs` (`two_preagg_derived.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct BindAggItem {
    pub src: u8,
    pub outer_kind: u32,
    pub arg_cls: u32,
    pub ecol: i32,
    pub agg_fclause: i32,
    pub meas_phys_leaf: i32,
    pub bin_phys_leaf: i32,
    pub has_bin: bool,
    pub map_only_bin: bool,
    pub compiled_bin_ok: bool,
    pub compiled_bin_mask: u8,
}

#[derive(Debug)]
pub struct BindDerivedAggItemArgs<'a0, 'a1, 'a2, 'a3> {
    pub item: &'a0 BindAggItem,
    pub fact_agg_blocked: bool,
    pub elem_only: bool,
    pub is_list: bool,
    pub comp_cube: i32,
    pub enum_used: bool,
    pub nn_meas: i32,
    pub bin_meas: u8,
    pub cdim: &'a1 [i32],
    pub meas_leaves: &'a2 [u16],
    pub meas_kinds: &'a3 [u8],
}
/// Validates and binds one non-`STWO_AGG_DIST_ATTR` aggregate (`bind_aggs`).
/// Returns `Some((meas_idx, bin_mask))` on success, `None` if the cube cannot answer it.
pub fn bind_derived_agg_item(
    BindDerivedAggItemArgs {
        item,
        fact_agg_blocked,
        elem_only,
        is_list,
        comp_cube,
        enum_used,
        nn_meas,
        bin_meas,
        cdim,
        meas_leaves,
        meas_kinds,
    }: BindDerivedAggItemArgs<'_, '_, '_, '_>,
) -> Option<(i32, u8)> {
    let mut meas = -1i32;
    let mut bin_mask = 63u8;

    match item.src {
        STWO_AGG_FACT_COUNT => {
            if fact_agg_blocked {
                return None;
            }
        }
        STWO_AGG_GROUPING => {}
        STWO_AGG_ELEM_CNT_STAR => {
            if elem_only && item.outer_kind != SAGG_SUM {
                return None;
            }
            if item.agg_fclause > 0 && comp_cube < 0 && !enum_used {
                return None;
            }
        }
        STWO_AGG_DIM_COUNT => {
            if fact_agg_blocked
                || item.ecol < 0
                || cdim.get(item.ecol as usize).copied().unwrap_or(-1) < 0
            {
                return None;
            }
        }
        STWO_AGG_FACT_NONNULL => {
            if fact_agg_blocked {
                return None;
            }
            meas = find_cube_meas(meas_leaves, item.meas_phys_leaf);
            if meas < 0 {
                return None;
            }
        }
        STWO_AGG_ELEM_CNT_COL => {
            if elem_only && item.outer_kind != SAGG_SUM {
                return None;
            }
            meas = find_cube_meas(meas_leaves, item.meas_phys_leaf);
            if meas < 0 {
                return None;
            }
        }
        STWO_AGG_FACT_AVG => {
            if fact_agg_blocked {
                return None;
            }
            meas = find_cube_meas(meas_leaves, item.meas_phys_leaf);
            if meas < 0 {
                return None;
            }
            if !is_list && meas_kinds[meas as usize] < SIFT_PMEAS_F4 {
                return None;
            }
        }
        STWO_AGG_ELEM_SUM | STWO_AGG_ELEM_SUM_AVG | STWO_AGG_ELEM_MINMAX => {
            if fact_agg_blocked && item.src == STWO_AGG_ELEM_SUM_AVG {
                return None;
            }
            meas = find_cube_meas(meas_leaves, item.meas_phys_leaf);
            if meas < 0 {
                return None;
            }
            if (meas_kinds[meas as usize] >= SIFT_PMEAS_F4) != (item.arg_cls == SAGG_C_F64) {
                return None;
            }
        }
        STWO_AGG_BIN_COUNT => {
            if fact_agg_blocked {
                return None;
            }
            if !validate_bin_pred(
                item.map_only_bin,
                is_list,
                bin_meas,
                meas_leaves,
                item.bin_phys_leaf,
                item.compiled_bin_ok,
            ) {
                return None;
            }
            bin_mask = item.compiled_bin_mask;
            if nn_meas >= 0 {
                bin_mask &= 31;
            }
        }
        STWO_AGG_DIST_ATTR => {
            if fact_agg_blocked && item.has_bin {
                return None;
            }
            if item.has_bin {
                if !validate_bin_pred(
                    item.map_only_bin,
                    is_list,
                    bin_meas,
                    meas_leaves,
                    item.bin_phys_leaf,
                    item.compiled_bin_ok,
                ) {
                    return None;
                }
                bin_mask = item.compiled_bin_mask;
            }
            if nn_meas >= 0 {
                bin_mask &= 31;
            }
        }
        _ => return None,
    }
    Some((meas, bin_mask))
}

#[inline]
fn validate_bin_pred(
    map_only_bin: bool,
    is_list: bool,
    bin_meas: u8,
    meas_leaves: &[u16],
    bin_phys_leaf: i32,
    compiled_bin_ok: bool,
) -> bool {
    if (map_only_bin && is_list) || bin_meas == 0 || !compiled_bin_ok {
        return false;
    }
    let idx = (bin_meas - 1) as usize;
    meas_leaves
        .get(idx)
        .is_some_and(|&ml| i32::from(ml) == bin_phys_leaf)
}

/// Checks whether a cube's calendar grain makes it unusable for the query's `month_leaf`
/// (`two_preagg_derived.c:cal_grain_unusable`).
#[inline]
pub fn cal_grain_unusable(
    month_leaf: i32,
    month_phys: i32,
    month_key_dim: i32,
    has_gd: bool,
    dim_leaves: &[u16],
    dim_kinds: &[u8],
) -> bool {
    if month_leaf < 0 || month_key_dim >= 0 {
        return false;
    }
    if !has_gd {
        return true;
    }
    if month_phys < 0 {
        return false;
    }
    dim_leaves.iter().zip(dim_kinds.iter()).any(|(&dl, &dk)| {
        i32::from(dl) == month_phys && (dk == SIFT_PDIM_MONTH || preagg_trunc_stride(dk) != 0)
    })
}

/// One date sub-span in a combined month + day preagg scan.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct MonthDaySubSpan {
    pub lo: i32,
    pub hi: i32,
    pub want_month: bool,
}

/// Builds the 1..=3 `(lo, hi, want_month)` spans for `two_try_combine_month_day`.
#[inline]
pub fn build_month_day_spans(
    interior_lo: i32,
    interior_hi: i32,
    boundary_lo: &[i32],
    boundary_hi: &[i32],
) -> ([MonthDaySubSpan; 3], usize) {
    let mut spans = [MonthDaySubSpan::default(); 3];
    spans[0] = MonthDaySubSpan {
        lo: interior_lo,
        hi: interior_hi,
        want_month: true,
    };
    let mut n = 1usize;
    let nb = boundary_lo.len().min(boundary_hi.len()).min(2);
    for i in 0..nb {
        spans[n] = MonthDaySubSpan {
            lo: boundary_lo[i],
            hi: boundary_hi[i],
            want_month: false,
        };
        n += 1;
    }
    (spans, n)
}

/// Checks whether a part without any matching cube represents a permanent schema
/// incompatibility (`two_preagg_derived.c:bind_payload`).
#[inline]
pub fn check_derived_schema_incompat(
    outer_dims: u64,
    elem_raw_leaf: &[i32],
    elem_phys_leaf: &[i32],
) -> bool {
    let n = elem_raw_leaf.len().min(elem_phys_leaf.len());
    for c in 0..n {
        if ((outer_dims >> (c as u32)) & 1) != 0 && elem_raw_leaf[c] >= 0 && elem_phys_leaf[c] < 0 {
            return false;
        }
    }
    true
}
