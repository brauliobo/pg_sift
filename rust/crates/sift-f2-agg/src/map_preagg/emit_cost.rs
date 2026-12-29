//! Safe Rust cost, fraction, budget-domination, and read-spec mask algorithms for
//! `src/col/f2/agg/map_preagg_emit.c`.

pub use sift_abi::format::{SIFT_PCUBE_KIND, SIFT_PCUBE_PER_FACT, SIFT_PDIM_INT64};
pub(crate) const SIFT_PAG_NBINS: usize = 5;
pub(crate) const SIFT_PREAGG_MAX_MEAS: i32 = 16;
pub(crate) const MAP_ROWS_ONLY: i32 = -1;
pub(crate) const MAP_DIST_ONLY: i32 = -100;
pub(crate) const MAP_DIM_COUNT_BASE: i32 = -2;
pub(crate) const DIST_SRC_DIM: u8 = 1;
pub(crate) const DIST_SRC_LIST: u8 = 3;

/// Evaluates fraction of a granule's time span covered by `[slo[s], shi[s]]`
/// (`map_preagg_emit.c:map_time_frac`).
pub fn map_time_fraction(
    slo: &[i64],
    shi: &[i64],
    has_zone: bool,
    zmin: i64,
    zmax: i64,
    znnull: u32,
) -> (f64, bool) {
    let n = slo.len().min(shi.len());
    if n == 0 {
        return (1.0, false);
    }
    let mut win_days = 0.0f64;
    let mut all_lo = i64::MAX;
    let mut all_hi = i64::MIN;
    for i in 0..n {
        if shi[i] >= slo[i] {
            win_days += ((shi[i] - slo[i]) as f64) + 1.0;
        }
        all_lo = all_lo.min(slo[i]);
        all_hi = all_hi.max(shi[i]);
    }
    if win_days <= 0.0 {
        return (0.01, false);
    }
    if has_zone {
        let gdays = ((zmax - zmin) as f64) + 1.0;
        let mut ov = 0.0f64;
        let mut covers = false;
        for i in 0..n {
            let clo = slo[i].max(zmin);
            let chi = shi[i].min(zmax);
            if chi >= clo {
                ov += ((chi - clo) as f64) + 1.0;
            }
            if znnull == 0 && slo[i] <= zmin && shi[i] >= zmax {
                covers = true;
            }
        }
        let frac = if gdays > 0.0 {
            (ov / gdays).min(1.0)
        } else {
            1.0
        };
        return (frac, covers);
    }
    if all_hi >= all_lo {
        let span = ((all_hi - all_lo) as f64) + 1.0;
        return ((win_days / span).min(1.0), false);
    }
    (1.0, false)
}

#[derive(Debug)]
pub struct MapMatchFractionArgs {
    pub time_frac: f64,
    pub has_mem_bounds: bool,
    pub mem_min: i64,
    pub mem_max: i64,
    pub mem_nkeys: u64,
    pub has_mem_zone: bool,
    pub mz_min: i64,
    pub mz_max: i64,
    pub in_zone_keys: Option<u32>,
}
/// Combines time fraction and member-filter key fraction, clamping to `[0.01, 1.0]`
/// (`map_preagg_emit.c:map_match_frac`).
#[inline]
pub fn map_match_fraction(
    MapMatchFractionArgs {
        time_frac,
        has_mem_bounds,
        mem_min,
        mem_max,
        mem_nkeys,
        has_mem_zone,
        mz_min,
        mz_max,
        in_zone_keys,
    }: MapMatchFractionArgs,
) -> f64 {
    let mut frac = time_frac;
    if has_mem_bounds {
        let key_frac = if let Some(cnt) = in_zone_keys
            && has_mem_zone
            && mz_max >= mz_min
        {
            let zspan = ((mz_max - mz_min) as f64) + 1.0;
            (f64::from(cnt) / zspan).min(1.0)
        } else {
            let span = ((mem_max - mem_min) as f64) + 1.0;
            let mut kf = if span > 0.0 {
                ((mem_nkeys as f64) / span).min(1.0)
            } else {
                1.0
            };
            if has_mem_zone && mz_max >= mz_min {
                let zspan = ((mz_max - mz_min) as f64) + 1.0;
                kf = kf.max(1.0 / zspan);
            }
            kf
        };
        frac *= key_frac;
    }
    frac.clamp(0.01, 1.0)
}

/// Checks whether cube `sup` has a superset of dimensions of cube `sub` with identical leading dim
/// (`map_preagg_emit.c:cube_dims_superset`).
pub fn cube_dims_superset(
    sup_flags: u8,
    sup_leaves: &[u16],
    sup_kinds: &[u8],
    sub_flags: u8,
    sub_leaves: &[u16],
    sub_kinds: &[u8],
) -> bool {
    if (sup_flags & SIFT_PCUBE_KIND) != (sub_flags & SIFT_PCUBE_KIND)
        || ((sub_flags & SIFT_PCUBE_PER_FACT) != 0 && (sup_flags & SIFT_PCUBE_PER_FACT) == 0)
        || sup_leaves.len() < sub_leaves.len()
        || sup_leaves.is_empty()
        || sub_leaves.is_empty()
        || sup_leaves[0] != sub_leaves[0]
        || sup_kinds[0] != sub_kinds[0]
    {
        return false;
    }
    for (&sleaf, &skind) in sub_leaves.iter().zip(sub_kinds.iter()) {
        let Some(pos) = sup_leaves.iter().position(|&l| l == sleaf) else {
            return false;
        };
        if sup_kinds[pos] != skind {
            return false;
        }
    }
    true
}

#[derive(Debug)]
pub struct MapBudgetRecRejectsArgs {
    pub has_rej: bool,
    pub rej_part_nbytes: u64,
    pub rej_work: f64,
    pub rej_all_blocks: bool,
    pub rej_time_frac: f64,
    pub cur_time_frac: f64,
    pub rec_nbytes: u64,
    pub budget: f64,
}
/// Checks whether `rec_nbytes` is rejected by a prior part-level budget rejection
/// (`map_preagg_emit.c:sift_agg_map_budget_rec_rejects`).
#[inline]
pub fn map_budget_rec_rejects(
    MapBudgetRecRejectsArgs {
        has_rej,
        rej_part_nbytes,
        rej_work,
        rej_all_blocks,
        rej_time_frac,
        cur_time_frac,
        rec_nbytes,
        budget,
    }: MapBudgetRecRejectsArgs,
) -> bool {
    if !has_rej || rej_part_nbytes == 0 || rec_nbytes == 0 {
        return false;
    }
    if !rej_all_blocks && (rej_time_frac <= 0.0 || cur_time_frac < rej_time_frac * 0.75) {
        return false;
    }
    rec_nbytes >= rej_part_nbytes / 2
        && (rec_nbytes as f64) * (rej_work / (rej_part_nbytes as f64)) >= budget * 2.0
}

#[derive(Debug)]
pub struct MapBudgetDirRejectsArgs {
    pub has_rej: bool,
    pub rej_wlen: u64,
    pub rej_work: f64,
    pub rej_all_blocks: bool,
    pub rej_bound_mask: u16,
    pub rspec_bound_mask: u16,
    pub rspec_max_stored_work: f64,
    pub wlen: u64,
}
/// Checks whether granule wire length `wlen` is rejected by a prior directory-level budget rejection
/// (`map_preagg_emit.c:sift_agg_map_budget_dir_rejects`).
#[inline]
pub fn map_budget_dir_rejects(
    MapBudgetDirRejectsArgs {
        has_rej,
        rej_wlen,
        rej_work,
        rej_all_blocks,
        rej_bound_mask,
        rspec_bound_mask,
        rspec_max_stored_work,
        wlen,
    }: MapBudgetDirRejectsArgs,
) -> bool {
    if !has_rej
        || rspec_max_stored_work <= 0.0
        || rej_wlen == 0
        || !rej_all_blocks
        || (rspec_bound_mask & !rej_bound_mask) != 0
    {
        return false;
    }
    wlen >= rej_wlen / 2
        && (wlen as f64) * (rej_work / (rej_wlen as f64)) >= rspec_max_stored_work * 2.0
}

/// Inputs for estimating pruned cell count of one candidate cube during pre-open budget screening
/// (`map_preagg_emit.c:sift_agg_map_preopen_budget_rejects`).
#[derive(Copy, Clone, Debug, Default)]
pub struct PreopenCubeEstInput {
    pub ncells: u32,
    pub min_block_cells: u32,
    pub eff_prunable: u16,
    pub rd: i32,
    pub ld: i32,
    pub in_zone_keys: u32,
    pub hull_frac: f64,
    pub key_frac: f64,
    pub time_frac: f64,
    pub match_frac: f64,
    pub vec_len: u32,
}

/// Output of [`preopen_estimate_cells`].
#[derive(Copy, Clone, Debug, Default)]
pub struct PreopenCubeEstOut {
    pub est_cells: f64,
    pub all_blocks: bool,
    pub cube_tf: f64,
}

#[inline]
fn pruned_cells(ncells: f64, frac: f64, floor: f64) -> f64 {
    let share = if frac > 0.0 && frac < 1.0 { frac } else { 1.0 };
    let est = ncells * share;
    if est < floor { floor } else { est }
}

/// Estimates surviving cells and whether all blocks are read for a cube under `eff_prunable`.
pub fn preopen_estimate_cells(inp: PreopenCubeEstInput) -> PreopenCubeEstOut {
    let nc = f64::from(inp.ncells);
    let mbc = f64::from(inp.min_block_cells);
    if inp.eff_prunable == 0 {
        if inp.ld >= 0 && inp.match_frac > 0.0 && inp.match_frac < 1.0 {
            PreopenCubeEstOut {
                est_cells: pruned_cells(nc, inp.match_frac, 0.0),
                all_blocks: false,
                cube_tf: 0.0,
            }
        } else {
            PreopenCubeEstOut {
                est_cells: nc,
                all_blocks: true,
                cube_tf: 0.0,
            }
        }
    } else if inp.eff_prunable == 1
        && ((inp.rd == 0 && inp.time_frac > 0.0 && inp.time_frac < 1.0)
            || (inp.ld == 0 && inp.hull_frac > 0.0))
    {
        let (est_cells, all_blocks) =
            if inp.ld == 0 && inp.in_zone_keys > 0 && inp.in_zone_keys <= inp.vec_len {
                let block_frac = if inp.min_block_cells > 0 {
                    (f64::from(inp.in_zone_keys) * mbc / nc).min(1.0)
                } else {
                    inp.hull_frac
                };
                (pruned_cells(nc, inp.hull_frac.min(block_frac), mbc), false)
            } else {
                let semi_frac = if inp.key_frac > 0.0 && inp.key_frac < inp.hull_frac {
                    inp.hull_frac
                } else {
                    inp.match_frac
                };
                let frac = if inp.rd == 0 {
                    inp.time_frac
                } else if semi_frac > 0.0 && semi_frac < 1.0 {
                    inp.hull_frac.min(semi_frac)
                } else {
                    inp.hull_frac
                };
                (
                    pruned_cells(nc, frac, mbc),
                    inp.ld == 0 && inp.hull_frac >= 0.9,
                )
            };
        PreopenCubeEstOut {
            est_cells,
            all_blocks,
            cube_tf: if inp.rd == 0 { inp.time_frac } else { 0.0 },
        }
    } else if (inp.eff_prunable & 1) == 0
        && inp.rd > 0
        && inp.time_frac > 0.0
        && inp.time_frac < 1.0
    {
        let frac = if inp.ld >= 0 && inp.match_frac > 0.0 && inp.match_frac < 1.0 {
            inp.time_frac.min(inp.match_frac)
        } else {
            inp.time_frac
        };
        PreopenCubeEstOut {
            est_cells: pruned_cells(nc, frac, mbc),
            all_blocks: false,
            cube_tf: inp.time_frac,
        }
    } else {
        PreopenCubeEstOut {
            est_cells: mbc,
            all_blocks: false,
            cube_tf: 0.0,
        }
    }
}

#[derive(Debug)]
pub struct MapReadSpecAggMasksArgs<'a0, 'a1, 'a2, 'a3> {
    pub meas: &'a0 [i32],
    pub dist_mode: &'a1 [u8],
    pub dist: &'a2 [i32],
    pub bin_mask: &'a3 [u8],
    pub bin_direct: bool,
    pub enum_direct: bool,
    pub cd_bin_meas: u8,
    pub cd_flags: u8,
    pub cd_ndims: u8,
    pub nn_meas: i32,
    pub bcol: i32,
    pub is_per_fact: bool,
    pub has_count_rows_kdim: bool,
    pub dim_mask_in: u16,
}
/// Computes `(dim_mask, meas_mask, dist_mask, need_bins, need_fact)` for `sift_agg_map_build_read_spec`.
pub fn map_read_spec_agg_masks(
    MapReadSpecAggMasksArgs {
        meas,
        dist_mode,
        dist,
        bin_mask,
        bin_direct,
        enum_direct,
        cd_bin_meas,
        cd_flags,
        cd_ndims,
        nn_meas,
        bcol,
        is_per_fact,
        has_count_rows_kdim,
        dim_mask_in,
    }: MapReadSpecAggMasksArgs<'_, '_, '_, '_>,
) -> (u16, u16, u64, bool, bool) {
    let mut dim_mask = dim_mask_in;
    let mut meas_mask = 0u16;
    let mut dist_mask = 0u64;
    let nb = if cd_bin_meas != 0 {
        SIFT_PAG_NBINS + 1
    } else {
        1
    };
    for (j, &m) in meas.iter().enumerate() {
        if (0..SIFT_PREAGG_MAX_MEAS).contains(&m) {
            meas_mask |= 1u16 << (m as u32);
        } else if m < MAP_ROWS_ONLY && m > MAP_DIST_ONLY {
            let d = MAP_DIM_COUNT_BASE - m;
            if (0..16).contains(&d) {
                dim_mask |= 1u16 << (d as u32);
            }
        }
        let dm = dist_mode.get(j).copied().unwrap_or(0);
        let dv = dist.get(j).copied().unwrap_or(-1);
        if dm == DIST_SRC_DIM && dv >= 0 {
            dim_mask |= 1u16 << (dv as u32);
        } else if dm == DIST_SRC_LIST && dv >= 0 {
            let bm = bin_mask.get(j).copied().unwrap_or(0);
            for b in 0..nb {
                if !bin_direct || cd_bin_meas == 0 || ((bm >> b) & 1) != 0 {
                    let slot = if cd_bin_meas != 0 {
                        (dv as usize) * (SIFT_PAG_NBINS + 1) + b
                    } else {
                        dv as usize
                    };
                    if slot < 64 {
                        dist_mask |= 1u64 << slot;
                    }
                }
            }
        }
    }
    if (0..SIFT_PREAGG_MAX_MEAS).contains(&nn_meas) {
        meas_mask |= 1u16 << (nn_meas as u32);
    }
    let need_bins = (bcol >= 0 || bin_direct) && cd_bin_meas != 0;
    let need_fact = (cd_flags & SIFT_PCUBE_PER_FACT) != 0 && (is_per_fact || enum_direct);
    if has_count_rows_kdim {
        dim_mask = ((1u32 << u32::from(cd_ndims)) - 1) as u16;
    }
    (dim_mask, meas_mask, dist_mask, need_bins, need_fact)
}
