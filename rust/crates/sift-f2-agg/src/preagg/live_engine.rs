//! Safe Rust live preagg delta-overlay algorithms for `src/col/f2/agg/preagg_live.c`
//! (`#![forbid(unsafe_code)]`).

pub use crate::preagg_pred::{SIFT_PAG_MONTH_DAY_MAX, SIFT_PAG_MONTH_DAY_MIN};
pub use crate::two_preagg::derived_bind::SIFT_PDIM_MONTH;
pub use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
use sift_f2_preagg::{DimKind, date_month, trunc_stride, trunc_value};

pub use sift_abi::format::SIFT_PDIM_IMAGE32;
pub use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG};

pub const SIFT_CDCOL_IS_NULL: u8 = 1;
pub const SIFT_CDCOL_KIND_MASK: u8 = 6;

pub use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_PER_FACT};

/// Transforms a live scalar dimension value into its cube key representation
/// (`preagg_live.c:sift_preagg_live_dim_transform`).
pub fn live_dim_transform(dk: u8, x: &mut i64, is_null: &mut bool) -> bool {
    if dk == SIFT_PDIM_NULLFLAG {
        *x = i64::from(!*is_null);
        *is_null = false;
        return true;
    }
    if !*is_null && dk == SIFT_PDIM_MONTH {
        if *x < SIFT_PAG_MONTH_DAY_MIN || *x > SIFT_PAG_MONTH_DAY_MAX {
            return false;
        }
        *x = i64::from(date_month(*x as i32));
        return true;
    }
    if !*is_null
        && let Some(kind) = DimKind::from_u8(dk)
        && trunc_stride(kind) != 0
    {
        let Some(v) = trunc_value(kind, *x) else {
            return false;
        };
        *x = v;
    }
    true
}

/// Checks whether two column-delta patches hold identical values (`preagg_live.c:patch_same_val`).
#[derive(Copy, Clone, Debug)]
pub enum LivePatchVal<'a> {
    None,
    Null,
    Int(i64),
    F8(u64),
    Str(&'a [u8]),
    Other(u8),
}

pub fn patch_vals_equal(a: LivePatchVal<'_>, b: LivePatchVal<'_>) -> bool {
    match (a, b) {
        (LivePatchVal::None, LivePatchVal::None) | (LivePatchVal::Null, LivePatchVal::Null) => true,
        (LivePatchVal::Int(x), LivePatchVal::Int(y)) => x == y,
        (LivePatchVal::F8(x), LivePatchVal::F8(y)) => x == y,
        (LivePatchVal::Str(x), LivePatchVal::Str(y)) => x == y,
        _ => false,
    }
}

/// Collects modified/dead rows when `prior_patch` is present (`sift_agg_preagg_live` else-branch).
/// Returns `Ok((n, add, ignored))`, or `Err(1)` for baseline unavailable, `Err(2)` for row limit.
pub fn collect_live_delta_with_prior(
    prior: &[u64],
    dead: &[u64],
    changed: &[u64],
    ignored: &[u64],
    nrows: usize,
    rows_out: &mut [u16],
    mut row_changed: impl FnMut(u16) -> bool,
) -> Result<(u16, u16, u64), u32> {
    let nwords = nrows.div_ceil(64);
    let mut n = 0usize;
    let mut add = 0usize;
    let mut ign = 0u64;
    let cap = rows_out.len();
    for w in 0..nwords {
        let pw = prior.get(w).copied().unwrap_or(0);
        let dw = dead.get(w).copied().unwrap_or(0);
        let cw = changed.get(w).copied().unwrap_or(0);
        let iw = ignored.get(w).copied().unwrap_or(0);
        if (pw & !dw) != 0 {
            return Err(1);
        }
        ign += u64::from((iw & !cw).count_ones());
        let mut mask = (dw | cw) & !pw;
        while mask != 0 {
            let b = mask.trailing_zeros() as usize;
            let r = (w * 64 + b) as u16;
            let is_dead = ((dw >> b) & 1) != 0;
            mask &= mask - 1;
            if !is_dead && !row_changed(r) {
                continue;
            }
            if n >= cap {
                return Err(2);
            }
            rows_out[n] = r;
            n += 1;
            if !is_dead {
                add += 1;
            }
        }
    }
    Ok((n as u16, add as u16, ign))
}

#[derive(Debug)]
pub struct CheckLiveCubeSupportedArgs<'a0> {
    pub stored_live: bool,
    pub has_phys: bool,
    pub has_cond_stream: bool,
    pub cd_nsketches: u8,
    pub reads_sketches: bool,
    pub cd_flags: u8,
    pub cd_ndistinct: u8,
    pub dim_kinds: &'a0 [u8],
}
/// Validates cube eligibility for live delta overlay (`sift_agg_preagg_live`).
/// Returns `None` if supported, or `Some(reason_code)` (`1 = unsupported_cube`, `2 = unsupported_dimension`).
pub fn check_live_cube_supported(
    CheckLiveCubeSupportedArgs {
        stored_live,
        has_phys,
        has_cond_stream,
        cd_nsketches,
        reads_sketches,
        cd_flags,
        cd_ndistinct,
        dim_kinds,
    }: CheckLiveCubeSupportedArgs<'_>,
) -> Option<u8> {
    let elem_pf = cd_flags & (SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_PER_FACT);
    if !stored_live
        || has_phys
        || has_cond_stream
        || (cd_nsketches != 0 && reads_sketches)
        || (elem_pf != 0
            && (cd_ndistinct > 0
                || (cd_flags & SIFT_PCUBE_ELEMENTS) == 0
                || (cd_flags & SIFT_PCUBE_PER_FACT) == 0))
    {
        return Some(1);
    }
    if dim_kinds.contains(&SIFT_PDIM_IMAGE32) {
        return Some(2);
    }
    None
}

#[derive(Debug)]
pub struct ComputeLiveOverlayReserveArgs {
    pub masks_bytes: usize,
    pub gcx_alloc: usize,
    pub gd_data_len: usize,
    pub gran_ncells: u32,
    pub add: u16,
    pub cell_size: usize,
    pub work_cap_sufficient: bool,
    pub dist_cap: usize,
    pub cell_ndist: usize,
    pub n_rows: u16,
    pub ndims: usize,
    pub nmeasures: usize,
    pub ndistinct: usize,
    pub patch_map_bytes: usize,
}
/// Computes the memory reservation estimate for a live preagg overlay (`sift_agg_preagg_live`).
pub fn compute_live_overlay_reserve(
    ComputeLiveOverlayReserveArgs {
        masks_bytes,
        gcx_alloc,
        gd_data_len,
        gran_ncells,
        add,
        cell_size,
        work_cap_sufficient,
        dist_cap,
        cell_ndist,
        n_rows,
        ndims,
        nmeasures,
        ndistinct,
        patch_map_bytes,
    }: ComputeLiveOverlayReserveArgs,
) -> (usize, usize) {
    let total_cells = (gran_ncells as usize).saturating_add(usize::from(add));
    let bytes = total_cells.saturating_mul(cell_size);
    let cells_reserve = if work_cap_sufficient {
        0
    } else {
        bytes.saturating_mul(2)
    };
    let idx_reserve = (gran_ncells as usize).saturating_mul(16 + cell_ndist.saturating_mul(8));
    let row_reserve = usize::from(n_rows)
        .saturating_mul(ndims + nmeasures + ndistinct)
        .saturating_mul(9);
    let reserve = masks_bytes
        .saturating_add(gcx_alloc)
        .saturating_add(gd_data_len)
        .saturating_add(cells_reserve)
        .saturating_add(dist_cap)
        .saturating_add(idx_reserve)
        .saturating_add(row_reserve)
        .saturating_add(patch_map_bytes);
    (bytes, reserve)
}

/// Collects non-dead rows from `rows` into `insert` for non-partial live overlay.
pub fn filter_non_dead_rows(rows: &[u16], dead: &[u64], insert_out: &mut [u16]) -> usize {
    let mut ni = 0usize;
    for &r in rows {
        let w = (r as usize) >> 6;
        let b = (r as usize) & 63;
        let is_dead = w < dead.len() && ((dead[w] >> b) & 1) != 0;
        if !is_dead && ni < insert_out.len() {
            insert_out[ni] = r;
            ni += 1;
        }
    }
    ni
}

/// Evaluates whether a bin cut bucket `f` or `x` falls into (`sift_pag_bin_f8` / `sift_pag_bin_i64`).
#[inline]
pub fn pag_bin_f8(cut: [f64; 2], v: f64) -> usize {
    if v.is_nan() {
        4
    } else if v < cut[0] {
        0
    } else if v == cut[0] {
        1
    } else if v < cut[1] {
        2
    } else if v == cut[1] {
        3
    } else {
        4
    }
}

#[inline]
pub fn pag_bin_i64(cut: [f64; 2], v: i64) -> usize {
    pag_bin_f8(cut, v as f64)
}
