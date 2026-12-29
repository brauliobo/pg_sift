//! Safe Rust algorithms for `map_preagg_contract.c`, `map_preagg_emit.c`, and `map_preagg_bind.c`
//! (`#![forbid(unsafe_code)]`).

use crate::map_preagg::emit_cost::{
    PreopenCubeEstInput, cube_dims_superset, preopen_estimate_cells,
};
use crate::map_preagg::kmap::{cube_has_dist_leaf, i64_zone_slice};
pub use crate::two_preagg::derived_bind::SIFT_PMEAS_F4;

pub use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_KIND,
    SIFT_PCUBE_PER_FACT,
};

pub use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};

pub use sift_abi::agg::{
    SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_ROWS, SAGG_COUNT_STAR, SAGG_GROUPING,
};

pub use sift_abi::agg::{
    SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT,
};
pub const SAGG_SRC_ELEM: u32 = 2;

/// Pure Rust equivalent of `sift_agg_class` (`src/agg/engine.h`).
#[inline]
pub const fn agg_class_for_oid(typid: u32) -> u32 {
    match typid {
        21 | 23 | 1082 => SAGG_C_I32,          // INT2OID, INT4OID, DATEOID
        20 | 1114 | 1184 | 1700 => SAGG_C_I64, // INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, NUMERICOID
        700 | 701 => SAGG_C_F64,               // FLOAT4OID, FLOAT8OID
        16 => SAGG_C_BOOL,                     // BOOLOID
        25 | 1043 => SAGG_C_TEXT,              // TEXTOID, VARCHAROID
        _ => SAGG_C_NONE,
    }
}

pub const SPO_EQ: u32 = 0;
pub const SPO_NE: u32 = 1;
pub const SPO_LT: u32 = 2;
pub const SPO_LE: u32 = 3;
pub const SPO_GT: u32 = 4;
pub const SPO_GE: u32 = 5;
pub const SPO_IS_NULL: u32 = 7;
pub const SPO_NOT_NULL: u32 = 8;

pub const SPK_INT: u32 = 0;
pub const SPK_F64: u32 = 1;

pub const AGG_REFUSE_DERIVED_SHAPE: u32 = 23;
pub const AGG_REFUSE_NO_MATCHING_CUBE: u32 = 24;

/// Flat descriptor of one aggregate call for cube-contract validation (`plan_cube_matches_map`).
#[derive(Copy, Clone, Debug)]
pub struct PlanMapAgg {
    pub kind: u32,
    pub arg_src: u32,
    pub arg_slot: i32,
    pub arg_cls: u32,
    pub dist_leaf: i32,
    pub fclause: i32,
    pub dist_nn_slot: i32,
}

/// Cube layout slice for contract validation (`plan_cube_matches_map`).
#[derive(Copy, Clone, Debug)]
pub struct PlanCubeInfo<'a> {
    pub flags: u8,
    pub ndims: usize,
    pub nmeasures: usize,
    pub ndistinct: usize,
    pub bin_meas: u8,
    pub dim_leaf: &'a [u16],
    pub dim_kind: &'a [u8],
    pub meas_leaf: &'a [u16],
    pub meas_kind: &'a [u8],
    pub dist_leaf: &'a [u16],
}

impl PlanCubeInfo<'_> {
    #[inline]
    pub fn find_dim(&self, leaf: i32) -> i32 {
        if leaf < 0 {
            return -1;
        }
        for d in 0..self.ndims.min(self.dim_leaf.len()) {
            if i32::from(self.dim_leaf[d]) == leaf {
                return d as i32;
            }
        }
        -1
    }

    #[inline]
    pub(crate) fn find_meas(&self, leaf: i32) -> i32 {
        if leaf < 0 {
            return -1;
        }
        for m in 0..self.nmeasures.min(self.meas_leaf.len()) {
            if i32::from(self.meas_leaf[m]) == leaf {
                return m as i32;
            }
        }
        -1
    }

    #[inline]
    pub(crate) fn bin_covers_leaf(&self, leaf: i32) -> bool {
        if self.bin_meas == 0 || leaf < 0 {
            return false;
        }
        let idx = usize::from(self.bin_meas - 1);
        idx < self.nmeasures && idx < self.meas_leaf.len() && i32::from(self.meas_leaf[idx]) == leaf
    }
}

/// Checks whether a candidate cube matches all map/element dimensions, not-null column,
/// and aggregates (`plan_cube_matches_map` core after AST/calendar checks).
pub fn plan_cube_matches_map_core(
    cd: &PlanCubeInfo<'_>,
    want_kind: u8,
    elem_leaves: &[i32],
    dims_mask: u64,
    fonly_mask: u64,
    nn_col: i32,
    aggs: &[PlanMapAgg],
) -> bool {
    let is_map = want_kind == SIFT_PCUBE_ELEMENTS;
    let mut bcol = -1i32;
    for (c, &leaf) in elem_leaves.iter().enumerate() {
        if c >= 64 || ((dims_mask >> c) & 1) == 0 {
            continue;
        }
        if cd.find_dim(leaf) >= 0 {
            continue;
        }
        if ((fonly_mask >> c) & 1) != 0 && bcol < 0 && cd.bin_covers_leaf(leaf) {
            bcol = c as i32;
            continue;
        }
        return false;
    }
    let has_count_rows = aggs.iter().any(|a| a.kind == SAGG_COUNT_ROWS);
    if is_map && has_count_rows {
        let leaf0 = elem_leaves.first().copied().unwrap_or(-1);
        let kdim = cd.find_dim(leaf0);
        if kdim < 0 || cd.dim_kind.get(kdim as usize).copied() != Some(SIFT_PDIM_DICT32) {
            return false;
        }
    }
    if nn_col >= 0 {
        let leaf = elem_leaves.get(nn_col as usize).copied().unwrap_or(-1);
        if cd.find_dim(leaf) < 0 && cd.find_meas(leaf) < 0 {
            return false;
        }
    }
    for a in aggs {
        if a.kind == SAGG_COUNT_STAR || a.kind == SAGG_GROUPING || a.kind == SAGG_COUNT_ROWS {
            continue;
        }
        if a.kind == SAGG_COUNT_DISTINCT {
            if !cube_has_dist_leaf(
                a.dist_leaf,
                &cd.dim_leaf[..cd.ndims.min(cd.dim_leaf.len())],
                &cd.dist_leaf[..cd.ndistinct.min(cd.dist_leaf.len())],
            ) {
                return false;
            }
            if a.fclause > 0 && a.dist_nn_slot >= 0 {
                let nn_leaf = elem_leaves
                    .get(a.dist_nn_slot as usize)
                    .copied()
                    .unwrap_or(-1);
                if !cd.bin_covers_leaf(nn_leaf)
                    && (cd.find_dim(a.dist_leaf) < 0 || cd.find_meas(nn_leaf) < 0)
                {
                    return false;
                }
            }
            continue;
        }
        if a.arg_src != SAGG_SRC_ELEM
            || a.arg_slot < 0
            || (a.arg_slot as usize) >= elem_leaves.len()
        {
            return false;
        }
        let eleaf = elem_leaves[a.arg_slot as usize];
        if a.kind == SAGG_COUNT && cd.find_dim(eleaf) >= 0 {
            continue;
        }
        let mi = cd.find_meas(eleaf);
        if mi < 0 {
            return false;
        }
        let is_float_meas = cd.meas_kind.get(mi as usize).copied().unwrap_or(0) >= SIFT_PMEAS_F4;
        if a.kind != SAGG_COUNT && is_float_meas != (a.arg_cls == SAGG_C_F64) {
            return false;
        }
    }
    true
}

/// Checks whether a cube is eligible for `SIFT_PCUBE_ELEM_ENUM` fast path (`enum_cube_ready`).
pub fn enum_cube_ready(cd_flags: u8, cd_bin_meas: u8, nn_col: i32, nn_meas: i32) -> Option<bool> {
    if (cd_flags & SIFT_PCUBE_ELEM_ENUM) == 0 || (cd_flags & SIFT_PCUBE_PER_FACT) == 0 {
        return None;
    }
    if nn_col >= 0 {
        if nn_meas < 0
            || (cd_flags & SIFT_PCUBE_ELEM_ENUM_NN) == 0
            || i32::from(cd_bin_meas) != nn_meas + 1
        {
            return None;
        }
        return Some(true);
    }
    Some(false)
}

/// Computes the 6-bit bin mask for a `FILTER` / `WHERE` predicate (`map_preagg_bind.c:bin_pred_mask`).
pub fn bin_pred_mask(
    op: u32,
    pred_kind: u32,
    pred_i: i64,
    pred_f: f64,
    bin_meas_is_f4_plus: bool,
    bin_cut: [f64; 2],
) -> Option<u8> {
    if op == SPO_IS_NULL {
        return Some(0x20);
    }
    if op == SPO_NOT_NULL {
        return Some(0x1F);
    }
    let f8 = pred_kind == SPK_F64;
    if op > SPO_GE || f8 != bin_meas_is_f4_plus || (!f8 && pred_kind != SPK_INT) {
        return None;
    }
    let ci = if f8 {
        if pred_f == bin_cut[0] {
            0
        } else if pred_f == bin_cut[1] {
            1
        } else {
            return None;
        }
    } else if pred_i == (bin_cut[0] as i64) {
        0
    } else if pred_i == (bin_cut[1] as i64) {
        1
    } else {
        return None;
    };
    let mask = match op {
        SPO_LT => {
            if ci == 0 {
                0x01
            } else {
                0x07
            }
        }
        SPO_LE => {
            if ci == 0 {
                0x03
            } else {
                0x0F
            }
        }
        SPO_EQ => {
            if ci == 0 {
                0x02
            } else {
                0x08
            }
        }
        SPO_NE => {
            if ci == 0 {
                0x1D
            } else {
                0x17
            }
        }
        SPO_GT => {
            if ci == 0 {
                0x1C
            } else {
                0x10
            }
        }
        SPO_GE => {
            if ci == 0 {
                0x1E
            } else {
                0x18
            }
        }
        _ => return None,
    };
    Some(mask)
}

/// Validates bin-eligible aggregates and maps `COUNT(bin_meas)` -> `MAP_BIN_COUNT` (`bin_aggs`).
pub fn validate_bin_aggs(
    agg_kinds: &[u32],
    agg_fclause: &[i32],
    bin_meas_idx: i32,
    map_bin_count: i32,
    read_mask: u64,
    meas: &mut [i32],
) -> bool {
    let n = agg_kinds.len().min(agg_fclause.len()).min(meas.len());
    for j in 0..n {
        if agg_kinds[j] == SAGG_COUNT && meas[j] == bin_meas_idx {
            meas[j] = map_bin_count;
        }
        let fc = agg_fclause[j];
        if fc > 0
            && fc <= 64
            && ((read_mask >> (fc - 1)) & 1) != 0
            && meas[j] >= 0
            && meas[j] != map_bin_count
        {
            return false;
        }
    }
    true
}

/// Computes per-aggregate 6-bit bin masks when `bin_direct` is active (`bind_bins`).
pub fn compute_bin_direct_masks(
    agg_fclause: &[i32],
    clause_mask: &[u8],
    where_mask: u8,
    meas: &[i32],
    map_bin_count: i32,
    has_nn_meas: bool,
    out: &mut [u8],
) {
    let n = agg_fclause.len().min(meas.len()).min(out.len());
    for j in 0..n {
        let fc = agg_fclause[j];
        let base = if fc > 0 && ((fc - 1) as usize) < clause_mask.len() {
            clause_mask[(fc - 1) as usize]
        } else {
            0x3F
        };
        let mut mask = base & where_mask;
        if meas[j] == map_bin_count || has_nn_meas {
            mask &= 0x1F;
        }
        out[j] = mask;
    }
}

/// Evaluates whether a stored candidate is dominated by previously budget-rejected cubes
/// (`sift_agg_map_budget_dominated`).
pub fn budget_dominated_eval(
    sup_cubes: &[PlanCubeInfo<'_>],
    rej_sub_cubes: &[PlanCubeInfo<'_>],
    pred_cols: &[i32],
) -> bool {
    if sup_cubes.is_empty() {
        return false;
    }
    for sup in sup_cubes {
        let mut dom = false;
        for sub in rej_sub_cubes {
            if !cube_dims_superset(
                sup.flags,
                &sup.dim_leaf[..sup.ndims.min(sup.dim_leaf.len())],
                &sup.dim_kind[..sup.ndims.min(sup.dim_kind.len())],
                sub.flags,
                &sub.dim_leaf[..sub.ndims.min(sub.dim_leaf.len())],
                &sub.dim_kind[..sub.ndims.min(sub.dim_kind.len())],
            ) {
                continue;
            }
            let mut extra_pred = false;
            for &col in pred_cols {
                if sub.find_dim(col) < 0 && sup.find_dim(col) >= 0 {
                    extra_pred = true;
                    break;
                }
            }
            if !extra_pred {
                dom = true;
                break;
            }
        }
        if !dom {
            return false;
        }
    }
    true
}

/// Pure hull/key fraction computation for `sift_agg_map_preopen_budget_rejects`.
#[derive(Copy, Clone, Debug, Default)]
pub struct PreopenMemZoneOut {
    pub empty_slice: bool,
    pub all_match: bool,
    pub in_zone_keys: u32,
    pub hull_frac: f64,
    pub key_frac: f64,
}

#[derive(Debug)]
pub struct PreopenMemZoneEvalArgs<'a0> {
    pub zmin: i64,
    pub zmax: i64,
    pub znnull: u32,
    pub mem_min: i64,
    pub mem_max: i64,
    pub mem_nkeys: u32,
    pub exact_vals: Option<&'a0 [i64]>,
    pub in_ov: Option<(i64, i64)>,
}
pub fn preopen_mem_zone_eval(
    PreopenMemZoneEvalArgs {
        zmin,
        zmax,
        znnull,
        mem_min,
        mem_max,
        mem_nkeys,
        exact_vals,
        in_ov,
    }: PreopenMemZoneEvalArgs<'_>,
) -> PreopenMemZoneOut {
    let mut ov_lo = zmin.max(mem_min);
    let mut ov_hi = zmax.min(mem_max);
    let gspan = (zmax as f64 - zmin as f64) + 1.0;
    let zspan_u64 = (zmax.wrapping_sub(zmin) as u64).wrapping_add(1);
    let mut in_zone_keys = 0u32;
    let all_keys_match;

    if let Some(evals) = exact_vals {
        let (first, cnt) = i64_zone_slice(evals, zmin, zmax);
        if cnt == 0 {
            return PreopenMemZoneOut {
                empty_slice: true,
                ..Default::default()
            };
        }
        ov_lo = evals[first as usize];
        ov_hi = evals[(first + cnt - 1) as usize];
        in_zone_keys = cnt;
        all_keys_match = u64::from(cnt) >= zspan_u64;
    } else {
        if let Some((ilo, ihi)) = in_ov {
            ov_lo = ilo;
            ov_hi = ihi;
        }
        all_keys_match = u64::from(mem_nkeys) >= zspan_u64;
    }

    if znnull == 0 && ov_lo <= zmin && ov_hi >= zmax && all_keys_match {
        return PreopenMemZoneOut {
            empty_slice: false,
            all_match: true,
            in_zone_keys,
            hull_frac: 0.0,
            key_frac: 0.0,
        };
    }
    let mut hull_frac = 0.0;
    let mut key_frac = 0.0;
    if ov_hi >= ov_lo && gspan > 0.0 {
        hull_frac = (((ov_hi as f64 - ov_lo as f64) + 1.0) / gspan).min(1.0);
        if in_zone_keys > 0 {
            key_frac = (f64::from(in_zone_keys) / gspan).min(1.0);
        } else if mem_nkeys > 0 {
            key_frac = (f64::from(mem_nkeys) / gspan).min(1.0);
        }
    }
    PreopenMemZoneOut {
        empty_slice: false,
        all_match: false,
        in_zone_keys,
        hull_frac,
        key_frac,
    }
}

#[derive(Debug)]
pub struct PreopenEstimateCubePrunedArgs<'a0> {
    pub ncells: u32,
    pub min_block_cells: u32,
    pub bmask: u16,
    pub zall: u16,
    pub prunable_dim_mask: u16,
    pub dim0_is_int64: bool,
    pub ndims: usize,
    pub rd: i32,
    pub ld: i32,
    pub in_zone_keys: u32,
    pub hull_frac: f64,
    pub key_frac: f64,
    pub time_frac: f64,
    pub match_frac: f64,
    pub vec_len: u32,
    pub d0_zone: Option<(i64, i64)>,
    pub d0_ov: bool,
    pub dim_ov: &'a0 [bool],
}
/// Evaluates whether secondary dimensions lose SoA block pruning due to overlapping zones
/// and runs `preopen_estimate_cells`.
pub fn preopen_estimate_cube_pruned(
    PreopenEstimateCubePrunedArgs {
        ncells,
        min_block_cells,
        bmask,
        zall,
        prunable_dim_mask,
        dim0_is_int64,
        ndims,
        rd,
        ld,
        in_zone_keys,
        hull_frac,
        key_frac,
        time_frac,
        match_frac,
        vec_len,
        d0_zone,
        d0_ov,
        dim_ov,
    }: PreopenEstimateCubePrunedArgs<'_>,
) -> (f64, bool, f64) {
    let mut eff_prunable = (bmask & !zall) & prunable_dim_mask;
    if (eff_prunable & !1u16) != 0
        && (prunable_dim_mask & 1u16) != 0
        && dim0_is_int64
        && ((eff_prunable & 1u16) == 0 || (ld == 0 && hull_frac > 0.0))
        && let Some((z0_min, z0_max)) = d0_zone
    {
        let est_blocks = ncells.checked_div(min_block_cells).unwrap_or(1).max(1);
        if (z0_max.wrapping_sub(z0_min) as u64) >= u64::from((est_blocks / 2).max(1)) {
            for d in 1..ndims.min(16) {
                if d as i32 != rd
                    && ((eff_prunable >> d) & 1) != 0
                    && (d0_ov || dim_ov.get(d).copied().unwrap_or(false))
                {
                    eff_prunable &= !(1u16 << d);
                }
            }
        }
    }
    let out = preopen_estimate_cells(PreopenCubeEstInput {
        ncells,
        min_block_cells,
        eff_prunable,
        rd,
        ld,
        in_zone_keys,
        hull_frac,
        key_frac,
        time_frac,
        match_frac,
        vec_len,
    });
    (out.est_cells, out.all_blocks, out.cube_tf)
}

/// Selects the best map cube by `(time_grain, cost)` (`sift_agg_map_preagg_plan_match`).
pub fn select_best_plan_cube(
    matched: &[bool],
    refuses: &[u32],
    grains: &[u8],
    costs: &[f64],
) -> Result<usize, u32> {
    let n = matched
        .len()
        .min(refuses.len())
        .min(grains.len())
        .min(costs.len());
    let mut best: Option<(usize, u8, f64)> = None;
    let mut saw_no_cube = false;
    for k in 0..n {
        if !matched[k] {
            if refuses[k] == AGG_REFUSE_NO_MATCHING_CUBE {
                saw_no_cube = true;
            }
            continue;
        }
        let replace = match best {
            None => true,
            Some((_, bg, bc)) => grains[k] < bg || (grains[k] == bg && costs[k] < bc),
        };
        if replace {
            best = Some((k, grains[k], costs[k]));
        }
    }
    match best {
        Some((k, _, _)) => Ok(k),
        None => Err(if saw_no_cube {
            AGG_REFUSE_NO_MATCHING_CUBE
        } else {
            AGG_REFUSE_DERIVED_SHAPE
        }),
    }
}

pub use sift_abi::format::SIFT_PDIM_IMAGE32;
pub(crate) const SIFT_PREAGG_RAW_ELEM_WORK: f64 = 1.6;
pub(crate) const SIFT_PREAGG_CELL_DECODE_SCALE: f64 = 3.75;
pub(crate) const SIFT_PREAGG_FILTERED_CELL_SHARE: f64 = 0.28;
pub(crate) const SIFT_PREAGG_RAW_ROW_WORK: f64 = 2.45;

/// Matches `sift_preagg_elem_cube_per_cell` in `preagg_lattice.h`, counting only
/// projected/bound dimensions selected in `dim_mask`.
pub fn elem_cube_per_cell_masked(
    ndims: usize,
    dim_kind: &[u8],
    dim_mask: u16,
    has_dist: bool,
) -> f64 {
    let n = ndims.min(dim_kind.len()).min(16);
    let mut active = 0usize;
    let mut per_cell = 0.75;
    if has_dist {
        per_cell += 0.10;
    }
    for (d, &dk) in dim_kind[..n].iter().enumerate() {
        if ((dim_mask >> d) & 1) == 0 {
            continue;
        }
        active += 1;
        if dk == SIFT_PDIM_DICT32 || dk == SIFT_PDIM_IMAGE32 {
            per_cell += 0.05;
        }
    }
    per_cell += 0.10 * (active.max(1) as f64);
    per_cell * SIFT_PREAGG_CELL_DECODE_SCALE
}

/// Matches `sift_preagg_elem_cube_per_cell` in `preagg_lattice.h`.
pub fn elem_cube_per_cell(ndims: usize, dim_kind: &[u8], has_dist: bool) -> f64 {
    let mut per_cell = 0.75 + 0.10 * (ndims.max(1) as f64);
    if has_dist {
        per_cell += 0.10;
    }
    for &dk in &dim_kind[..ndims.min(dim_kind.len())] {
        if dk == SIFT_PDIM_DICT32 || dk == SIFT_PDIM_IMAGE32 {
            per_cell += 0.05;
        }
    }
    per_cell * SIFT_PREAGG_CELL_DECODE_SCALE
}

/// Matches `sift_preagg_elem_raw_budget` in `preagg_lattice.h`.
pub fn elem_raw_budget(base_rows: u64, match_frac: f64, row_elems: f64) -> f64 {
    let rows = base_rows as f64;
    let frac = match_frac.clamp(0.01, 1.0);
    rows * (1.0 - frac) * SIFT_PREAGG_RAW_ROW_WORK
        + rows * frac * row_elems * SIFT_PREAGG_RAW_ELEM_WORK
}

/// Matches `sift_preagg_elem_live_probe_work` in `preagg_lattice.h`.
pub fn elem_live_probe_work(base_rows: u64, has_live_rows: bool) -> f64 {
    if has_live_rows {
        (base_rows as f64) * 0.25
    } else {
        0.0
    }
}

#[derive(Debug)]
pub struct ElemWorkEstArgs<'a0> {
    pub ndims: usize,
    pub dim_kind: &'a0 [u8],
    pub base_rows: u64,
    pub match_frac: f64,
    pub row_elems: f64,
    pub kept_cells: f64,
    pub matched_cells: Option<f64>,
    pub has_dist: bool,
}

fn elem_work_est_with_per_cell(
    per_cell: f64,
    base_rows: u64,
    match_frac: f64,
    row_elems: f64,
    kept_cells: f64,
    matched_cells: Option<f64>,
) -> (f64, bool) {
    let raw_budget = elem_raw_budget(base_rows, match_frac, row_elems);
    let cell_work = match matched_cells {
        Some(mc) => {
            let matched = kept_cells.min(mc);
            matched * per_cell + (kept_cells - matched) * per_cell * SIFT_PREAGG_FILTERED_CELL_SHARE
        }
        None => kept_cells * per_cell,
    };
    let exceeds_raw = kept_cells >= 64.0 && raw_budget > 0.0 && cell_work >= raw_budget;
    (cell_work, exceeds_raw)
}

/// Matches `sift_preagg_elem_work_est` / `sift_preagg_elem_filtered_work_est`,
/// costing only dimensions selected in `dim_mask`.
pub fn elem_work_est_masked(
    ElemWorkEstArgs {
        ndims,
        dim_kind,
        base_rows,
        match_frac,
        row_elems,
        kept_cells,
        matched_cells,
        has_dist,
    }: ElemWorkEstArgs<'_>,
    dim_mask: u16,
) -> (f64, bool) {
    let per_cell = elem_cube_per_cell_masked(ndims, dim_kind, dim_mask, has_dist);
    elem_work_est_with_per_cell(
        per_cell,
        base_rows,
        match_frac,
        row_elems,
        kept_cells,
        matched_cells,
    )
}

/// Matches `sift_preagg_elem_work_est` / `sift_preagg_elem_filtered_work_est`.
pub fn elem_work_est(
    ElemWorkEstArgs {
        ndims,
        dim_kind,
        base_rows,
        match_frac,
        row_elems,
        kept_cells,
        matched_cells,
        has_dist,
    }: ElemWorkEstArgs<'_>,
) -> (f64, bool) {
    let per_cell = elem_cube_per_cell(ndims, dim_kind, has_dist);
    elem_work_est_with_per_cell(
        per_cell,
        base_rows,
        match_frac,
        row_elems,
        kept_cells,
        matched_cells,
    )
}

/// Matches `sift_preagg_elem_cube_beats_raw` in `preagg_lattice.h`, costing only
/// dimensions selected in `dim_mask`.
pub fn elem_cube_beats_raw_masked(
    ndims: usize,
    dim_kind: &[u8],
    dim_mask: u16,
    ncells: u32,
    total_elems: u64,
    base_rows: u64,
    has_dist: bool,
) -> bool {
    let elems = (if total_elems > 0 {
        total_elems
    } else {
        base_rows
    }) as f64;
    if ncells < 64 || elems <= 0.0 {
        return true;
    }
    f64::from(ncells) * elem_cube_per_cell_masked(ndims, dim_kind, dim_mask, has_dist)
        < elems * SIFT_PREAGG_RAW_ELEM_WORK
}

/// Matches `sift_preagg_elem_cube_beats_raw` in `preagg_lattice.h`.
pub fn elem_cube_beats_raw(
    ndims: usize,
    dim_kind: &[u8],
    ncells: u32,
    total_elems: u64,
    base_rows: u64,
    has_dist: bool,
) -> bool {
    let elems = (if total_elems > 0 {
        total_elems
    } else {
        base_rows
    }) as f64;
    if ncells < 64 || elems <= 0.0 {
        return true;
    }
    f64::from(ncells) * elem_cube_per_cell(ndims, dim_kind, has_dist)
        < elems * SIFT_PREAGG_RAW_ELEM_WORK
}

/// Resolves the unified element value type OID for a `SingleKeyMapSpec` execution bridge.
/// Allows mixing `TEXTOID` (e.g., `FILTER (WHERE (ratings ->> 'overall') IS NOT NULL)`)
/// with a single non-text cast target (e.g., `FLOAT8OID` for `AVG((ratings ->> 'overall')::float8)`).
pub fn single_key_map_resolve_val_type(ref_typids: &[u32], text_oid: u32) -> Option<u32> {
    if ref_typids.is_empty() {
        return None;
    }
    let mut non_text: Option<u32> = None;
    for &t in ref_typids {
        if t == 0 {
            return None;
        }
        if t == text_oid {
            continue;
        }
        match non_text {
            None => non_text = Some(t),
            Some(prev) if prev == t => {}
            Some(_) => return None,
        }
    }
    Some(non_text.unwrap_or(text_oid))
}

/// Selects `SAGG_V_RAW` vs `SAGG_V_TEXT` for a synthesized `SAGG_E_EACH_TEXT` single-key bridge.
#[inline]
pub const fn single_key_map_vread_for_typid(
    val_typid: u32,
    text_oid: u32,
    vread_raw: u32,
    vread_text: u32,
) -> u32 {
    if val_typid == text_oid {
        vread_raw
    } else {
        vread_text
    }
}

/// Pre-check in `scan_source` before invoking the single-key map preagg execution bridge.
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn single_key_map_bridge_eligible(
    is_unnest: bool,
    derived_preagg: u32,
    has_jmembers: bool,
    has_text_index: bool,
    has_gpu_skip: bool,
    has_index: bool,
    has_unnest_run: bool,
    has_cpu_rows: bool,
) -> bool {
    !is_unnest
        && derived_preagg != 0
        && has_jmembers
        && !has_text_index
        && !has_gpu_skip
        && has_index
        && has_unnest_run
        && !has_cpu_rows
}

/// Decides whether a non-unnest `SingleKeyMapSpec` query's `spec.indexqual` can be promoted
/// into `ext.where` (clearing `spec.indexqual`, matching `unnest/plan.rs`) for `unnest_run`.
/// Returns `Ok(true)` when `indexqual` should be moved to `ext.where`, `Ok(false)` when there
/// is no `indexqual`, and `Err(())` when bridging must be refused.
pub fn single_key_map_indexqual_to_where(
    has_indexqual: bool,
    has_existing_where: bool,
    clause_bound: bool,
    pred_fcol_srcs: &[u32],
    attr_src: u32,
) -> Result<bool, ()> {
    if !has_indexqual {
        return Ok(false);
    }
    if has_existing_where || !clause_bound {
        return Err(());
    }
    if pred_fcol_srcs.iter().any(|&src| src != attr_src) {
        return Err(());
    }
    Ok(true)
}

/// Resolves an `elem_where` key equality (`key = '<needle>'`) against the part's
/// `SIFT_PDIM_DICT32` dictionary for `key_dim`, returning the unsigned `[lo, hi]`
/// dictionary-code bound to tighten onto `spec.dim_bound[key_dim]`.
///
/// Returns `Some((code, code))` when `needle` is present, `Some((1, 0))` (unsatisfiable
/// unsigned range `lo > hi`, enabling `pruned_all = true`) when the part dict is loaded
/// and does not contain `needle`, or `None` if `key_dim` is not a loaded `DICT32` dim.
pub fn map_key_eq_dict_bound(
    key_dim: i32,
    dim_kind: &[u8],
    dict_loaded: bool,
    dict_offs: &[u32],
    dict_bytes: &[u8],
    needle: &[u8],
) -> Option<(i64, i64)> {
    let kd = usize::try_from(key_dim).ok()?;
    if kd >= 16 || dim_kind.get(kd).copied() != Some(SIFT_PDIM_DICT32) {
        return None;
    }
    let n = dict_offs.len().saturating_sub(1);
    if n == 0 {
        return dict_loaded.then_some((1, 0));
    }
    for code in 0..n {
        let start = dict_offs[code] as usize;
        let end = dict_offs[code + 1] as usize;
        if end >= start && end <= dict_bytes.len() && &dict_bytes[start..end] == needle {
            return Some((i64::from(code as u32), i64::from(code as u32)));
        }
    }
    Some((1, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elem_cube_per_cell_masked_8dim_day_attrs_drops_to_5_0625() {
        // 8-dim reviews_ratings_day_attrs_preagg:
        // [property_id(INT64), review_date(DATE), rating_key(DICT32), 5x attr(DICT32)]
        // With has_dist=true:
        // Full 8-dim: (0.75 + 0.10*8 + 0.10 + 6*0.05) * 3.75 = 1.95 * 3.75 = 7.3125
        // Full 8-dim without has_dist, 7 dict dims: (0.75 + 0.80 + 0.35) * 3.75 = 7.125
        // Projected 4-dim [property_id, review_date, rating_key, 1 attr] (2 dict dims, has_dist=true):
        //   (0.75 + 0.10*4 + 0.10 + 2*0.05) * 3.75 = 1.35 * 3.75 = 5.0625
        let dim_kind = [
            SIFT_PDIM_INT64,
            SIFT_PDIM_INT64,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
        ];
        // 8 dims, 6 dict dims, has_dist=false -> (0.75 + 0.80 + 0.30)*3.75 = 6.9375;
        // 8 dims, 7 dict dims (e.g. 1 int64 + 7 dict), has_dist=false -> 1.90*3.75 = 7.125.
        let dim_kind_7dict = [
            SIFT_PDIM_INT64,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
        ];
        assert!(
            (elem_cube_per_cell(8, &dim_kind_7dict, false) - 7.125).abs() < 1e-12
        );
        assert!(
            (elem_cube_per_cell_masked(8, &dim_kind_7dict, 0x00FF, false) - 7.125).abs() < 1e-12
        );
        // Projecting 4 dims (property_id + review_date + rating_key + 1 attr) with has_dist=true:
        let mask_4dim: u16 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3);
        assert!(
            (elem_cube_per_cell_masked(8, &dim_kind, mask_4dim, true) - 5.0625).abs() < 1e-12
        );
        // Empty mask still floors active dims to 1: (0.75 + 0.10) * 3.75 = 3.1875.
        assert!(
            (elem_cube_per_cell_masked(8, &dim_kind, 0, false) - 3.1875).abs() < 1e-12
        );
    }

    #[test]
    fn elem_work_est_masked_accepts_8dim_attrs_cube_when_unmasked_rejects() {
        let dim_kind = [
            SIFT_PDIM_INT64,
            SIFT_PDIM_INT64,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
        ];
        let mask_4dim: u16 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3);
        // base_rows = 10_000, match_frac = 0.5, row_elems = 5.0 -> raw_budget = 52_250
        // kept_cells = 10_000 (filtered to 5_000 matched):
        //   unmasked per_cell = 7.3125 -> work = 5000*7.3125 + 5000*7.3125*0.28 = 46_800
        //   with kept_cells = 12_000, matched = 6_000:
        //     unmasked: 6000*7.3125 + 6000*7.3125*0.28 = 56_160 >= 52_250 (exceeds_raw = true)
        //     masked:   6000*5.0625 + 6000*5.0625*0.28 = 38_880 <  52_250 (exceeds_raw = false)
        let (unmasked_work, unmasked_over) = elem_work_est(ElemWorkEstArgs {
            ndims: 8,
            dim_kind: &dim_kind,
            base_rows: 10_000,
            match_frac: 0.5,
            row_elems: 5.0,
            kept_cells: 12_000.0,
            matched_cells: Some(6_000.0),
            has_dist: true,
        });
        let (masked_work, masked_over) = elem_work_est_masked(
            ElemWorkEstArgs {
                ndims: 8,
                dim_kind: &dim_kind,
                base_rows: 10_000,
                match_frac: 0.5,
                row_elems: 5.0,
                kept_cells: 12_000.0,
                matched_cells: Some(6_000.0),
                has_dist: true,
            },
            mask_4dim,
        );
        assert!(unmasked_over, "unmasked 8-dim work {unmasked_work} should exceed raw budget");
        assert!(!masked_over, "masked 4-dim work {masked_work} should stay under raw budget");
        assert!(masked_work < unmasked_work);
    }

    #[test]
    fn single_key_map_bridge_helpers_handle_q09_mixed_notnull_and_float8() {
        const TEXTOID: u32 = 25;
        const FLOAT8OID: u32 = 701;
        const INT8OID: u32 = 20;
        // Q09 mixes FLOAT8OID (AVG, COUNT, FILTER >= 8) with TEXTOID (FILTER IS NOT NULL).
        assert_eq!(
            single_key_map_resolve_val_type(&[FLOAT8OID, FLOAT8OID, TEXTOID, FLOAT8OID], TEXTOID),
            Some(FLOAT8OID)
        );
        assert_eq!(
            single_key_map_resolve_val_type(&[TEXTOID, TEXTOID], TEXTOID),
            Some(TEXTOID)
        );
        // Conflicting non-text types must refuse bridging.
        assert_eq!(
            single_key_map_resolve_val_type(&[FLOAT8OID, INT8OID], TEXTOID),
            None
        );
        assert_eq!(single_key_map_resolve_val_type(&[], TEXTOID), None);

        assert_eq!(single_key_map_vread_for_typid(TEXTOID, TEXTOID, 2, 4), 2);
        assert_eq!(single_key_map_vread_for_typid(FLOAT8OID, TEXTOID, 2, 4), 4);

        assert!(single_key_map_bridge_eligible(
            false, 12345, true, false, false, true, true, false
        ));
        assert!(!single_key_map_bridge_eligible(
            true, 12345, true, false, false, true, true, false
        ));
        assert!(!single_key_map_bridge_eligible(
            false, 0, true, false, false, true, true, false
        ));
        assert!(!single_key_map_bridge_eligible(
            false, 12345, true, true, false, true, true, false
        ));
    }

    #[test]
    fn single_key_map_indexqual_to_where_handles_q09_deleted_at_and_guards_elem_refs() {
        const SAGG_SRC_ATTR: u32 = 0;
        // No indexqual: nothing to promote.
        assert_eq!(
            single_key_map_indexqual_to_where(false, false, false, &[], SAGG_SRC_ATTR),
            Ok(false)
        );
        // Q09: indexqual = (deleted_at IS NULL), bound to attr fcol, no pre-existing ext.where.
        assert_eq!(
            single_key_map_indexqual_to_where(true, false, true, &[SAGG_SRC_ATTR], SAGG_SRC_ATTR),
            Ok(true)
        );
        // Existing ext.where + indexqual -> refuse rather than dropping either predicate.
        assert_eq!(
            single_key_map_indexqual_to_where(true, true, true, &[SAGG_SRC_ATTR], SAGG_SRC_ATTR),
            Err(())
        );
        // Unbindable indexqual -> refuse.
        assert_eq!(
            single_key_map_indexqual_to_where(true, false, false, &[], SAGG_SRC_ATTR),
            Err(())
        );
        // indexqual reading a rewritten SAGG_SRC_ELEM fcol -> refuse (unnest_run wcol only binds ATTR).
        assert_eq!(
            single_key_map_indexqual_to_where(
                true,
                false,
                true,
                &[SAGG_SRC_ATTR, SAGG_SRC_ELEM],
                SAGG_SRC_ATTR
            ),
            Err(())
        );
    }

    fn build_test_dict(keys: &[&str]) -> (Vec<u32>, Vec<u8>) {
        let mut offs = Vec::with_capacity(keys.len() + 1);
        let mut bytes = Vec::new();
        offs.push(0);
        for k in keys {
            bytes.extend_from_slice(k.as_bytes());
            offs.push(bytes.len() as u32);
        }
        (offs, bytes)
    }

    #[test]
    fn map_key_eq_dict_bound_populates_key_dim_and_prunes_absent_granule() {
        use sift_f2_preagg::soa::pack::soa_gran_pack;
        use sift_f2_preagg::soa::prune::{DimBound, PreaggReadSpec, soa_try_skip};
        use sift_f2_preagg::wire::{DimKind, PreaggCell, PreaggCubeDesc, PreaggMeasure};

        let dim_kind = [SIFT_PDIM_INT64, SIFT_PDIM_INT64, SIFT_PDIM_DICT32];
        let key_dim: i32 = 2;

        // Present in part dict: "overall" is at code 2.
        let (offs_present, bytes_present) =
            build_test_dict(&["cleanliness", "location", "overall", "service", "value"]);
        assert_eq!(
            map_key_eq_dict_bound(
                key_dim,
                &dim_kind,
                true,
                &offs_present,
                &bytes_present,
                b"overall"
            ),
            Some((2, 2))
        );

        // Absent from part dict: returns unsatisfiable (1, 0) bound.
        let (offs_absent, bytes_absent) =
            build_test_dict(&["cleanliness", "location", "service", "value"]);
        assert_eq!(
            map_key_eq_dict_bound(
                key_dim,
                &dim_kind,
                true,
                &offs_absent,
                &bytes_absent,
                b"overall"
            ),
            Some((1, 0))
        );

        // Edge cases: unloaded dict, loaded empty dict, non-dict dim, out-of-range key_dim.
        assert_eq!(
            map_key_eq_dict_bound(key_dim, &dim_kind, false, &[], &[], b"overall"),
            None
        );
        assert_eq!(
            map_key_eq_dict_bound(key_dim, &dim_kind, true, &[], &[], b"overall"),
            Some((1, 0))
        );
        assert_eq!(
            map_key_eq_dict_bound(0, &dim_kind, true, &offs_present, &bytes_present, b"overall"),
            None
        );
        assert_eq!(
            map_key_eq_dict_bound(-1, &dim_kind, true, &offs_present, &bytes_present, b"overall"),
            None
        );

        // Verify end-to-end with a packed multi-block SoA granule:
        // cube dims = [property_id(INT64), review_date(INT64), rating_key(DICT32)].
        let mut cd = PreaggCubeDesc::default();
        cd.ndims = 3;
        cd.nmeasures = 1;
        cd.dim_leaf[0] = 1;
        cd.dim_leaf[1] = 2;
        cd.dim_leaf[2] = 3;
        cd.dim_kind[0] = DimKind::Int64 as u8;
        cd.dim_kind[1] = DimKind::Int64 as u8;
        cd.dim_kind[2] = DimKind::Dict32 as u8;

        // Pack 400 cells sorted by (property_id, review_date, key_code) spanning codes 0..5.
        let mut cells = Vec::new();
        for prop in 1..=20i64 {
            for day in 1..=4i64 {
                for code in 0..5i64 {
                    let mut c = PreaggCell::default();
                    c.hdr.keys[0] = prop;
                    c.hdr.keys[1] = day;
                    c.hdr.keys[2] = code;
                    c.hdr.row_count = 1;
                    c.measures.push(PreaggMeasure {
                        count_nonnull: 1,
                        ..PreaggMeasure::default()
                    });
                    cells.push(c);
                }
            }
        }
        let mut wire = Vec::new();
        soa_gran_pack(&cd, &cells, true, &mut wire);

        // 1) When "overall" is present at code 2, dim_bound[key_dim] = [2, 2] does NOT prune all.
        let (lo, hi) = map_key_eq_dict_bound(
            key_dim,
            &dim_kind,
            true,
            &offs_present,
            &bytes_present,
            b"overall",
        )
        .expect("bound for present key");
        let mut spec_present = PreaggReadSpec::default();
        spec_present.bound_mask = 1u16 << (key_dim as u32);
        spec_present.dim_bound[key_dim as usize] = DimBound::range(lo, hi);
        let verdict_present =
            soa_try_skip(&cd, &wire, wire.len() as u64, &spec_present).expect("soa_try_skip");
        assert!(!verdict_present.pruned_all);
        assert!(verdict_present.blocks_total >= 1);

        // 2) When "overall" is absent from the part dict, dim_bound[key_dim] = [1, 0] prunes
        //    the entire granule with pruned_all = true.
        let (lo_abs, hi_abs) = map_key_eq_dict_bound(
            key_dim,
            &dim_kind,
            true,
            &offs_absent,
            &bytes_absent,
            b"overall",
        )
        .expect("empty bound for absent key");
        let mut spec_absent = PreaggReadSpec::default();
        spec_absent.bound_mask = 1u16 << (key_dim as u32);
        spec_absent.dim_bound[key_dim as usize] = DimBound::range(lo_abs, hi_abs);
        let verdict_absent =
            soa_try_skip(&cd, &wire, wire.len() as u64, &spec_absent).expect("soa_try_skip");
        assert!(
            verdict_absent.pruned_all,
            "absent key_dim equality bound must prune entire granule"
        );
        assert_eq!(verdict_absent.blocks_pruned, verdict_absent.blocks_total);
    }
}
