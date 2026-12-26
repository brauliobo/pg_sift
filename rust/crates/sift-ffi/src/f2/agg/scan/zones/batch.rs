use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::agg_exec_f2_ffi::f2_proj::{CSiftPartDesc, SIFT_BOUND_BYTES};
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone};
use crate::f2e_f2agg_ffi::host_alloc_in;

use super::*;
use sift_abi::SiftErrBuf;

/// Preloads per-leaf `SiftZone` arrays referenced by `zones[0..nzones]` (`sift_f2_prune_preload_zones`).
///
/// # Safety
/// All pointers must match `sift_f2_prune_preload_zones`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_prune_preload_zones(
    rel: *mut c_void,
    zones: *const CSiftColPrune,
    nzones: c_int,
    part: *const c_void,
    zs: *const c_void,
    mut zone_by_leaf: *mut *mut SiftZone,
) -> *mut *mut SiftZone {
    if nzones <= 0 || zs.is_null() || part.is_null() {
        return zone_by_leaf;
    }
    // SAFETY: reads part header dimensions directly.
    let (ncols, ng) = unsafe { crate::f2e_f2agg_ffi::part_hdr_dims(part) };
    let expect_len = (u64::from(ncols)) * (u64::from(ng)) * (size_of::<SiftZone>() as u64);
    // SAFETY: non-throwing accessor.
    if unsafe { crate::f2e_f2agg_ffi::sec_len(zs) } != expect_len || ncols == 0 {
        return zone_by_leaf;
    }
    if zone_by_leaf.is_null() {
        // SAFETY: allocates zeroed pointer table in `CurrentMemoryContext`.
        zone_by_leaf = unsafe {
            host_alloc_in(
                ptr::null_mut(),
                (ncols as usize) * size_of::<*mut SiftZone>(),
                8,
                true,
            )
        }
        .cast::<*mut SiftZone>();
        if zone_by_leaf.is_null() {
            return ptr::null_mut();
        }
    }
    let mut leaves = vec![false; ncols as usize];
    // SAFETY: `leaves` has length `ncols`.
    unsafe { sift_f2_prune_leaves(zones, nzones, leaves.as_mut_ptr()) };
    let leaf_bytes = (ng as usize) * size_of::<SiftZone>();
    for (leaf, &want) in leaves.iter().enumerate() {
        if !want {
            continue;
        }
        // SAFETY: `leaf < ncols`.
        if !unsafe { *zone_by_leaf.add(leaf) }.is_null() {
            continue;
        }
        // SAFETY: allocates `ng` zones in `CurrentMemoryContext`.
        let buf =
            unsafe { host_alloc_in(ptr::null_mut(), leaf_bytes, 8, false) }.cast::<SiftZone>();
        if buf.is_null() {
            continue;
        }
        let off = (leaf as u64) * (u64::from(ng)) * (size_of::<SiftZone>() as u64);
        // SAFETY: PG_TRY-guarded C hook reads leaf zones.
        if unsafe {
            sift_f2e_pg_part_read_sec(
                rel,
                part,
                zs,
                off,
                leaf_bytes as u64,
                buf.cast::<c_void>(),
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        } {
            // SAFETY: `leaf < ncols`.
            unsafe { *zone_by_leaf.add(leaf) = buf };
        }
    }
    zone_by_leaf
}

/// Returns whether any zone tree excludes granule `g` of `part` (`sift_f2_prune_exclude_part`).
///
/// # Safety
/// All pointers must match `sift_f2_prune_exclude_part`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_prune_exclude_part(
    rel: *mut c_void,
    zones: *const CSiftColPrune,
    nzones: c_int,
    schema: *const SiftColSchema,
    part: *const c_void,
    zs: *const c_void,
    zone_by_leaf: *const *const SiftZone,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
) -> bool {
    let src = ZoneSrc {
        rel,
        pin: ptr::null_mut(),
        part,
        zs,
        zone_by_leaf,
    };
    // SAFETY: checks whether any zone tree excludes granule `g`.
    unsafe { any_zone_excludes(&src, schema, zones, nzones, g, nrows, exc, nexc) }
}

/// Returns whether any zone tree of `s` excludes granule `g` of `part` (`sift_f2_zones_exclude_part`).
///
/// # Safety
/// All pointers must match `sift_f2_zones_exclude_part`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zones_exclude_part(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const SiftColSchema,
    part: *const c_void,
    zs: *const c_void,
    zone_by_leaf: *const *const SiftZone,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
) -> bool {
    if s.is_null() {
        return false;
    }
    let mut zones: *const CSiftColPrune = ptr::null();
    let mut nzones = 0i32;
    // SAFETY: non-throwing accessor.
    unsafe { sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones) };
    // SAFETY: delegates to `sift_f2_prune_exclude_part`.
    unsafe {
        sift_f2_prune_exclude_part(
            rel,
            zones,
            nzones,
            schema,
            part,
            zs,
            zone_by_leaf,
            g,
            nrows,
            exc,
            nexc,
        )
    }
}

unsafe fn zone_pred_int_bounds(p: &SiftColPred) -> Option<(i64, i64, bool)> {
    if p.op == SIFT_COLOP_NOTNULL {
        return Some((0, 0, false));
    }
    if p.nvals != 1 || p.vals.is_null() {
        return None;
    }
    // SAFETY: `p.vals[0]` is valid.
    let v0 = unsafe { &*p.vals };
    if v0.isnull || v0.overflow {
        return None;
    }
    // SAFETY: integer predicate constant uses union field `i`.
    let vi = unsafe { v0.v.i };
    match p.op {
        SIFT_COLOP_EQ => Some((vi, vi, true)),
        SIFT_COLOP_GE => Some((vi, i64::MAX, true)),
        SIFT_COLOP_GT => {
            if vi == i64::MAX {
                Some((1, 0, true))
            } else {
                Some((vi + 1, i64::MAX, true))
            }
        }
        SIFT_COLOP_LE => Some((i64::MIN, vi, true)),
        SIFT_COLOP_LT => {
            if vi == i64::MIN {
                Some((1, 0, true))
            } else {
                Some((i64::MIN, vi - 1, true))
            }
        }
        _ => None,
    }
}

/// Batch-filters `gids[0..ng]` against `s->zones` (`sift_f2_zones_filter_batch`).
///
/// # Safety
/// All pointers must match `sift_f2_zones_filter_batch`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zones_filter_batch(
    rel: *mut c_void,
    s: *const c_void,
    schema: *const SiftColSchema,
    part: *const c_void,
    zs: *const c_void,
    zone_by_leaf: *const *const SiftZone,
    gids: *const u32,
    gds: *const c_void,
    ng: u32,
    exc: *const c_void,
    nexc: c_int,
) -> *mut bool {
    if s.is_null() || ng < 8 || zone_by_leaf.is_null() || gids.is_null() || gds.is_null() {
        return ptr::null_mut();
    }
    let mut zones: *const CSiftColPrune = ptr::null();
    let mut nzones = 0i32;
    // SAFETY: non-throwing accessor.
    unsafe { sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones) };
    if nzones <= 0 || zones.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: allocates `ng` zeroed bools in `CurrentMemoryContext`.
    let excluded = unsafe { host_alloc_in(ptr::null_mut(), ng as usize, 1, true) }.cast::<bool>();
    if excluded.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: reads part header dimensions directly.
    let (part_ncols, _part_ng) = unsafe { crate::f2e_f2agg_ffi::part_hdr_dims(part) };
    // SAFETY: `schema` is valid.
    let cols = unsafe { (*schema).cols }.cast::<SiftColDef>();
    let src = ZoneSrc {
        rel,
        pin: ptr::null_mut(),
        part,
        zs,
        zone_by_leaf,
    };

    let mut base = 0u32;
    while base < ng {
        let cnt = (ng - base).min(64);
        let mut alive = if cnt == 64 {
            u64::MAX
        } else {
            (1u64 << cnt) - 1
        };

        if cnt >= 8 {
            for zi in 0..nzones as usize {
                if alive == 0 {
                    break;
                }
                // SAFETY: `zi < nzones`.
                let z = unsafe { &*zones.add(zi) };
                if z.has_safe_guard || z.range_head > 0 || z.nkids > 0 || z.npreds <= 0 {
                    continue;
                }
                for k in 0..z.npreds as usize {
                    if alive == 0 {
                        break;
                    }
                    // SAFETY: `k < z.npreds`.
                    let p = unsafe { &*z.preds.add(k) };
                    let leaf = p.col;
                    if leaf < 0 || (leaf as u32) >= part_ncols {
                        continue;
                    }
                    // SAFETY: `leaf < part_ncols`.
                    let zl = unsafe { *zone_by_leaf.add(leaf as usize) };
                    if zl.is_null() {
                        continue;
                    }
                    // SAFETY: `leaf` indexes `cols`.
                    let def = unsafe { cols.add(leaf as usize) };
                    // SAFETY: `def` is valid.
                    let dr = unsafe { &*def };
                    if dr.store != SIFT_COLS_INT {
                        continue;
                    }
                    // SAFETY: `def` is in schema array.
                    if unsafe { def_is_range_lane(def) } {
                        continue;
                    }
                    // SAFETY: `dr` is valid.
                    if unsafe { def_has_kinds(dr) } {
                        continue;
                    }
                    // SAFETY: `p` is valid.
                    let Some((lo, hi, is_range)) =
                        (unsafe { zone_pred_int_bounds(&*(p as *const _ as *const SiftColPred)) })
                    else {
                        continue;
                    };
                    let mut next_alive = 0u64;
                    let mut bits = alive;
                    while bits != 0 {
                        let j = bits.trailing_zeros();
                        bits &= bits - 1;
                        // SAFETY: `base + j < ng`.
                        let g = unsafe { *gids.add((base + j) as usize) };
                        // SAFETY: `g` indexes `zl`.
                        let zv = unsafe { &*zl.add(g as usize) };
                        // SAFETY: `base + j < ng`.
                        let nrows = unsafe { crate::f2e_f2agg_ffi::gds_nrows(gds, base + j) };
                        // SAFETY: checks exceptions blocking `p`.
                        if unsafe {
                            sift_f2_exc_blocks_pred(
                                rel,
                                ptr::null_mut(),
                                part,
                                def,
                                (p as *const _ as *const SiftColPred),
                                exc,
                                nexc,
                                g,
                                leaf,
                            )
                        } {
                            next_alive |= 1u64 << j;
                            continue;
                        }
                        if zv.nnull >= nrows {
                            continue;
                        }
                        if is_range {
                            if !zone_has_int_range(zv) {
                                if (zv.flags & SIFT_ZONE_NONE) == 0 {
                                    next_alive |= 1u64 << j;
                                }
                                continue;
                            }
                            if lo <= hi && (zv.max_bits as i64) >= lo && (zv.min_bits as i64) <= hi
                            {
                                next_alive |= 1u64 << j;
                            }
                        } else {
                            next_alive |= 1u64 << j;
                        }
                    }
                    alive = next_alive;
                }
            }
        }

        for j in 0..cnt {
            if (alive & (1u64 << j)) == 0 {
                // SAFETY: `base + j < ng`.
                unsafe { *excluded.add((base + j) as usize) = true };
                continue;
            }
            // SAFETY: `base + j < ng`.
            let g = unsafe { *gids.add((base + j) as usize) };
            // SAFETY: `base + j < ng`.
            let nrows = unsafe { crate::f2e_f2agg_ffi::gds_nrows(gds, base + j) };
            for zi in 0..nzones as usize {
                // SAFETY: `zi < nzones`.
                if !unsafe {
                    zone_admits(
                        &src,
                        schema,
                        &*zones.add(zi),
                        g,
                        nrows,
                        exc,
                        nexc,
                        ptr::null(),
                    )
                } {
                    // SAFETY: `base + j < ng`.
                    unsafe { *excluded.add((base + j) as usize) = true };
                    break;
                }
            }
        }
        base += 64;
    }
    excluded
}

/// Preloads predicate zones column-major for sparse granule sets (`sift_f2_sparse_preload_zones`).
///
/// # Safety
/// `preds` holds `npreds`; `gids` holds `ng`; `pred_z` and `has_pred_z` hold `ng * npreds.max(1)`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_sparse_preload_zones(
    rel: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    schema: *const SiftColSchema,
    preds: *const SiftColPred,
    npreds: c_int,
    gids: *const u32,
    ng: u32,
    pred_z: *mut SiftZone,
    has_pred_z: *mut bool,
) {
    if zs.is_null() || npreds <= 0 || schema.is_null() || preds.is_null() || gids.is_null() {
        return;
    }
    let src = ZoneSrc {
        rel,
        pin: ptr::null_mut(),
        part,
        zs,
        zone_by_leaf: ptr::null(),
    };
    let np = npreds as usize;
    // SAFETY: `schema` is valid.
    let cols = unsafe { (*schema).cols }.cast::<SiftColDef>();
    for k in 0..np {
        // SAFETY: `k < np`.
        let col = unsafe { (*preds.add(k)).col };
        // SAFETY: `col` indexes `cols`.
        if unsafe { (*cols.add(col as usize)).store } == SIFT_COLS_STR {
            continue;
        }
        let mut prev: Option<usize> = None;
        for j in 0..k {
            // SAFETY: `j < k < np`.
            if unsafe { (*preds.add(j)).col } == col {
                prev = Some(j);
                break;
            }
        }
        for i in 0..ng as usize {
            let dst_idx = i * np + k;
            if let Some(p) = prev {
                let src_idx = i * np + p;
                // SAFETY: `src_idx` and `dst_idx` are within `has_pred_z` and `pred_z`.
                unsafe {
                    let h = *has_pred_z.add(src_idx);
                    *has_pred_z.add(dst_idx) = h;
                    if h {
                        *pred_z.add(dst_idx) = *pred_z.add(src_idx);
                    }
                }
            } else {
                let mut zv = SiftZone::default();
                // SAFETY: `i < ng`.
                let g = unsafe { *gids.add(i) };
                // SAFETY: reads zone `(col, g)`.
                if unsafe { read_zone(&src, col, g, &mut zv) } {
                    // SAFETY: `dst_idx` is within `pred_z` and `has_pred_z`.
                    unsafe {
                        *pred_z.add(dst_idx) = zv;
                        *has_pred_z.add(dst_idx) = true;
                    }
                }
            }
        }
    }
}

/// Checks whether partition entry `e` overlaps key set `ks` (`sift_f2_entry_meets_keys`).
///
/// # Safety
/// `e` and `ks` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_entry_meets_keys(
    e: *const c_void,
    ks: *const CSiftF2KeySetPrefix,
) -> bool {
    if e.is_null() || ks.is_null() {
        return false;
    }
    // SAFETY: `e` and `ks` are valid.
    if !unsafe { sift_f2_entry_overlaps(e, ks.cast()) } {
        return false;
    }
    // SAFETY: `ks` is valid.
    let ksr = unsafe { &*ks };
    if ksr.n_in_vals == 0 && ksr.n <= 1 {
        return true;
    }
    let mut elo = [0u8; SIFT_BOUND_BYTES];
    let mut ehi = [0u8; SIFT_BOUND_BYTES];
    // SAFETY: non-throwing C accessor copies `e->key_lo` and `e->key_hi`.
    unsafe { crate::f2e_f2agg_ffi::entry_key_bounds(e, elo.as_mut_ptr(), ehi.as_mut_ptr()) };
    let hi_inf = ehi.iter().all(|&b| b == 0);

    let mut desc = CSiftPartDesc {
        part_gen: u64::MAX,
        level: 0,
        ext_flags: 0,
        flags: 0,
        header_blk: 0,
        dv_blk: 0,
        dv_nblocks: 0,
        dv_gen: 0,
        min_xid: 0,
        max_xid: 0,
        dv_max_xid: 0,
        nrows: 0,
        ndead: 0,
        nbytes: 0,
        key_lo: elo,
        key_hi: if hi_inf {
            [0xff; SIFT_BOUND_BYTES]
        } else {
            ehi
        },
        time_min: [0; 2],
        time_max: [0; 2],
        tid_min: 0,
        tid_max: 0,
        col_delta_blk: 0,
        col_delta_nblocks: 0,
        col_delta_gen: 0,
        ngranules: 0,
        section_flags: 0,
        dv_nrows: 0,
        dv_time_min: 0,
        dv_time_max: 0,
        variant_exact_mask: 0,
        member_min: 0,
        member_max: 0,
        member_bloom: [0; 4],
    };

    if hi_inf {
        if ksr.n_in_vals > 0 {
            // SAFETY: `desc` and `ks` are valid.
            return unsafe { sift_f2_part_overlaps(ptr::from_ref(&desc).cast(), ks.cast()) };
        }
        let n = ksr.n.max(0) as usize;
        for i in 0..n {
            let r = if n > SIFT_F2_MAX_RANGES {
                // SAFETY: when `n > SIFT_F2_MAX_RANGES`, `tail.overflow` holds `n` ranges.
                unsafe { &*ksr.tail.overflow.add(i) }
            } else {
                &ksr.range[i]
            };
            let rlo = if r.has_lo { r.lo.as_ptr() } else { ptr::null() };
            let rhi = if r.has_hi { r.hi.as_ptr() } else { ptr::null() };
            // SAFETY: checks manifest key overlap.
            if unsafe { sift_manifest_overlaps(elo.as_ptr(), ehi.as_ptr(), rlo, rhi) } {
                return true;
            }
        }
        return false;
    }
    desc.key_hi = ehi;
    // SAFETY: `desc` and `ks` are valid.
    unsafe { sift_f2_part_overlaps(ptr::from_ref(&desc).cast(), ks.cast()) }
}
