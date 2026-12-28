//! Safe sibling-preagg granule cell validation, map-granule hash-join assembly,
//! and derived ledger span stepping replacing stateful C logic in
//! `src/col/f2/scope/sibling_preagg.c`.

pub use crate::dims_decode::SCOPE_DIM_DICT_NULL;
use std::collections::HashMap;

use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::shape::{SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SUMSQ_OVF, day_time_ok};

use crate::over_exec::scale_time;
use crate::sibling_preagg_match::{SDIM_DICT, SDIM_INT, row_group_hash};

pub(crate) const PM_BAD_FLAGS: u8 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3);
pub(crate) const PREAGG_GRP_HDR_BYTES: usize = 144;
pub(crate) const PREAGG_MEAS_BYTES: usize = 48;
pub(crate) const PREAGG_BINS_BYTES: usize = 24;
pub const SCOPE_DIM_NULL: i64 = i64::MIN;
pub const SCOPE_DIMS_CAP: usize = 8;
pub const SCOPE_MEAS_CAP: usize = 128;

/// Summary of one preagg group header needed for validation and map-granule assembly.
#[derive(Clone, Debug)]
pub struct PreaggGroupInput {
    pub row_count: u64,
    pub dim_null_mask: u16,
    pub keys: Vec<i64>,
    pub meas_bad: bool,
    pub map_meas_nonnull: u64,
    pub map_meas_bad: bool,
}

/// Validates a non-map sibling preagg granule cell against scope time/dict/measure rules.
pub fn validate_preagg_group(
    grp: &PreaggGroupInput,
    has_time: bool,
    time_dim: usize,
    time_unit: i64,
    dim_map: &[usize],
    dim_kinds: &[u8],
    dim_dict_lens: &[u32],
) -> bool {
    if has_time && ((grp.dim_null_mask >> time_dim) & 1) == 0 {
        let t = scale_time(grp.keys[time_dim], time_unit);
        if !day_time_ok(t) {
            return false;
        }
    }
    for (d, &pd) in dim_map.iter().enumerate() {
        if dim_kinds[d] == SDIM_DICT
            && ((grp.dim_null_mask >> pd) & 1) == 0
            && (grp.keys[pd] as u64) >= u64::from(dim_dict_lens[d])
        {
            return false;
        }
    }
    !grp.meas_bad
}

/// Matched map-granule assembly plan mapping each sentinel cell index to its
/// matched `(element_cell_idx, measure_slot)` fills.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MapGranAssemblyPlan {
    pub sentinel_cells: Vec<usize>,
    pub elem_fills: Vec<(usize, usize, u16)>, // (sentinel_out_idx, elem_cell_idx, mslot)
}

#[derive(Debug)]
pub struct PlanMapGranAssemblyArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub groups: &'a0 [PreaggGroupInput],
    pub member_dim: usize,
    pub key_dim: usize,
    pub has_time: bool,
    pub time_dim: usize,
    pub time_unit: i64,
    pub dim_map: &'a1 [usize],
    pub dim_kinds: &'a2 [u8],
    pub dim_dict_lens: &'a3 [u32],
    pub key_to_slot: &'a4 [i16],
}
/// Plans sentinel + element joining for one map-preagg granule (`assemble_map_gran` in
/// `sibling_preagg.c`) completely in `#![forbid(unsafe_code)]` Rust.
pub fn plan_map_gran_assembly(
    PlanMapGranAssemblyArgs {
        groups,
        member_dim,
        key_dim,
        has_time,
        time_dim,
        time_unit,
        dim_map,
        dim_kinds,
        dim_dict_lens,
        key_to_slot,
    }: PlanMapGranAssemblyArgs<'_, '_, '_, '_, '_>,
) -> Option<MapGranAssemblyPlan> {
    let row_mask = ((1u32 << key_dim) - 1) as u16;
    let mut sentinel_cells: Vec<usize> = Vec::new();
    let mut index: HashMap<(u64, u16, Vec<i64>), usize> = HashMap::new();

    for (c, grp) in groups.iter().enumerate() {
        if grp.row_count == 0
            || ((grp.dim_null_mask >> member_dim) & 1) != 0
            || ((grp.dim_null_mask >> key_dim) & 1) == 0
        {
            continue;
        }
        if !validate_preagg_group(
            grp,
            has_time,
            time_dim,
            time_unit,
            dim_map,
            dim_kinds,
            dim_dict_lens,
        ) {
            return None;
        }
        let rnull = grp.dim_null_mask & row_mask;
        let h = row_group_hash(&grp.keys[..key_dim], rnull);
        let norm_keys: Vec<i64> = (0..key_dim)
            .map(|d| {
                if ((rnull >> d) & 1) != 0 {
                    0
                } else {
                    grp.keys[d]
                }
            })
            .collect();
        let out_idx = sentinel_cells.len();
        if index.insert((h, rnull, norm_keys), out_idx).is_some() {
            return None;
        }
        sentinel_cells.push(c);
    }

    if sentinel_cells.is_empty() {
        return Some(MapGranAssemblyPlan {
            sentinel_cells,
            elem_fills: Vec::new(),
        });
    }

    let mut filled = vec![SiftMeasMask::ZERO; sentinel_cells.len()];
    let mut elem_fills = Vec::new();

    for (c, grp) in groups.iter().enumerate() {
        if grp.row_count == 0
            || ((grp.dim_null_mask >> member_dim) & 1) != 0
            || ((grp.dim_null_mask >> key_dim) & 1) != 0
        {
            continue;
        }
        let kcode = grp.keys[key_dim] as u64;
        if kcode >= key_to_slot.len() as u64 {
            return None;
        }
        let mslot = key_to_slot[kcode as usize];
        if mslot < 0 {
            continue;
        }
        let rnull = grp.dim_null_mask & row_mask;
        let h = row_group_hash(&grp.keys[..key_dim], rnull);
        let norm_keys: Vec<i64> = (0..key_dim)
            .map(|d| {
                if ((rnull >> d) & 1) != 0 {
                    0
                } else {
                    grp.keys[d]
                }
            })
            .collect();
        let &out_idx = index.get(&(h, rnull, norm_keys))?;
        if filled[out_idx].test(mslot as u32) {
            return None;
        }
        let sent_rows = groups[sentinel_cells[out_idx]].row_count;
        if grp.map_meas_bad || grp.map_meas_nonnull > sent_rows {
            return None;
        }
        filled[out_idx].set(mslot as u32);
        elem_fills.push((out_idx, c, mslot as u16));
    }

    Some(MapGranAssemblyPlan {
        sentinel_cells,
        elem_fills,
    })
}

/// Validates and steps one derived granule-link record inside `[phys_lo, phys_hi)`.
/// Returns `Some((take_granules, est_bytes))` on valid coverage.
#[inline]
pub const fn step_preagg_gran_record(
    g: u32,
    phys_hi: u32,
    desc_ngranules: u32,
    rec_granule: u32,
    rec_span: u32,
    rec_nbytes: u64,
    rec_part_ngranules: u32,
) -> Option<(u32, u64)> {
    if rec_span == 0 || rec_granule > g {
        return None;
    }
    let rec_end = rec_granule.saturating_add(rec_span);
    if rec_end <= g || rec_end > desc_ngranules {
        return None;
    }
    let end = if rec_end < phys_hi { rec_end } else { phys_hi };
    let take = end - g;
    let denom = if rec_part_ngranules > 0 {
        rec_part_ngranules as u64
    } else {
        1
    };
    let bytes = rec_nbytes.saturating_mul(take as u64) / denom;
    Some((take, bytes))
}

/// Safe Rust representation of one `SiftScopeLeafAgg` produced from preagg cells.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct DecodedLeafAgg {
    pub sum_lo: u64,
    pub sum_hi: u64,
    pub nnull: u64,
    pub min: i64,
    pub max: i64,
    pub sum_f: f64,
    pub bin_n: [u64; 5],
    pub zflags: u16,
}

/// Safe Rust representation of one `SiftScopePreaggCell`.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedPreaggCell {
    pub member: i64,
    pub time: i64,
    pub has_time: bool,
    pub row_count: u64,
    pub dim: [i64; SCOPE_DIMS_CAP],
    pub leaves: Vec<DecodedLeafAgg>,
}

/// Wire layout parameters for decoding raw `SiftPreaggGran.cells` byte buffers.
#[derive(Copy, Clone, Debug)]
pub struct PreaggGranWireCfg {
    pub cell_size: usize,
    pub cd_ndims: usize,
    pub cd_nmeasures: usize,
    pub has_maps: bool,
    pub member_dim: usize,
    pub has_time: bool,
    pub time_dim: usize,
    pub time_unit: i64,
    pub key_dim: usize,
    pub map_meas_idx: i32,
    pub scope_ndims: usize,
    pub scope_nmeas: usize,
    pub float_meas: SiftMeasMask,
    pub bin_meas: SiftMeasMask,
    pub map_slot_mask: SiftMeasMask,
    pub dim_map: [i32; SCOPE_DIMS_CAP],
    pub dim_kinds: [u8; SCOPE_DIMS_CAP],
    pub meas_map: [i32; SCOPE_MEAS_CAP],
    pub meas_from_dim: [i32; SCOPE_MEAS_CAP],
}

/// Decodes one `SiftPreaggMeasure` (48 bytes) into a [`DecodedLeafAgg`].
pub(crate) fn decode_preagg_measure_leaf(
    raw_meas: &[u8],
    row_count: u64,
    is_float: bool,
    extra_zflags: u16,
) -> Option<DecodedLeafAgg> {
    if raw_meas.len() < PREAGG_MEAS_BYTES {
        return None;
    }
    let count_nonnull = u64::from_le_bytes(raw_meas[0..8].try_into().ok()?);
    let mut la = DecodedLeafAgg {
        nnull: row_count.wrapping_sub(count_nonnull),
        zflags: extra_zflags | if is_float { SIFT_SLA_FLOAT } else { 0 },
        ..DecodedLeafAgg::default()
    };
    if is_float {
        let sum_hi = f64::from_le_bytes(raw_meas[16..24].try_into().ok()?);
        let sum_lo = f64::from_le_bytes(raw_meas[24..32].try_into().ok()?);
        la.sum_f = sum_hi + sum_lo;
        if count_nonnull > 0 {
            la.min = i64::from_le_bytes(raw_meas[32..40].try_into().ok()?);
            la.max = i64::from_le_bytes(raw_meas[40..48].try_into().ok()?);
        }
    } else {
        let sum_lo = i64::from_le_bytes(raw_meas[16..24].try_into().ok()?) as u64;
        let sum_hi = i64::from_le_bytes(raw_meas[24..32].try_into().ok()?) as u64;
        la.sum_lo = sum_lo;
        la.sum_hi = sum_hi;
        if count_nonnull > 0 {
            la.min = i64::from_le_bytes(raw_meas[32..40].try_into().ok()?);
            la.max = i64::from_le_bytes(raw_meas[40..48].try_into().ok()?);
        }
    }
    Some(la)
}

/// Decodes all measures of a single `SiftPreaggGroupHdr` + trailing `SiftPreaggMeasure[]`
/// into `SiftScopeLeafAgg` entries (`sift_f2s_preagg_measures_to_leaves`).
pub fn decode_preagg_group_measures(
    grp_bytes: &[u8],
    meas_map: &[i32],
    float_meas: SiftMeasMask,
    extra_zflags: u16,
) -> Option<Vec<DecodedLeafAgg>> {
    if grp_bytes.len() < PREAGG_GRP_HDR_BYTES {
        return None;
    }
    let row_count = u64::from_le_bytes(grp_bytes[0..8].try_into().ok()?);
    let mut out = Vec::with_capacity(meas_map.len());
    for (m, &pm_idx) in meas_map.iter().enumerate() {
        if pm_idx < 0 {
            return None;
        }
        let off = PREAGG_GRP_HDR_BYTES + (pm_idx as usize) * PREAGG_MEAS_BYTES;
        if off + PREAGG_MEAS_BYTES > grp_bytes.len() {
            return None;
        }
        let flt = float_meas.test(m as u32);
        out.push(decode_preagg_measure_leaf(
            &grp_bytes[off..off + PREAGG_MEAS_BYTES],
            row_count,
            flt,
            extra_zflags,
        )?);
    }
    Some(out)
}

fn decode_group_input(cell: &[u8], cfg: &PreaggGranWireCfg) -> Option<PreaggGroupInput> {
    if cell.len() < PREAGG_GRP_HDR_BYTES {
        return None;
    }
    let row_count = u64::from_le_bytes(cell[0..8].try_into().ok()?);
    let dim_null_mask = u16::from_le_bytes(cell[8..10].try_into().ok()?);
    let mut keys = Vec::with_capacity(cfg.cd_ndims);
    for d in 0..cfg.cd_ndims {
        let ko = 16 + d * 8;
        keys.push(i64::from_le_bytes(cell[ko..ko + 8].try_into().ok()?));
    }
    let mut meas_bad = false;
    for m in 0..cfg.scope_nmeas {
        let mi = cfg.meas_map[m];
        if mi >= 0 {
            let mo = PREAGG_GRP_HDR_BYTES + (mi as usize) * PREAGG_MEAS_BYTES;
            let flags = u32::from_le_bytes(cell[mo + 8..mo + 12].try_into().ok()?);
            if (flags & u32::from(PM_BAD_FLAGS)) != 0 {
                meas_bad = true;
            }
        }
    }
    let (map_meas_nonnull, map_meas_bad) = if cfg.map_meas_idx >= 0 {
        let mo = PREAGG_GRP_HDR_BYTES + (cfg.map_meas_idx as usize) * PREAGG_MEAS_BYTES;
        let nn = u64::from_le_bytes(cell[mo..mo + 8].try_into().ok()?);
        let flags = u32::from_le_bytes(cell[mo + 8..mo + 12].try_into().ok()?);
        (nn, (flags & u32::from(PM_BAD_FLAGS)) != 0)
    } else {
        (0, false)
    };
    Some(PreaggGroupInput {
        row_count,
        dim_null_mask,
        keys,
        meas_bad,
        map_meas_nonnull,
        map_meas_bad,
    })
}

fn fill_row_cell_from_bytes(
    cell: &[u8],
    grp: &PreaggGroupInput,
    cfg: &PreaggGranWireCfg,
    dim_codes: &[&[i64]],
    map_slot_mask: SiftMeasMask,
) -> Option<DecodedPreaggCell> {
    let mut dim = [0i64; SCOPE_DIMS_CAP];
    for d in 0..cfg.scope_ndims {
        let pd = cfg.dim_map[d] as usize;
        let is_null = ((grp.dim_null_mask >> pd) & 1) != 0;
        dim[d] = if cfg.dim_kinds[d] == SDIM_DICT {
            if is_null {
                SCOPE_DIM_DICT_NULL
            } else {
                dim_codes[d][grp.keys[pd] as usize]
            }
        } else if is_null {
            SCOPE_DIM_NULL
        } else {
            grp.keys[pd]
        };
    }
    let has_time = cfg.has_time && ((grp.dim_null_mask >> cfg.time_dim) & 1) == 0;
    let time = if has_time {
        scale_time(grp.keys[cfg.time_dim], cfg.time_unit)
    } else {
        0
    };
    let mut leaves = Vec::with_capacity(cfg.scope_nmeas);
    for m in 0..cfg.scope_nmeas {
        let flt = cfg.float_meas.test(m as u32);
        if map_slot_mask.test(m as u32) {
            let has_bins = cfg.bin_meas.test(m as u32);
            leaves.push(DecodedLeafAgg {
                nnull: grp.row_count,
                zflags: SIFT_SLA_SUMSQ_OVF
                    | if flt { SIFT_SLA_FLOAT } else { 0 }
                    | if has_bins { SIFT_SLA_BINS } else { 0 },
                ..DecodedLeafAgg::default()
            });
        } else if cfg.meas_map[m] >= 0 {
            let mo = PREAGG_GRP_HDR_BYTES + (cfg.meas_map[m] as usize) * PREAGG_MEAS_BYTES;
            leaves.push(decode_preagg_measure_leaf(
                &cell[mo..mo + PREAGG_MEAS_BYTES],
                grp.row_count,
                flt,
                SIFT_SLA_SUMSQ_OVF,
            )?);
        } else {
            let d = cfg.meas_from_dim[m] as usize;
            let is_null = ((grp.dim_null_mask >> d) & 1) != 0;
            if is_null {
                leaves.push(DecodedLeafAgg {
                    nnull: grp.row_count,
                    zflags: SIFT_SLA_SUMSQ_OVF,
                    ..DecodedLeafAgg::default()
                });
            } else {
                let v = grp.keys[d];
                let prod = i128::from(v) * i128::from(grp.row_count);
                leaves.push(DecodedLeafAgg {
                    sum_lo: prod as u64,
                    sum_hi: (prod >> 64) as u64,
                    nnull: 0,
                    min: v,
                    max: v,
                    zflags: SIFT_SLA_SUMSQ_OVF,
                    ..DecodedLeafAgg::default()
                });
            }
        }
    }
    Some(DecodedPreaggCell {
        member: grp.keys[cfg.member_dim],
        time,
        has_time,
        row_count: grp.row_count,
        dim,
        leaves,
    })
}

/// Validates and decodes a complete sibling preagg granule (`gran->cells`) for
/// both plain and map-element cubes in `#![forbid(unsafe_code)]` Rust.
pub fn decode_preagg_gran_cells(
    raw_cells: &[u8],
    ncells: usize,
    cfg: &PreaggGranWireCfg,
    dim_codes: &[&[i64]],
    key_to_slot: &[i16],
) -> Option<Vec<DecodedPreaggCell>> {
    if ncells == 0 {
        return Some(Vec::new());
    }
    if cfg.cell_size == 0 || raw_cells.len() < ncells.checked_mul(cfg.cell_size)? {
        return None;
    }
    let mut groups = Vec::with_capacity(ncells);
    for c in 0..ncells {
        let cell = &raw_cells[c * cfg.cell_size..(c + 1) * cfg.cell_size];
        groups.push(decode_group_input(cell, cfg)?);
    }
    let dmap_usize: Vec<usize> = cfg.dim_map[..cfg.scope_ndims]
        .iter()
        .map(|&v| v.max(0) as usize)
        .collect();
    let dlens: Vec<u32> = dim_codes[..cfg.scope_ndims]
        .iter()
        .map(|s| s.len() as u32)
        .collect();

    if !cfg.has_maps {
        for grp in &groups {
            if grp.row_count == 0 || ((grp.dim_null_mask >> cfg.member_dim) & 1) != 0 {
                continue;
            }
            if !validate_preagg_group(
                grp,
                cfg.has_time,
                cfg.time_dim,
                cfg.time_unit,
                &dmap_usize,
                &cfg.dim_kinds[..cfg.scope_ndims],
                &dlens,
            ) {
                return None;
            }
        }
        let mut out = Vec::with_capacity(ncells);
        for (c, grp) in groups.iter().enumerate() {
            if grp.row_count == 0 || ((grp.dim_null_mask >> cfg.member_dim) & 1) != 0 {
                continue;
            }
            let cell = &raw_cells[c * cfg.cell_size..(c + 1) * cfg.cell_size];
            out.push(fill_row_cell_from_bytes(
                cell,
                grp,
                cfg,
                dim_codes,
                SiftMeasMask::ZERO,
            )?);
        }
        return Some(out);
    }

    let plan = plan_map_gran_assembly(PlanMapGranAssemblyArgs {
        groups: &groups,
        member_dim: cfg.member_dim,
        key_dim: cfg.key_dim,
        has_time: cfg.has_time,
        time_dim: cfg.time_dim,
        time_unit: cfg.time_unit,
        dim_map: &dmap_usize,
        dim_kinds: &cfg.dim_kinds[..cfg.scope_ndims],
        dim_dict_lens: &dlens,
        key_to_slot,
    })?;
    let mut out = Vec::with_capacity(plan.sentinel_cells.len());
    for &c in &plan.sentinel_cells {
        let cell = &raw_cells[c * cfg.cell_size..(c + 1) * cfg.cell_size];
        out.push(fill_row_cell_from_bytes(
            cell,
            &groups[c],
            cfg,
            dim_codes,
            cfg.map_slot_mask,
        )?);
    }
    let map_mo = PREAGG_GRP_HDR_BYTES + (cfg.map_meas_idx as usize) * PREAGG_MEAS_BYTES;
    let bins_off = PREAGG_GRP_HDR_BYTES + cfg.cd_nmeasures * PREAGG_MEAS_BYTES;
    for (sent_idx, elem_c, mslot) in plan.elem_fills {
        let cell = &raw_cells[elem_c * cfg.cell_size..(elem_c + 1) * cfg.cell_size];
        let flt = cfg.float_meas.test(u32::from(mslot));
        let has_bins = cfg.bin_meas.test(u32::from(mslot));
        let extra = SIFT_SLA_SUMSQ_OVF | if has_bins { SIFT_SLA_BINS } else { 0 };
        let mut la = decode_preagg_measure_leaf(
            &cell[map_mo..map_mo + PREAGG_MEAS_BYTES],
            out[sent_idx].row_count,
            flt,
            extra,
        )?;
        if has_bins {
            if bins_off + PREAGG_BINS_BYTES > cell.len() {
                return None;
            }
            for b in 0..5 {
                let bo = bins_off + b * 4;
                la.bin_n[b] = u64::from(u32::from_le_bytes(cell[bo..bo + 4].try_into().ok()?));
            }
        }
        out[sent_idx].leaves[mslot as usize] = la;
    }
    Some(out)
}

#[derive(Debug)]
pub struct SiblingScopeEligibleArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub excl_leaf: i32,
    pub has_mem: bool,
    pub ndsets: u8,
    pub nlist_meas: u16,
    pub path_meas: SiftMeasMask,
    pub bin_meas: SiftMeasMask,
    pub scope_nmeas: u16,
    pub dim_kinds: &'a0 [u8],
    pub ncols: i32,
    pub col_parents: &'a1 [i32],
    pub map_val_leaves: &'a2 [u16],
    pub map_key_leaves: &'a3 [u16],
    pub map_slots: &'a4 [u16],
}
/// Validates sibling-preagg scope eligibility (`sift_f2s_sibling_preagg_open` header checks).
pub fn sibling_scope_eligible(
    SiblingScopeEligibleArgs {
        excl_leaf,
        has_mem,
        ndsets,
        nlist_meas,
        path_meas,
        bin_meas,
        scope_nmeas,
        dim_kinds,
        ncols,
        col_parents,
        map_val_leaves,
        map_key_leaves,
        map_slots,
    }: SiblingScopeEligibleArgs<'_, '_, '_, '_, '_>,
) -> Option<(bool, i32, i32, i32, SiftMeasMask)> {
    if excl_leaf >= 0 || has_mem || ndsets > 2 || nlist_meas > 0 || path_meas.any() {
        return None;
    }
    let has_maps = !map_val_leaves.is_empty();
    if !has_maps && (bin_meas.any() || ndsets > 1) {
        return None;
    }
    let mut map_group_leaf = -1i32;
    let mut map_key_leaf = -1i32;
    let mut map_val_leaf = -1i32;
    let mut map_slot_mask = SiftMeasMask::ZERO;
    if has_maps {
        map_val_leaf = i32::from(map_val_leaves[0]);
        map_key_leaf = i32::from(map_key_leaves[0]);
        if map_val_leaf < 0 || map_val_leaf >= ncols || map_key_leaf < 0 || map_key_leaf >= ncols {
            return None;
        }
        map_group_leaf = col_parents[map_val_leaf as usize];
        if map_group_leaf < 0 || col_parents[map_key_leaf as usize] != map_group_leaf {
            return None;
        }
        for i in 0..map_val_leaves.len() {
            if i32::from(map_val_leaves[i]) != map_val_leaf
                || i32::from(map_key_leaves[i]) != map_key_leaf
                || map_slots[i] >= scope_nmeas
            {
                return None;
            }
            map_slot_mask.set(u32::from(map_slots[i]));
        }
        if bin_meas.andnot(map_slot_mask).any() {
            return None;
        }
    }
    for &k in dim_kinds {
        if k != SDIM_INT && k != SDIM_DICT {
            return None;
        }
    }
    Some((
        has_maps,
        map_group_leaf,
        map_key_leaf,
        map_val_leaf,
        map_slot_mask,
    ))
}
