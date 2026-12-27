use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::common::host_alloc_in;
use sift_pg_agg_exec::f2_proj::{CSiftPartDesc, SIFT_BOUND_BYTES};
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColPred, SiftZone};
use sift_pg_table::col::api::SiftColSchema;

use super::*;
use sift_abi::{HostF2Scan, HostRel, SiftErrBuf};

/// Preloads per-leaf `SiftZone` arrays referenced by `zones[0..nzones]` (`sift_f2_prune_preload_zones`).
///
/// # Safety
/// All pointers must match `sift_f2_prune_preload_zones`.
pub unsafe extern "C" fn sift_f2_prune_preload_zones(
    rel: *mut HostRel,
    zones: *const CSiftColPrune,
    nzones: c_int,
    part: *const c_void,
    zs: *const c_void,
    mut zone_by_leaf: *mut *mut SiftZone,
) -> *mut *mut SiftZone {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if nzones <= 0 || zs.is_null() || part.is_null() {
            return zone_by_leaf;
        }
        let (ncols, ng) = crate::abi_readers::part_hdr_dims(part);
        let expect_len = (u64::from(ncols)) * (u64::from(ng)) * (size_of::<SiftZone>() as u64);
        if crate::abi_readers::sec_len(zs) != expect_len || ncols == 0 {
            return zone_by_leaf;
        }
        if zone_by_leaf.is_null() {
            zone_by_leaf = host_alloc_in(
                ptr::null_mut(),
                (ncols as usize) * size_of::<*mut SiftZone>(),
                8,
                true,
            )
            .cast::<*mut SiftZone>();
            if zone_by_leaf.is_null() {
                return ptr::null_mut();
            }
        }
        let mut leaves = vec![false; ncols as usize];
        sift_f2_prune_leaves(zones, nzones, leaves.as_mut_ptr());
        let leaf_bytes = (ng as usize) * size_of::<SiftZone>();
        for (leaf, &want) in leaves.iter().enumerate() {
            if !want {
                continue;
            }
            if !(*zone_by_leaf.add(leaf)).is_null() {
                continue;
            }
            let buf = host_alloc_in(ptr::null_mut(), leaf_bytes, 8, false).cast::<SiftZone>();
            if buf.is_null() {
                continue;
            }
            let off = (leaf as u64) * (u64::from(ng)) * (size_of::<SiftZone>() as u64);
            if sift_f2e_pg_part_read_sec(
                rel,
                part,
                zs,
                off,
                leaf_bytes as u64,
                buf.cast::<c_void>(),
                SiftErrBuf::uninit_header().as_mut_ptr(),
            ) {
                *zone_by_leaf.add(leaf) = buf;
            }
        }
        zone_by_leaf
    }
}

/// Returns whether any zone tree excludes granule `g` of `part` (`sift_f2_prune_exclude_part`).
///
/// # Safety
/// All pointers must match `sift_f2_prune_exclude_part`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_prune_exclude_part(
    rel: *mut HostRel,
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
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zones_exclude_part(
    rel: *mut HostRel,
    s: *const HostF2Scan,
    schema: *const SiftColSchema,
    part: *const c_void,
    zs: *const c_void,
    zone_by_leaf: *const *const SiftZone,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() {
            return false;
        }
        let mut zones = ptr::null();
        let mut nzones = 0i32;
        sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones);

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

fn zone_pred_int_bounds(p: &SiftColPred) -> Option<(i64, i64, bool)> {
    if p.op == SIFT_COL_CMP_NOTNULL {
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
        SIFT_COL_CMP_EQ => Some((vi, vi, true)),
        SIFT_COL_CMP_GE => Some((vi, i64::MAX, true)),
        SIFT_COL_CMP_GT => {
            if vi == i64::MAX {
                Some((1, 0, true))
            } else {
                Some((vi + 1, i64::MAX, true))
            }
        }
        SIFT_COL_CMP_LE => Some((i64::MIN, vi, true)),
        SIFT_COL_CMP_LT => {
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
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zones_filter_batch(
    rel: *mut HostRel,
    s: *const HostF2Scan,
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if s.is_null() || ng < 8 || zone_by_leaf.is_null() || gids.is_null() || gds.is_null() {
            return ptr::null_mut();
        }
        let mut zones = ptr::null();
        let mut nzones = 0i32;
        sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones);
        if nzones <= 0 || zones.is_null() {
            return ptr::null_mut();
        }
        let excluded = host_alloc_in(ptr::null_mut(), ng as usize, 1, true).cast::<bool>();
        if excluded.is_null() {
            return ptr::null_mut();
        }
        let (part_ncols, _part_ng) = crate::abi_readers::part_hdr_dims(part);
        let cols = (*schema).cols;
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
                    let z = &*zones.add(zi);
                    if z.has_safe_guard || z.range_head > 0 || z.nkids > 0 || z.npreds <= 0 {
                        continue;
                    }
                    for k in 0..z.npreds as usize {
                        if alive == 0 {
                            break;
                        }
                        let p = &*z.preds.add(k);
                        let leaf = p.col;
                        if leaf < 0 || (leaf as u32) >= part_ncols {
                            continue;
                        }
                        let zl = *zone_by_leaf.add(leaf as usize);
                        if zl.is_null() {
                            continue;
                        }
                        let def = cols.add(leaf as usize);
                        let dr = &*def;
                        if dr.store != SIFT_COLS_INT {
                            continue;
                        }
                        if def_is_range_lane(def) {
                            continue;
                        }
                        if def_has_kinds(dr) {
                            continue;
                        }
                        let Some((lo, hi, is_range)) =
                            zone_pred_int_bounds(&*(p as *const _ as *const SiftColPred))
                        else {
                            continue;
                        };
                        let mut next_alive = 0u64;
                        let mut bits = alive;
                        while bits != 0 {
                            let j = bits.trailing_zeros();
                            bits &= bits - 1;
                            let g = *gids.add((base + j) as usize);
                            let zv = &*zl.add(g as usize);
                            let nrows = crate::abi_readers::gds_nrows(gds, base + j);
                            if sift_f2_exc_blocks_pred(
                                rel,
                                ptr::null_mut(),
                                part,
                                def,
                                p as *const _ as *const SiftColPred,
                                exc,
                                nexc,
                                g,
                                leaf,
                            ) {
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
                                if lo <= hi
                                    && (zv.max_bits as i64) >= lo
                                    && (zv.min_bits as i64) <= hi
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
                    *excluded.add((base + j) as usize) = true;
                    continue;
                }
                let g = *gids.add((base + j) as usize);
                let nrows = crate::abi_readers::gds_nrows(gds, base + j);
                for zi in 0..nzones as usize {
                    if !zone_admits(
                        &src,
                        schema,
                        &*zones.add(zi),
                        g,
                        nrows,
                        exc,
                        nexc,
                        ptr::null(),
                    ) {
                        *excluded.add((base + j) as usize) = true;
                        break;
                    }
                }
            }
            base += 64;
        }
        excluded
    }
}

/// Preloads predicate zones column-major for sparse granule sets (`sift_f2_sparse_preload_zones`).
///
/// # Safety
/// `preds` holds `npreds`; `gids` holds `ng`; `pred_z` and `has_pred_z` hold `ng * npreds.max(1)`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_sparse_preload_zones(
    rel: *mut HostRel,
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
        let cols = (*schema).cols;
        for k in 0..np {
            let col = (*preds.add(k)).col;
            if (*cols.add(col as usize)).store == SIFT_COLS_STR {
                continue;
            }
            let mut prev: Option<usize> = None;
            for j in 0..k {
                if (*preds.add(j)).col == col {
                    prev = Some(j);
                    break;
                }
            }
            for i in 0..ng as usize {
                let dst_idx = i * np + k;
                if let Some(p) = prev {
                    let src_idx = i * np + p;

                    let h = *has_pred_z.add(src_idx);
                    *has_pred_z.add(dst_idx) = h;
                    if h {
                        *pred_z.add(dst_idx) = *pred_z.add(src_idx);
                    }
                } else {
                    let mut zv = SiftZone::default();
                    let g = *gids.add(i);
                    if read_zone(&src, col, g, &mut zv) {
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
pub unsafe extern "C" fn sift_f2_entry_meets_keys(
    e: *const c_void,
    ks: *const CSiftF2KeySetPrefix,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if e.is_null() || ks.is_null() {
            return false;
        }
        if !sift_f2_entry_overlaps(e, ks.cast()) {
            return false;
        }
        let ksr = &*ks;
        if ksr.n_in_vals == 0 && ksr.n <= 1 {
            return true;
        }
        let mut elo = [0u8; SIFT_BOUND_BYTES];
        let mut ehi = [0u8; SIFT_BOUND_BYTES];
        crate::abi_readers::entry_key_bounds(e, elo.as_mut_ptr(), ehi.as_mut_ptr());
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
                return sift_f2_part_overlaps(ptr::from_ref(&desc).cast(), ks.cast());
            }
            let n = ksr.n.max(0) as usize;
            for i in 0..n {
                let r = if n > SIFT_F2_MAX_RANGES {
                    &*ksr.tail.overflow.add(i)
                } else {
                    &ksr.range[i]
                };
                let rlo = if r.has_lo { r.lo.as_ptr() } else { ptr::null() };
                let rhi = if r.has_hi { r.hi.as_ptr() } else { ptr::null() };
                if sift_manifest_overlaps(elo.as_ptr(), ehi.as_ptr(), rlo, rhi) {
                    return true;
                }
            }
            return false;
        }
        desc.key_hi = ehi;
        sift_f2_part_overlaps(ptr::from_ref(&desc).cast(), ks.cast())
    }
}
