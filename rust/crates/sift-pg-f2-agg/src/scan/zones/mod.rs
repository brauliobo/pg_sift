//! C-ABI FFI cutover for `src/col/f2/scan/zones.c` (`col/f2/scan/int.h`, `col/f2/store/scan.h`):
//! multi-range / disjunctive zone pruning trees (`SiftColPrune`), zone preloading,
//! SIMD batch zone filtering, and partition-entry key-set overlap checks.

pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_f2scan_zones, sift_f2e_pg_pin_range_zone, sift_f2e_pg_pin_zones,
    sift_f2e_pg_scan_set_dyn_preds, sift_f2e_pg_scan_set_zones,
};
pub(crate) mod agg_zones;
pub(crate) mod batch;
pub(crate) mod ext_preds;

pub use agg_zones::*;
pub use batch::*;
pub use ext_preds::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::{ptr, slice};

use crate::source::pred::set_meets_i64;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_GE, SIFT_COL_CMP_GT, SIFT_COL_CMP_LE, SIFT_COL_CMP_LT,
    SIFT_COL_CMP_NOTNULL, SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLS_INT, SIFT_COLS_STR,
    SIFT_COLT_INT8, SIFT_COLT_VARLENA,
};
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{HostRel, SiftErrBuf};
use sift_pg_agg_exec::sip::sift_sip_probe_granule;
use sift_pg_f2_storage::manifest::core::sift_manifest_overlaps;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
use sift_pg_f2_storage::storage::part::prune::{sift_f2_entry_overlaps, sift_f2_part_overlaps};
use sift_pg_table::col::api::SiftColSchema;

use sift_pg_f2_storage::storage::abi::consts::SIFT_F2_MAX_RANGES;

/// C-ABI mirror of `SiftColPrune` (`src/col/api/source.h`).
pub use sift_pg_f2_storage::storage::part::pull_prune::abi::CSiftColPrune;

pub use sift_pg_f2_storage::host::CSiftF2KeyRange;

pub use sift_pg_f2_storage::host::CSiftF2KeySetTail;

pub use sift_pg_f2_storage::host::CSiftF2KeySetPrefix;

#[derive(Copy, Clone, Debug)]
struct ZoneSrc {
    rel: *mut HostRel,
    pin: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    zone_by_leaf: *const *const SiftZone,
}

#[allow(clippy::too_many_arguments)]
#[inline]
unsafe fn sift_f2_exc_blocks_pred(
    rel: *mut HostRel,
    pin: *mut c_void,
    part: *const c_void,
    def: *const SiftColDef,
    p: *const SiftColPred,
    exc: *const c_void,
    nexc: c_int,
    g: u32,
    leaf: c_int,
) -> bool {
    unsafe {
        sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_blocks_pred(
            rel,
            pin,
            part.cast(),
            def.cast(),
            p.cast(),
            exc.cast(),
            nexc,
            g,
            leaf,
        )
    }
}

use crate::leaf::scan_api::sift_f2e_pg_part_read_sec;

use crate::preagg::dist::zone_has_int_range;

#[inline]
unsafe fn def_is_range_lane(d: *const SiftColDef) -> bool {
    // SAFETY: `d` is valid in its schema array.
    let dr = unsafe { &*d };
    if dr.lane == 0 || (dr.flags & SIFT_COLD_SHAPE) == 0 {
        return false;
    }
    // SAFETY: head leaf sits `dr.lane` entries before `d`.
    let head = unsafe { &*d.sub(usize::from(dr.lane)) };
    head.lane == 0
        && head.col_type == SIFT_COLT_VARLENA
        && (head.flags & SIFT_COLD_SHAPE) != 0
        && (head.flags & SIFT_COLD_NET) == 0
        && head.lanes == 3
}

use crate::preagg::elem::def_has_kinds;

/// Sets zone-pruning trees on an `IndexScanDesc` (`sift_f2_scan_set_zones`).
///
/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
pub(crate) unsafe fn scan_set_zones_impl(
    scan: *mut c_void,
    zones: *const CSiftColPrune,
    nzones: c_int,
) {
    // SAFETY: non-throwing C setter on `F2Scan`.
    unsafe { sift_f2e_pg_scan_set_zones(scan, zones, nzones) };
}

/// Sets dynamic JSONB predicates on an `IndexScanDesc` (`sift_f2_scan_set_dyn_preds`).
///
/// # Safety
/// `scan` must be a valid `IndexScanDesc`.
pub unsafe extern "C" fn sift_f2_scan_set_dyn_preds(
    scan: *mut c_void,
    preds: *const c_void,
    npreds: c_int,
) {
    // SAFETY: non-throwing C setter on `F2Scan`.
    unsafe { sift_f2e_pg_scan_set_dyn_preds(scan, preds, npreds) };
}

#[allow(clippy::too_many_arguments)]
unsafe fn table_range_admits(
    rel: *mut HostRel,
    pin: *mut c_void,
    z: &CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
    phys: *const i16,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let head = z.range_head - 1;
        let leaf = if phys.is_null() {
            head
        } else {
            i32::from(*phys.add(head as usize))
        };
        if leaf < 0 {
            return true;
        }
        let mut nvalues = 0u32;
        let mut rmin = [0i64; 2];
        let mut rmax = [0i64; 2];
        if !sift_f2e_pg_pin_range_zone(
            rel,
            pin,
            g,
            leaf,
            z.range_type,
            &mut nvalues,
            rmin.as_mut_ptr(),
            rmax.as_mut_ptr(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        ) {
            return true;
        }
        if nvalues == 0 {
            return false;
        }
        let empty_cstr = c"".as_ptr();
        let d = SiftColDef {
            id: 0,
            parent: -1,
            kind: 0,
            store: SIFT_COLS_INT,
            flags: 0,
            attno: 0,
            col_type: SIFT_COLT_INT8,
            path: empty_cstr,
            scale: 0,
            lanes: 0,
            lane: 0,
            name: ptr::null(),
        };
        for k in 0..z.npreds.max(0) as usize {
            let pk = z.preds.add(k);
            let b = ((*pk).col - z.range_head) as usize;
            if b >= 2 {
                continue;
            }
            let zone = SiftZone {
                min_bits: rmin[b] as u64,
                max_bits: rmax[b] as u64,
                nnull: nrows.saturating_sub(nvalues),
                flags: 0,
            };
            let has_exc =
                sift_f2_exc_blocks_pred(rel, pin, ptr::null(), &d, pk.cast(), exc, nexc, g, leaf);
            if sift_f2_zone_verdict(&d, pk.cast(), &zone, nrows, has_exc, ptr::null_mut())
                == ZoneVerdict::ZNone
            {
                return false;
            }
        }
        true
    }
}

fn read_zone(src: &ZoneSrc, leaf: c_int, g: u32, out: &mut SiftZone) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if leaf < 0 {
            return false;
        }
        if !src.pin.is_null() {
            let zones = sift_f2e_pg_pin_zones(
                src.rel,
                src.pin,
                leaf,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            );
            if zones.is_null() {
                return false;
            }
            *out = *zones.add(g as usize);
            return true;
        }
        let mut ncols = 0u32;
        let mut ng = 0u32;
        if !src.part.is_null() {
            let (_nc, _ng) = crate::abi_readers::part_hdr_dims(src.part);
            ncols = _nc;
            ng = _ng;
        }
        if !src.zone_by_leaf.is_null() {
            if (leaf as u32) >= ncols {
                return false;
            }
            let zl = *src.zone_by_leaf.add(leaf as usize);
            if zl.is_null() {
                return false;
            }
            *out = *zl.add(g as usize);
            return true;
        }
        if src.zs.is_null() || (leaf as u32) >= ncols {
            return false;
        }
        let expect_len = (u64::from(ncols)) * (u64::from(ng)) * (size_of::<SiftZone>() as u64);
        if crate::abi_readers::sec_len(src.zs) != expect_len {
            return false;
        }
        let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * (size_of::<SiftZone>() as u64);

        sift_f2e_pg_part_read_sec(
            src.rel,
            src.part,
            src.zs,
            off,
            size_of::<SiftZone>() as u64,
            ptr::from_mut(out).cast::<c_void>(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn zone_admits(
    src: &ZoneSrc,
    schema: *const SiftColSchema,
    z: &CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
    phys: *const i16,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if z.has_safe_guard {
            let leaf = if phys.is_null() {
                z.safe_col
            } else {
                i32::from(*phys.add(z.safe_col as usize))
            };
            let mut zv = SiftZone::default();
            if !read_zone(src, leaf, g, &mut zv) {
                return true;
            }
            if sift_f2_exc_has(exc.cast(), nexc, g, leaf) {
                return true;
            }
            if (zv.flags & SIFT_ZONE_NONE) == 0 {
                if !zone_has_int_range(&zv) {
                    return true;
                }
                if !crate::abi_readers::time_bound_zone_safe(
                    z.safe_type,
                    z.safe_allow_inf,
                    z.safe_lo,
                    z.safe_hi,
                    zv.min_bits as i64,
                    zv.max_bits as i64,
                ) {
                    return true;
                }
            }
        }

        if !z.sip.is_null() || !z.set.is_null() {
            let leaf = if phys.is_null() {
                z.key_col
            } else {
                i32::from(*phys.add(z.key_col as usize))
            };
            let mut zv = SiftZone::default();
            let got_zone = read_zone(src, leaf, g, &mut zv);
            let has_exc = got_zone && sift_f2_exc_has(exc.cast(), nexc, g, leaf);
            if got_zone && !has_exc && zone_has_int_range(&zv) {
                let zmin = zv.min_bits as i64;
                let zmax = zv.max_bits as i64;
                let keep = if !z.sip.is_null() {
                    sift_sip_probe_granule(z.sip.cast(), zmin, zmax, z.sip_stats.cast())
                } else {
                    let sl = slice::from_raw_parts(z.set, z.nset as usize);
                    set_meets_i64(sl, zmin, zmax)
                };
                if !keep {
                    return false;
                }
            }
        }

        if z.range_head > 0 {
            if !src.pin.is_null() {
                if !table_range_admits(src.rel, src.pin, z, g, nrows, exc, nexc, phys) {
                    return false;
                }
            }
        } else if !schema.is_null() {
            let cols = (*schema).cols;
            for k in 0..z.npreds.max(0) as usize {
                let p = z.preds.add(k);
                let pcol = (*p).col;
                let leaf = if phys.is_null() {
                    pcol
                } else {
                    i32::from(*phys.add(pcol as usize))
                };
                let mut zv = SiftZone::default();
                if !read_zone(src, leaf, g, &mut zv) {
                    continue;
                }
                let def = cols.add(pcol as usize);
                let has_exc = sift_f2_exc_blocks_pred(
                    src.rel,
                    src.pin,
                    src.part,
                    def,
                    p.cast(),
                    exc,
                    nexc,
                    g,
                    leaf,
                );
                if def_is_range_lane(def) && zv.nnull > 0 {
                    let lane = c_int::from((*def).lane);
                    let head = if phys.is_null() {
                        leaf - lane
                    } else {
                        i32::from(*phys.add((pcol - lane) as usize))
                    };
                    let mut hv = SiftZone::default();
                    if !read_zone(src, head, g, &mut hv) || zv.nnull > hv.nnull {
                        continue;
                    }
                    let hdef = cols.add((pcol - lane) as usize);
                    if sift_f2_exc_blocks_pred(
                        src.rel,
                        src.pin,
                        src.part,
                        hdef,
                        p.cast(),
                        exc,
                        nexc,
                        g,
                        head,
                    ) {
                        continue;
                    }
                }
                if sift_f2_zone_verdict(def, p.cast(), &zv, nrows, has_exc, ptr::null_mut())
                    == ZoneVerdict::ZNone
                {
                    return false;
                }
            }
        }

        for kid in sift_pg_base::guard::opt_slice(z.kids, z.nkids.max(0) as usize) {
            if zone_admits(src, schema, kid, g, nrows, exc, nexc, phys) == z.any {
                return z.any;
            }
        }
        !z.any || z.nkids == 0
    }
}

/// Tests whether granule `g` of pinned part `pin` satisfies zone tree `z` (`sift_f2_zone_admits`).
///
/// # Safety
/// All pointers must match `sift_f2_zone_admits`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zone_admits(
    rel: *mut HostRel,
    schema: *const SiftColSchema,
    pin: *mut c_void,
    z: *const CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
    phys: *const i16,
) -> bool {
    if z.is_null() {
        return true;
    }
    let src = ZoneSrc {
        rel,
        pin,
        part: ptr::null(),
        zs: ptr::null(),
        zone_by_leaf: ptr::null(),
    };
    // SAFETY: `z` is non-null.
    unsafe { zone_admits(&src, schema, &*z, g, nrows, exc, nexc, phys) }
}

unsafe fn tree_leaves(z: &CSiftColPrune, leaves: *mut bool) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if z.has_safe_guard && z.safe_col >= 0 {
            *leaves.add(z.safe_col as usize) = true;
        }
        if (!z.sip.is_null() || !z.set.is_null()) && z.key_col >= 0 {
            *leaves.add(z.key_col as usize) = true;
        }
        if z.range_head > 0 {
            *leaves.add((z.range_head - 1) as usize) = true;
        } else {
            for k in 0..z.npreds.max(0) as usize {
                let col = (*z.preds.add(k)).col;
                if col >= 0 {
                    *leaves.add(col as usize) = true;
                }
            }
        }
        for i in 0..z.nkids.max(0) as usize {
            tree_leaves(&*z.kids.add(i), leaves);
        }
    }
}

/// Marks all leaf indices referenced by `zones[0..nzones]` in `leaves` (`sift_f2_prune_leaves`).
///
/// # Safety
/// `zones` holds `nzones` entries; `leaves` covers all referenced column indices.
pub unsafe extern "C" fn sift_f2_prune_leaves(
    zones: *const CSiftColPrune,
    nzones: c_int,
    leaves: *mut bool,
) {
    if zones.is_null() || leaves.is_null() || nzones <= 0 {
        return;
    }
    for i in 0..nzones as usize {
        // SAFETY: `i < nzones`.
        unsafe { tree_leaves(&*zones.add(i), leaves) };
    }
}

/// Marks all leaf indices referenced by `s->zones` in `leaves` (`sift_f2_zones_leaves`).
///
/// # Safety
/// `s` and `leaves` must be valid.
pub unsafe extern "C" fn sift_f2_zones_leaves(s: *const sift_abi::HostF2Scan, leaves: *mut bool) {
    if s.is_null() {
        return;
    }
    let mut zones = ptr::null();
    let mut nzones = 0i32;
    // SAFETY: non-throwing accessor.
    unsafe {
        sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones);
        sift_f2_prune_leaves(zones, nzones, leaves);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn any_zone_excludes(
    src: &ZoneSrc,
    schema: *const SiftColSchema,
    zones: *const CSiftColPrune,
    nzones: c_int,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
) -> bool {
    for i in 0..nzones.max(0) as usize {
        // SAFETY: `i < nzones`.
        if !unsafe {
            zone_admits(
                src,
                schema,
                &*zones.add(i),
                g,
                nrows,
                exc,
                nexc,
                ptr::null(),
            )
        } {
            return true;
        }
    }
    false
}

/// Returns whether any zone tree of `s` excludes granule `g` of `pin` (`sift_f2_zones_exclude`).
///
/// # Safety
/// All pointers must match `sift_f2_zones_exclude`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zones_exclude(
    rel: *mut HostRel,
    s: *const sift_abi::HostF2Scan,
    schema: *const SiftColSchema,
    pin: *mut c_void,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
) -> bool {
    if s.is_null() {
        return false;
    }
    let mut zones = ptr::null();
    let mut nzones = 0i32;
    // SAFETY: non-throwing accessor.
    unsafe { sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones) };
    let src = ZoneSrc {
        rel,
        pin,
        part: ptr::null(),
        zs: ptr::null(),
        zone_by_leaf: ptr::null(),
    };
    // SAFETY: checks whether any zone tree excludes granule `g`.
    unsafe { any_zone_excludes(&src, schema, zones, nzones, g, nrows, exc, nexc) }
}
