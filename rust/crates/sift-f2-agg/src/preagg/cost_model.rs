//! Safe Rust derived pre-aggregate cost model (`src/col/f2/agg/preagg_cost.c`).
//!
//! Replaces `scale_cube_stats`, `stored_equiv_rows`, `price_matched_cube` core arithmetic,
//! and `sift_agg_derived_map_preagg_cost` cell-share / I/O work calculations.

/// One scaled cube statistics record (`SiftPreaggCubeStats`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ScaledCubeStats {
    pub bytes: u64,
    pub est_cells: f64,
    pub cell_size: u32,
    pub ndims: u8,
}

#[derive(Debug)]
pub struct ScalePreaggCubeStatsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub have_stats: bool,
    pub total_bytes: u64,
    pub sample_part_bytes: u64,
    pub total_cube_bytes: u64,
    pub cube_bytes: &'a0 [u64],
    pub cube_cells: &'a1 [f64],
    pub cell_sizes: &'a2 [u32],
    pub ndims: &'a3 [u8],
    pub selectivity: f64,
    pub can_prune: bool,
    pub out: &'a4 mut [ScaledCubeStats],
}
/// Scales per-cube byte and cell estimates for a candidate derived `sift_preagg` index
/// (`preagg_cost.c:scale_cube_stats`).
pub fn scale_preagg_cube_stats(
    ScalePreaggCubeStatsArgs {
        have_stats,
        total_bytes,
        sample_part_bytes,
        total_cube_bytes,
        cube_bytes,
        cube_cells,
        cell_sizes,
        ndims,
        selectivity,
        can_prune,
        out,
    }: ScalePreaggCubeStatsArgs<'_, '_, '_, '_, '_>,
) {
    let sel = if can_prune { selectivity } else { 1.0 };
    let ncubes = cell_sizes.len().min(ndims.len()).min(out.len());
    if ncubes == 0 {
        return;
    }
    let part_scale = if have_stats {
        if sample_part_bytes > 0 {
            ((total_bytes as f64) / (sample_part_bytes as f64)).max(1.0)
        } else if total_cube_bytes > 0 {
            (total_bytes as f64) / (total_cube_bytes as f64)
        } else {
            1.0
        }
    } else {
        1.0
    };
    for k in 0..ncubes {
        let cell = cell_sizes[k];
        let (bytes, cells) = if have_stats && k < cube_bytes.len() && k < cube_cells.len() {
            (
                (cube_bytes[k] as f64) * part_scale * sel,
                cube_cells[k] * part_scale * sel,
            )
        } else {
            let b = ((total_bytes as f64) / (ncubes as f64)) * sel;
            let c = b / f64::from(cell).max(1.0);
            (b, c)
        };
        out[k] = ScaledCubeStats {
            bytes: bytes.max(0.0) as u64,
            est_cells: cells,
            cell_size: cell,
            ndims: ndims[k],
        };
    }
}

/// Computes row-scan equivalent work of answering from a stored cube
/// (`preagg_cost.c:stored_equiv_rows`).
#[inline]
pub fn stored_equiv_rows_calc(
    cells: f64,
    bytes: f64,
    uncovered: f64,
    boundary: f64,
    per_cell_work: f64,
    row_work: f64,
    blcksz: f64,
) -> f64 {
    let fixed_startup = 16.0;
    let io_equiv = bytes / blcksz;
    uncovered + boundary + fixed_startup + io_equiv + cells.max(1.0) * per_cell_work / row_work
}

/// Inputs for `price_matched_cube` boundary & coverage arithmetic.
#[derive(Copy, Clone, Debug, Default)]
pub struct PriceCubeBaseIn {
    pub rows: f64,
    pub linked_rows: u64,
    pub base_rows: u64,
    pub manifest_lag: u64,
    pub granule_rows: u64,
    pub selectivity: f64,
    pub residual_frac: f64,
    pub hybrid_used: bool,
    pub st_bytes: u64,
    pub st_est_cells: f64,
}

/// Computed coverage, uncovered/boundary row counts, and scaled byte/cell estimates.
#[derive(Copy, Clone, Debug, Default)]
pub struct PriceCubeBaseOut {
    pub stored_scale: f64,
    pub uncovered: f64,
    pub stale_boundary: f64,
    pub boundary: f64,
    pub est_bytes: f64,
    pub est_cells: f64,
    pub linked_ratio: f64,
    pub coverage: f64,
}

/// Computes coverage, uncovered rows, stale/hybrid boundaries, and scaled byte/cell counts
/// (`preagg_cost.c:price_matched_cube`).
pub fn price_matched_cube_base(i: PriceCubeBaseIn) -> PriceCubeBaseOut {
    let covered = i.rows.min(i.linked_rows as f64);
    let base_uncovered = if i.base_rows > i.linked_rows {
        ((i.base_rows - i.linked_rows) as f64) * i.selectivity
    } else {
        0.0
    };
    let residual_rows = if i.residual_frac > 0.0 {
        covered * i.residual_frac
    } else {
        0.0
    };
    let stored_scale = (1.0 - i.residual_frac).max(0.0);
    let uncovered = (i.rows - covered).max(0.0).max(base_uncovered) + residual_rows;
    let g_rows = i.granule_rows as f64;
    let stale_boundary = if i.manifest_lag > 0 {
        (covered * 0.25).min(g_rows * (i.manifest_lag.min(64) as f64))
    } else {
        0.0
    };
    let hybrid_boundary = if i.hybrid_used {
        (covered * 0.25).min(g_rows)
    } else {
        0.0
    };
    let boundary = hybrid_boundary + stale_boundary;
    let est_bytes = (i.st_bytes as f64) * stored_scale;
    let est_cells = i.st_est_cells * stored_scale;
    let linked_ratio = if i.rows > 0.0 { covered / i.rows } else { 0.0 };
    PriceCubeBaseOut {
        stored_scale,
        uncovered,
        stale_boundary,
        boundary,
        est_bytes,
        est_cells,
        linked_ratio,
        coverage: linked_ratio * stored_scale,
    }
}

/// Inputs for `sift_agg_derived_map_preagg_cost` pruning/share & page-work estimation.
#[derive(Copy, Clone, Debug, Default)]
pub struct MapCostShareIn {
    pub rows: f64,
    pub base_rows: u64,
    pub base_bytes: u64,
    pub base_granules: u32,
    pub linked_rows: u64,
    pub derived_bytes: u64,
    pub selectivity: f64,
    pub key_share: f64,
    pub can_prune: bool,
    pub has_lookup: bool,
    pub can_prune_key2: bool,
    pub is_granule_grain: bool,
    pub has_cm: bool,
    pub cm_cell_count: u64,
    pub cm_avg_cells_per_gran: u32,
    pub cm_stream_bytes: u64,
    pub soa_blk_min: u32,
    pub blcksz: u32,
}

/// Output shares and page/cell estimates for `sift_agg_derived_map_preagg_cost`.
#[derive(Copy, Clone, Debug, Default)]
pub struct MapCostShareOut {
    pub prune_share: f64,
    pub cell_prune_share: f64,
    pub eff_cell_share: f64,
    pub linked_ratio: f64,
    pub min_blk_cells: f64,
    pub summary_pages: f64,
    pub raw_scan_pages: f64,
    pub matched_rows: f64,
    pub match_frac: f64,
}

/// Computes `prune_share`, `eff_cell_share`, `summary_pages`, `raw_scan_pages`, and `matched_rows`
/// (`preagg_cost.c:sift_agg_derived_map_preagg_cost`).
pub fn compute_map_cost_shares(i: MapCostShareIn) -> MapCostShareOut {
    let scan_share = if i.base_rows > 0 {
        (i.rows / (i.base_rows as f64)).min(1.0)
    } else {
        i.selectivity
    };
    let eff_share = if i.key_share > 0.0 && i.key_share < 1.0 {
        scan_share.min(i.key_share)
    } else {
        scan_share
    };
    let prune_share = if i.can_prune && eff_share > 0.0 && eff_share < 1.0 {
        eff_share
    } else {
        1.0
    };
    let cell_prune_share = if i.can_prune_key2 {
        if prune_share < scan_share {
            prune_share * i.selectivity
        } else {
            prune_share.min(i.selectivity)
        }
    } else if i.can_prune && !i.has_lookup && i.selectivity > 0.0 && i.selectivity < 1.0 {
        prune_share.min(i.selectivity)
    } else {
        prune_share
    };
    let linked_ratio = if i.rows > 0.0 {
        i.rows.min(i.linked_rows as f64) / i.rows
    } else {
        0.0
    };
    let est_grans = if i.has_cm && i.is_granule_grain && i.base_granules > 0 {
        (f64::from(i.base_granules) * prune_share).max(1.0)
    } else {
        0.0
    };
    let gran_cells = if i.has_cm && i.base_granules > 0 {
        if i.cm_avg_cells_per_gran > 0 {
            f64::from(i.cm_avg_cells_per_gran)
        } else {
            (i.cm_cell_count as f64) / f64::from(i.base_granules)
        }
    } else {
        0.0
    };
    let min_blk_cells = if est_grans > 0.0 {
        est_grans * gran_cells.min(f64::from(i.soa_blk_min))
    } else {
        0.0
    };
    let eff_cell_share = if i.has_cm && i.cm_cell_count > 0 && min_blk_cells > 0.0 {
        cell_prune_share
            .max(min_blk_cells / (i.cm_cell_count as f64))
            .min(1.0)
    } else {
        cell_prune_share
    };
    let blcksz = f64::from(i.blcksz.max(1));
    let cube_bytes = if i.has_cm {
        if i.derived_bytes > 0 {
            (i.cm_stream_bytes as f64).min(i.derived_bytes as f64)
        } else {
            i.cm_stream_bytes as f64
        }
    } else {
        0.0
    };
    let one_gran_bytes = if i.has_cm && i.is_granule_grain && i.base_granules > 0 {
        cube_bytes / f64::from(i.base_granules)
    } else {
        0.0
    };
    let summary_bytes = if i.has_cm {
        (cube_bytes * prune_share).max(one_gran_bytes)
    } else {
        0.0
    };
    let summary_pages = if summary_bytes > 0.0 {
        (summary_bytes / blcksz).ceil().max(1.0)
    } else {
        0.0
    };
    let base_bytes = i.base_bytes as f64;
    let raw_scan_bytes = if base_bytes > 0.0 {
        let floor = if i.base_granules > 0 {
            base_bytes / f64::from(i.base_granules)
        } else {
            0.0
        };
        (base_bytes * prune_share).max(floor)
    } else {
        0.0
    };
    let raw_scan_pages = if raw_scan_bytes > 0.0 {
        (raw_scan_bytes / blcksz).ceil().max(1.0)
    } else {
        0.0
    };
    let est_rows = if i.base_rows > 0 {
        i.base_rows as f64
    } else {
        i.rows.max(1.0)
    };
    let match_frac = if i.base_rows > 0 { i.selectivity } else { 1.0 };
    let matched_rows = (est_rows * prune_share).max(1.0);

    MapCostShareOut {
        prune_share,
        cell_prune_share,
        eff_cell_share,
        linked_ratio,
        min_blk_cells,
        summary_pages,
        raw_scan_pages,
        matched_rows,
        match_frac,
    }
}
