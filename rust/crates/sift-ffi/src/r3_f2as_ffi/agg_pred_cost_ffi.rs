//! Thin `ffi_guard`-wrapped C-ABI shims for `preagg_pred.c`, `map_preagg_emit.c`,
//! `preagg_cost.c`, and `preagg_plan.c` (`LookupPlanState`), backed by
//! `#![forbid(unsafe_code)]` `sift_f2_agg`.

use core::ptr;

use sift_f2_agg::map_preagg::emit_cost::PreopenCubeEstInput;
use sift_f2_agg::preagg::cost_model::{
    MapCostShareIn, PriceCubeBaseIn, ScaledCubeStats, compute_map_cost_shares,
    price_matched_cube_base, scale_preagg_cube_stats, stored_equiv_rows_calc,
};
use sift_f2_agg::preagg::plan_live::{LookupPlanState, lookup_elem_leaf_covered};
use sift_f2_agg::preagg_pred::{
    VqSpan, vq_absent_zone_flags, vq_eval_zone, vq_intersect_spans, vq_interval_verdict,
    vq_merge_spans, vq_ranges_implied, vq_span_apply_op, zone_all_float, zone_all_int,
};

use crate::guard::{opt_slice, opt_slice_mut};

/// Opaque Rust-owned `LookupPlanState` replacing 3 PostgreSQL `HTAB`s in `preagg_plan.c`.
#[derive(Debug)]
pub struct F2RsLookupPlanCacheHandle {
    inner: LookupPlanState,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsVqSpanC {
    pub lo: i64,
    pub hi: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsPreopenCubeEstInC {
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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsPreopenCubeEstOutC {
    pub est_cells: f64,
    pub all_blocks: bool,
    pub cube_tf: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsScaledCubeStatsC {
    pub bytes: u64,
    pub est_cells: f64,
    pub cell_size: u32,
    pub ndims: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsPriceCubeBaseInC {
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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsPriceCubeBaseOutC {
    pub stored_scale: f64,
    pub uncovered: f64,
    pub stale_boundary: f64,
    pub boundary: f64,
    pub est_bytes: f64,
    pub est_cells: f64,
    pub linked_ratio: f64,
    pub coverage: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsMapCostShareInC {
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

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2RsMapCostShareOutC {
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

impl From<F2RsPreopenCubeEstInC> for PreopenCubeEstInput {
    #[inline]
    fn from(i: F2RsPreopenCubeEstInC) -> Self {
        Self {
            ncells: i.ncells,
            min_block_cells: i.min_block_cells,
            eff_prunable: i.eff_prunable,
            rd: i.rd,
            ld: i.ld,
            in_zone_keys: i.in_zone_keys,
            hull_frac: i.hull_frac,
            key_frac: i.key_frac,
            time_frac: i.time_frac,
            match_frac: i.match_frac,
            vec_len: i.vec_len,
        }
    }
}

impl From<F2RsPriceCubeBaseInC> for PriceCubeBaseIn {
    #[inline]
    fn from(i: F2RsPriceCubeBaseInC) -> Self {
        Self {
            rows: i.rows,
            linked_rows: i.linked_rows,
            base_rows: i.base_rows,
            manifest_lag: i.manifest_lag,
            granule_rows: i.granule_rows,
            selectivity: i.selectivity,
            residual_frac: i.residual_frac,
            hybrid_used: i.hybrid_used,
            st_bytes: i.st_bytes,
            st_est_cells: i.st_est_cells,
        }
    }
}

impl From<F2RsMapCostShareInC> for MapCostShareIn {
    #[inline]
    fn from(i: F2RsMapCostShareInC) -> Self {
        Self {
            rows: i.rows,
            base_rows: i.base_rows,
            base_bytes: i.base_bytes,
            base_granules: i.base_granules,
            linked_rows: i.linked_rows,
            derived_bytes: i.derived_bytes,
            selectivity: i.selectivity,
            key_share: i.key_share,
            can_prune: i.can_prune,
            has_lookup: i.has_lookup,
            can_prune_key2: i.can_prune_key2,
            is_granule_grain: i.is_granule_grain,
            has_cm: i.has_cm,
            cm_cell_count: i.cm_cell_count,
            cm_avg_cells_per_gran: i.cm_avg_cells_per_gran,
            cm_stream_bytes: i.cm_stream_bytes,
            soa_blk_min: i.soa_blk_min,
            blcksz: i.blcksz,
        }
    }
}

// ---- preagg_pred.c ----

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_zone_all_float(
    op: u32,
    c: f64,
    fmin: f64,
    fmax: f64,
    flags: u32,
    nnull: u32,
) -> bool {
    zone_all_float(op, c, fmin, fmax, flags, nnull)
}

/// # Safety
/// `vals` must cover `nvals` entries when `nvals > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_zone_all_int(
    op: u32,
    vals: *const i64,
    nvals: i32,
    zmin: i64,
    zmax: i64,
    flags: u32,
    nnull: u32,
) -> bool {
    // SAFETY: `vals` covers `nvals` entries.
    zone_all_int(
        op,
        unsafe { opt_slice(vals, nvals.max(0) as usize) },
        zmin,
        zmax,
        flags,
        nnull,
    )
}

/// # Safety
/// `span` must be valid writable memory when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_vq_span_apply_op(
    span: *mut F2RsVqSpanC,
    op: u32,
    k: i64,
) -> bool {
    // SAFETY: `span` is valid when non-null.
    let Some(s) = (unsafe { span.as_mut() }) else {
        return false;
    };
    let mut sp = VqSpan { lo: s.lo, hi: s.hi };
    let ok = vq_span_apply_op(&mut sp, op, k);
    s.lo = sp.lo;
    s.hi = sp.hi;
    ok
}

/// # Safety
/// `spans` must cover `n` writable entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_vq_merge_spans(spans: *mut F2RsVqSpanC, n: i32) -> i32 {
    let mut out = 0i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        // SAFETY: `spans` covers `n` writable entries.
        let sl = unsafe { opt_slice_mut(spans, n.max(0) as usize) };
        let mut tmp: Vec<VqSpan> = sl.iter().map(|s| VqSpan { lo: s.lo, hi: s.hi }).collect();
        let m = vq_merge_spans(&mut tmp);
        for (dst, src) in sl.iter_mut().zip(tmp.iter().take(m)) {
            *dst = F2RsVqSpanC {
                lo: src.lo,
                hi: src.hi,
            };
        }
        out = m as i32;
        Ok(())
    });
    out
}

/// # Safety
/// Buffers must cover their respective counts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_vq_intersect_spans(
    a_lo: *const i64,
    a_hi: *const i64,
    na: i32,
    b: *const F2RsVqSpanC,
    nb: i32,
    out_lo: *mut i64,
    out_hi: *mut i64,
    max_spans: i32,
) -> i32 {
    let mut res = -1i32;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let (nau, nbu, ms) = (
            na.max(0) as usize,
            nb.max(0) as usize,
            max_spans.max(0) as usize,
        );
        // SAFETY: caller guarantees valid buffer lengths for input/output span arrays.
        let m = unsafe {
            let bvec: Vec<VqSpan> = opt_slice(b, nbu)
                .iter()
                .map(|s| VqSpan { lo: s.lo, hi: s.hi })
                .collect();
            vq_intersect_spans(
                opt_slice(a_lo, nau),
                opt_slice(a_hi, nau),
                &bvec,
                opt_slice_mut(out_lo, ms),
                opt_slice_mut(out_hi, ms),
            )
        };
        if let Some(count) = m {
            res = count as i32;
        }
        Ok(())
    });
    res
}

/// # Safety
/// Buffers must cover `nsp` and `nr` entries.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_vq_ranges_implied(
    vq_lo: *const i64,
    vq_hi: *const i64,
    nsp: i32,
    rng_lo: *const i64,
    rng_hi: *const i64,
    nr: u32,
    lo_inc: bool,
    hi_inc: bool,
) -> bool {
    let ns = nsp.max(0) as usize;
    let nru = nr as usize;
    // SAFETY: caller guarantees valid slice bounds.
    unsafe {
        vq_ranges_implied(
            opt_slice(vq_lo, ns),
            opt_slice(vq_hi, ns),
            opt_slice(rng_lo, nru),
            opt_slice(rng_hi, nru),
            lo_inc,
            hi_inc,
        )
    }
}

/// # Safety
/// `vq_lo` and `vq_hi` must cover `nsp` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_vq_interval_verdict(
    vq_lo: *const i64,
    vq_hi: *const i64,
    nsp: i32,
    lo: i64,
    hi: i64,
    nonnull: bool,
) -> u32 {
    let ns = nsp.max(0) as usize;
    // SAFETY: caller guarantees valid slice bounds.
    unsafe { vq_interval_verdict(opt_slice(vq_lo, ns), opt_slice(vq_hi, ns), lo, hi, nonnull) }
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_vq_absent_zone(has_zone: bool, flags: u32) -> u32 {
    vq_absent_zone_flags(has_zone, flags)
}

/// # Safety
/// `vq_lo` and `vq_hi` must cover `nsp` entries.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_vq_eval_zone(
    always_true: bool,
    key_absent: bool,
    vq_lo: *const i64,
    vq_hi: *const i64,
    nsp: i32,
    has_zone: bool,
    exc: bool,
    z_flags: u32,
    z_min: i64,
    z_max: i64,
    z_nnull: u32,
    has_int_range: bool,
) -> u32 {
    let ns = nsp.max(0) as usize;
    // SAFETY: caller guarantees valid slice bounds.
    unsafe {
        vq_eval_zone(
            always_true,
            key_absent,
            opt_slice(vq_lo, ns),
            opt_slice(vq_hi, ns),
            has_zone,
            exc,
            z_flags,
            z_min,
            z_max,
            z_nnull,
            has_int_range,
        )
    }
}

// ---- map_preagg_emit.c ----

// ---- preagg_cost.c ----

/// # Safety
/// Arrays must cover `ncubes` entries.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_scale_preagg_cube_stats(
    have_stats: bool,
    total_bytes: u64,
    sample_part_bytes: u64,
    total_cube_bytes: u64,
    cube_bytes: *const u64,
    cube_cells: *const f64,
    cell_sizes: *const u32,
    ndims: *const u8,
    ncubes: i32,
    selectivity: f64,
    can_prune: bool,
    out: *mut F2RsScaledCubeStatsC,
) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nc = ncubes.max(0) as usize;
        // SAFETY: caller guarantees valid slices of length `nc`.
        unsafe {
            let mut tmp = vec![ScaledCubeStats::default(); nc];
            scale_preagg_cube_stats(
                have_stats,
                total_bytes,
                sample_part_bytes,
                total_cube_bytes,
                opt_slice(cube_bytes, nc),
                opt_slice(cube_cells, nc),
                opt_slice(cell_sizes, nc),
                opt_slice(ndims, nc),
                selectivity,
                can_prune,
                &mut tmp,
            );
            for (dst, src) in opt_slice_mut(out, nc).iter_mut().zip(tmp.iter()) {
                *dst = F2RsScaledCubeStatsC {
                    bytes: src.bytes,
                    est_cells: src.est_cells,
                    cell_size: src.cell_size,
                    ndims: src.ndims,
                };
            }
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_stored_equiv_rows(
    cells: f64,
    bytes: f64,
    uncovered: f64,
    boundary: f64,
    per_cell_work: f64,
    row_work: f64,
    blcksz: f64,
) -> f64 {
    stored_equiv_rows_calc(
        cells,
        bytes,
        uncovered,
        boundary,
        per_cell_work,
        row_work,
        blcksz,
    )
}

/// # Safety
/// `inp` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_price_matched_cube_base(
    inp: *const F2RsPriceCubeBaseInC,
    out: *mut F2RsPriceCubeBaseOutC,
) {
    // SAFETY: caller guarantees `inp` and `out` are valid when non-null.
    let (Some(i), Some(o)) = (unsafe { (inp.as_ref(), out.as_mut()) }) else {
        return;
    };
    let r = price_matched_cube_base(PriceCubeBaseIn::from(*i));
    *o = F2RsPriceCubeBaseOutC {
        stored_scale: r.stored_scale,
        uncovered: r.uncovered,
        stale_boundary: r.stale_boundary,
        boundary: r.boundary,
        est_bytes: r.est_bytes,
        est_cells: r.est_cells,
        linked_ratio: r.linked_ratio,
        coverage: r.coverage,
    };
}

/// # Safety
/// `inp` and `out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_compute_map_cost_shares(
    inp: *const F2RsMapCostShareInC,
    out: *mut F2RsMapCostShareOutC,
) {
    // SAFETY: caller guarantees `inp` and `out` are valid when non-null.
    let (Some(i), Some(o)) = (unsafe { (inp.as_ref(), out.as_mut()) }) else {
        return;
    };
    let r = compute_map_cost_shares(MapCostShareIn::from(*i));
    o.prune_share = r.prune_share;
    o.cell_prune_share = r.cell_prune_share;
    o.eff_cell_share = r.eff_cell_share;
    o.linked_ratio = r.linked_ratio;
    o.min_blk_cells = r.min_blk_cells;
    o.summary_pages = r.summary_pages;
    o.raw_scan_pages = r.raw_scan_pages;
    o.matched_rows = r.matched_rows;
    o.match_frac = r.match_frac;
}

// ---- preagg_plan.c ----

#[unsafe(no_mangle)]
pub extern "C" fn sift_f2rs_lookup_plan_cache_new() -> *mut F2RsLookupPlanCacheHandle {
    Box::into_raw(Box::new(F2RsLookupPlanCacheHandle {
        inner: LookupPlanState::new(),
    }))
}

/// # Safety
/// `h` must be null or a pointer returned by `sift_f2rs_lookup_plan_cache_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_plan_cache_free(h: *mut F2RsLookupPlanCacheHandle) {
    if !h.is_null() {
        // SAFETY: frees caller-owned handle.
        unsafe { drop(Box::from_raw(h)) };
    }
}

/// # Safety
/// `h` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_plan_level_is_fresh(
    h: *const F2RsLookupPlanCacheHandle,
    level: usize,
    parse: usize,
    rtable_len: i32,
) -> bool {
    // SAFETY: `h` is valid when non-null.
    unsafe { h.as_ref() }.is_some_and(|c| c.inner.level_is_fresh(level, parse, rtable_len))
}

/// # Safety
/// `h` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_plan_level_reset(
    h: *mut F2RsLookupPlanCacheHandle,
    level: usize,
    parse: usize,
    rtable_len: i32,
) {
    // SAFETY: `h` is valid when non-null.
    if let Some(c) = unsafe { h.as_mut() } {
        c.inner.level_reset(level, parse, rtable_len);
    }
}

/// # Safety
/// `h` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_plan_level_add_relid(
    h: *mut F2RsLookupPlanCacheHandle,
    level: usize,
    relid: u32,
) {
    // SAFETY: `h` is valid when non-null.
    if let Some(c) = unsafe { h.as_mut() } {
        c.inner.level_add_relid(level, relid);
    }
}

/// # Safety
/// `h` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_plan_level_has_relid(
    h: *const F2RsLookupPlanCacheHandle,
    level: usize,
    relid: u32,
) -> bool {
    // SAFETY: `h` is valid when non-null.
    unsafe { h.as_ref() }.is_some_and(|c| c.inner.level_has_relid(level, relid))
}

/// # Safety
/// `h` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_plan_mark_covered(
    h: *mut F2RsLookupPlanCacheHandle,
    query: usize,
    rtable_len: i32,
) {
    // SAFETY: `h` is valid when non-null.
    if let Some(c) = unsafe { h.as_mut() } {
        c.inner.mark_covered(query, rtable_len);
    }
}

/// # Safety
/// `h` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_plan_is_covered(
    h: *const F2RsLookupPlanCacheHandle,
    query: usize,
    rtable_len: i32,
) -> bool {
    // SAFETY: `h` is valid when non-null.
    unsafe { h.as_ref() }.is_some_and(|c| c.inner.is_covered(query, rtable_len))
}

/// # Safety
/// `dim_leaves` must cover `ndims` entries when `has_cube` is true.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_lookup_elem_leaf_covered(
    leaf: i32,
    raw0: i32,
    raw1: i32,
    out_mask: u8,
    has_cube: bool,
    enum_leaf: u16,
    dim_leaves: *const u16,
    ndims: i32,
) -> bool {
    // SAFETY: `dim_leaves` covers `ndims` entries.
    let dls = unsafe { opt_slice(dim_leaves, ndims.max(0) as usize) };
    lookup_elem_leaf_covered(leaf, [raw0, raw1], out_mask, has_cube, enum_leaf, dls)
}
