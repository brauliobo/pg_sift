//! C-ABI FFI cutover for `src/col/f2/scan/zones.c` (`col/f2/scan/int.h`, `col/f2/store/scan.h`):
//! multi-range / disjunctive zone pruning trees (`SiftColPrune`), zone preloading,
//! SIMD batch zone filtering, and partition-entry key-set overlap checks.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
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
use core::ptr;
use core::slice;

use crate::agg_exec_f2_ffi::f2_proj::SIFT_BOUND_BYTES;
use crate::agg_exec_f2_ffi::sip::sift_sip_probe_granule;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_fsm_manifest_ffi::manifest_core::sift_manifest_overlaps;
use crate::f2_part_l0_ffi::zone_verdict::{
    SiftColDef, SiftColPred, SiftZone, ZoneVerdict, sift_f2_zone_verdict,
};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::prune_ffi::sift_f2_entry_overlaps;
use crate::f2d_storage_ffi::prune_ffi::sift_f2_part_overlaps;
use crate::f2e_f2agg_ffi::pred::set_meets_i64;
use sift_abi::SiftErrBuf;
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_NET, SIFT_COLD_SHAPE, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT,
    SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NOTNULL, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR,
    SIFT_COLT_INT8, SIFT_COLT_VARLENA,
};
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_NONE};

use crate::f2::storage::abi::consts::SIFT_F2_MAX_RANGES;

/// C-ABI mirror of `SiftColPrune` (`src/col/api/source.h`).
#[allow(unused_imports)]
pub use crate::f2::storage::part::pull_prune::abi::CSiftColPrune;

/// C-ABI mirror of `SiftF2KeyRange` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KeyRange {
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub hi: [u8; SIFT_BOUND_BYTES],
    pub has_lo: bool,
    pub has_hi: bool,
    pub null_only: bool,
    pub ilo: i64,
    pub ihi: i64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftF2KeySetTail {
    pub in_vals: *const i64,
    pub overflow: *const CSiftF2KeyRange,
}

impl core::fmt::Debug for CSiftF2KeySetTail {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "CSiftF2KeySetTail")
    }
}

/// C-ABI mirror of `SiftF2KeySet` prefix (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KeySetPrefix {
    pub n: c_int,
    pub range: [CSiftF2KeyRange; SIFT_F2_MAX_RANGES],
    pub tail: CSiftF2KeySetTail,
    pub n_in_vals: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ZoneSrc {
    rel: *mut c_void,
    pin: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    zone_by_leaf: *const *const SiftZone,
}

#[allow(clippy::too_many_arguments)]
#[inline]
unsafe fn sift_f2_exc_blocks_pred(
    rel: *mut c_void,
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
        crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_blocks_pred(
            rel,
            pin,
            part,
            def.cast(),
            p.cast(),
            exc.cast(),
            nexc,
            g,
            leaf,
        )
    }
}

#[inline]
unsafe fn sift_f2e_pg_part_read_sec(
    rel: *mut c_void,
    part: *const c_void,
    zs: *const c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        crate::f2::agg::abi_readers::sift_f2e_pg_part_read_sec(rel, part, zs, off, len, dst, err)
    }
}

#[inline]
const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
}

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

#[inline]
unsafe fn def_has_kinds(d: &SiftColDef) -> bool {
    if d.store == SIFT_COLS_VAR || d.lane != 0 || (d.flags & SIFT_COLD_DERIVED) != 0 {
        return false;
    }
    // SAFETY: `d.path` is a NUL-terminated C string.
    !d.path.is_null() && unsafe { *d.path } != 0
}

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
#[unsafe(no_mangle)]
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
    rel: *mut c_void,
    pin: *mut c_void,
    z: &CSiftColPrune,
    g: u32,
    nrows: u32,
    exc: *const c_void,
    nexc: c_int,
    phys: *const i16,
) -> bool {
    let head = z.range_head - 1;
    let leaf = if phys.is_null() {
        head
    } else {
        // SAFETY: `head` indexes `phys`.
        i32::from(unsafe { *phys.add(head as usize) })
    };
    if leaf < 0 {
        return true;
    }
    let mut nvalues = 0u32;
    let mut rmin = [0i64; 2];
    let mut rmax = [0i64; 2];
    // SAFETY: PG_TRY-guarded C hook reads range zone.
    if !unsafe {
        sift_f2e_pg_pin_range_zone(
            rel,
            pin,
            g,
            leaf,
            z.range_type,
            &mut nvalues,
            rmin.as_mut_ptr(),
            rmax.as_mut_ptr(),
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    } {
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
        // SAFETY: `k < z.npreds` within `z.preds`.
        let pk = unsafe { z.preds.add(k) };
        // SAFETY: `pk` is valid.
        let b = (unsafe { (*pk).col } - z.range_head) as usize;
        if b >= 2 {
            continue;
        }
        let zone = SiftZone {
            min_bits: rmin[b] as u64,
            max_bits: rmax[b] as u64,
            nnull: nrows.saturating_sub(nvalues),
            flags: 0,
        };
        // SAFETY: checks exceptions blocking `pk`.
        let has_exc = unsafe {
            sift_f2_exc_blocks_pred(rel, pin, ptr::null(), &d, pk.cast(), exc, nexc, g, leaf)
        };
        // SAFETY: calls Rust `sift_f2_zone_verdict`.
        if unsafe { sift_f2_zone_verdict(&d, pk.cast(), &zone, nrows, has_exc, ptr::null_mut()) }
            == ZoneVerdict::ZNone
        {
            return false;
        }
    }
    true
}

unsafe fn read_zone(src: &ZoneSrc, leaf: c_int, g: u32, out: &mut SiftZone) -> bool {
    if leaf < 0 {
        return false;
    }
    if !src.pin.is_null() {
        // SAFETY: PG_TRY-guarded C hook reads pinned leaf zones.
        let zones = unsafe {
            sift_f2e_pg_pin_zones(
                src.rel,
                src.pin,
                leaf,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        };
        if zones.is_null() {
            return false;
        }
        // SAFETY: `g` indexes `zones`.
        *out = unsafe { *zones.add(g as usize) };
        return true;
    }
    let mut ncols = 0u32;
    let mut ng = 0u32;
    if !src.part.is_null() {
        // SAFETY: non-throwing accessor.
        let (_nc, _ng) = unsafe { crate::f2e_f2agg_ffi::part_hdr_dims(src.part) };
        ncols = _nc;
        ng = _ng;
    }
    if !src.zone_by_leaf.is_null() {
        if (leaf as u32) >= ncols {
            return false;
        }
        // SAFETY: `leaf < ncols`.
        let zl = unsafe { *src.zone_by_leaf.add(leaf as usize) };
        if zl.is_null() {
            return false;
        }
        // SAFETY: `g < ng` within `zl`.
        *out = unsafe { *zl.add(g as usize) };
        return true;
    }
    if src.zs.is_null() || (leaf as u32) >= ncols {
        return false;
    }
    let expect_len = (u64::from(ncols)) * (u64::from(ng)) * (size_of::<SiftZone>() as u64);
    // SAFETY: non-throwing accessor.
    if unsafe { crate::f2e_f2agg_ffi::sec_len(src.zs) } != expect_len {
        return false;
    }
    let off = ((leaf as u64) * u64::from(ng) + u64::from(g)) * (size_of::<SiftZone>() as u64);
    // SAFETY: PG_TRY-guarded C hook reads one `SiftZone`.
    unsafe {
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
    if z.has_safe_guard {
        let leaf = if phys.is_null() {
            z.safe_col
        } else {
            // SAFETY: `z.safe_col` indexes `phys`.
            i32::from(unsafe { *phys.add(z.safe_col as usize) })
        };
        let mut zv = SiftZone::default();
        // SAFETY: reads zone.
        if !unsafe { read_zone(src, leaf, g, &mut zv) } {
            return true;
        }
        // SAFETY: checks exceptions for `(g, leaf)`.
        if unsafe { sift_f2_exc_has(exc.cast(), nexc, g, leaf) } {
            return true;
        }
        if (zv.flags & SIFT_ZONE_NONE) == 0 {
            if !zone_has_int_range(&zv) {
                return true;
            }
            // SAFETY: calls `sift_agg_time_bound_zone_safe` via C helper.
            if !crate::f2e_f2agg_ffi::time_bound_zone_safe(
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
            // SAFETY: `z.key_col` indexes `phys`.
            i32::from(unsafe { *phys.add(z.key_col as usize) })
        };
        let mut zv = SiftZone::default();
        // SAFETY: reads zone.
        let got_zone = unsafe { read_zone(src, leaf, g, &mut zv) };
        // SAFETY: checks exceptions for `(g, leaf)`.
        let has_exc = got_zone && unsafe { sift_f2_exc_has(exc.cast(), nexc, g, leaf) };
        if got_zone && !has_exc && zone_has_int_range(&zv) {
            let zmin = zv.min_bits as i64;
            let zmax = zv.max_bits as i64;
            let keep = if !z.sip.is_null() {
                // SAFETY: `z.sip` is valid.
                unsafe { sift_sip_probe_granule(z.sip.cast(), zmin, zmax, z.sip_stats.cast()) }
            } else {
                // SAFETY: `z.set` holds `z.nset` sorted `i64`s.
                let sl = unsafe { slice::from_raw_parts(z.set, z.nset as usize) };
                set_meets_i64(sl, zmin, zmax)
            };
            if !keep {
                return false;
            }
        }
    }

    if z.range_head > 0 {
        if !src.pin.is_null() {
            // SAFETY: checks table range zone.
            if !unsafe { table_range_admits(src.rel, src.pin, z, g, nrows, exc, nexc, phys) } {
                return false;
            }
        }
    } else if !schema.is_null() {
        // SAFETY: `schema` is valid.
        let cols = unsafe { (*schema).cols }.cast::<SiftColDef>();
        for k in 0..z.npreds.max(0) as usize {
            // SAFETY: `k < z.npreds`.
            let p = unsafe { z.preds.add(k) };
            // SAFETY: `p` is valid.
            let pcol = unsafe { (*p).col };
            let leaf = if phys.is_null() {
                pcol
            } else {
                // SAFETY: `pcol` indexes `phys`.
                i32::from(unsafe { *phys.add(pcol as usize) })
            };
            let mut zv = SiftZone::default();
            // SAFETY: reads zone.
            if !unsafe { read_zone(src, leaf, g, &mut zv) } {
                continue;
            }
            // SAFETY: `pcol` indexes `cols`.
            let def = unsafe { cols.add(pcol as usize) };
            // SAFETY: checks exceptions blocking `p`.
            let has_exc = unsafe {
                sift_f2_exc_blocks_pred(
                    src.rel,
                    src.pin,
                    src.part,
                    def,
                    p.cast(),
                    exc,
                    nexc,
                    g,
                    leaf,
                )
            };
            // SAFETY: `def` is in schema array.
            if unsafe { def_is_range_lane(def) } && zv.nnull > 0 {
                // SAFETY: `def` is valid.
                let lane = c_int::from(unsafe { (*def).lane });
                let head = if phys.is_null() {
                    leaf - lane
                } else {
                    // SAFETY: `pcol - lane` indexes `phys`.
                    i32::from(unsafe { *phys.add((pcol - lane) as usize) })
                };
                let mut hv = SiftZone::default();
                // SAFETY: reads head zone.
                if !unsafe { read_zone(src, head, g, &mut hv) } || zv.nnull > hv.nnull {
                    continue;
                }
                // SAFETY: head def sits `lane` before `def`.
                let hdef = unsafe { cols.add((pcol - lane) as usize) };
                // SAFETY: checks exceptions on head leaf.
                if unsafe {
                    sift_f2_exc_blocks_pred(
                        src.rel,
                        src.pin,
                        src.part,
                        hdef,
                        p.cast(),
                        exc,
                        nexc,
                        g,
                        head,
                    )
                } {
                    continue;
                }
            }
            // SAFETY: calls Rust `sift_f2_zone_verdict`.
            if unsafe { sift_f2_zone_verdict(def, p.cast(), &zv, nrows, has_exc, ptr::null_mut()) }
                == ZoneVerdict::ZNone
            {
                return false;
            }
        }
    }

    for i in 0..z.nkids.max(0) as usize {
        // SAFETY: `i < z.nkids` within `z.kids`.
        let kid = unsafe { &*z.kids.add(i) };
        // SAFETY: recursive call on kid.
        if unsafe { zone_admits(src, schema, kid, g, nrows, exc, nexc, phys) } == z.any {
            return z.any;
        }
    }
    !z.any || z.nkids == 0
}

/// Tests whether granule `g` of pinned part `pin` satisfies zone tree `z` (`sift_f2_zone_admits`).
///
/// # Safety
/// All pointers must match `sift_f2_zone_admits`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zone_admits(
    rel: *mut c_void,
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
    if z.has_safe_guard && z.safe_col >= 0 {
        // SAFETY: `z.safe_col` indexes `leaves`.
        unsafe { *leaves.add(z.safe_col as usize) = true };
    }
    if (!z.sip.is_null() || !z.set.is_null()) && z.key_col >= 0 {
        // SAFETY: `z.key_col` indexes `leaves`.
        unsafe { *leaves.add(z.key_col as usize) = true };
    }
    if z.range_head > 0 {
        // SAFETY: `z.range_head - 1` indexes `leaves`.
        unsafe { *leaves.add((z.range_head - 1) as usize) = true };
    } else {
        for k in 0..z.npreds.max(0) as usize {
            // SAFETY: `k < z.npreds` within `z.preds`.
            let col = unsafe { (*z.preds.add(k)).col };
            if col >= 0 {
                // SAFETY: `col` indexes `leaves`.
                unsafe { *leaves.add(col as usize) = true };
            }
        }
    }
    for i in 0..z.nkids.max(0) as usize {
        // SAFETY: `i < z.nkids` within `z.kids`.
        unsafe { tree_leaves(&*z.kids.add(i), leaves) };
    }
}

/// Marks all leaf indices referenced by `zones[0..nzones]` in `leaves` (`sift_f2_prune_leaves`).
///
/// # Safety
/// `zones` holds `nzones` entries; `leaves` covers all referenced column indices.
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_zones_leaves(s: *const c_void, leaves: *mut bool) {
    if s.is_null() {
        return;
    }
    let mut zones: *const CSiftColPrune = ptr::null();
    let mut nzones = 0i32;
    // SAFETY: non-throwing accessor.
    unsafe { sift_f2e_pg_f2scan_zones(s, &mut zones, &mut nzones) };
    // SAFETY: delegates to `sift_f2_prune_leaves`.
    unsafe { sift_f2_prune_leaves(zones, nzones, leaves) };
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
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_zones_exclude(
    rel: *mut c_void,
    s: *const c_void,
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
    let mut zones: *const CSiftColPrune = ptr::null();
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
