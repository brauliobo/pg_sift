//! C-ABI FFI cutover for `src/col/f2/agg/preagg_dist.c` (`col/f2/agg/preagg_dist.h`,
//! `col/f2/agg/preagg_elem.h`):
//! 3-tier `COUNT(DISTINCT)` resolution, calendar dimension matching, `SiftPreaggElemBind`
//! binding/verification, star filter-dim probing, and month vector output.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_bms_is_member, sift_f2e_pg_part_read_zones_cached,
    sift_f2e_pg_star_push_exact_exceeds_point,
};
pub(crate) mod bind;
pub(crate) mod verify;

pub use bind::*;
pub use verify::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred, SiftZone};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2e_f2agg_ffi::preagg_elem::{
    CSiftPreaggGranPrefix, CSiftPreaggPredBind, sift_agg_preagg_dist_cells_ok,
    sift_agg_preagg_dist_dict, sift_agg_preagg_find_dist,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_DATEBIN_DAY, SIFT_PDIM_DATE_DAY,
    SIFT_PDIM_DATE_MONTH, SIFT_PDIM_DATE_YEAR, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_MONTH,
    SIFT_PREAGG_MAX_DIMS, pag_floor_div,
};
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::f2e_f2agg_ffi::pred::CSiftPredSet;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_f2su_ffi::unnest_where::sift_f2_unnest_in_dim_keys;
use sift_abi::SiftErrBuf;
use sift_abi::col::{
    SIFT_COLD_LOSSY, SIFT_COLK_SCALAR, SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN,
    SIFT_COLOP_ISNULL, SIFT_COLOP_LE, SIFT_COLOP_LT, SIFT_COLOP_NOTNULL, SIFT_COLS_INT,
    SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
use sift_abi::format::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_ZONE_FLOAT,
    SIFT_ZONE_NONE,
};
use sift_abi::pg::DATEOID;

// DistSrc (`src/col/f2/agg/preagg_dist.h`)
pub use crate::f2::agg::consts::DIST_SRC_DIM;
pub use crate::f2::agg::consts::DIST_SRC_LIST;
pub use crate::f2::agg::consts::DIST_SRC_NONE;
pub use crate::f2::agg::consts::DIST_SRC_ZONE_CONST;

use crate::f2::agg::consts::SIFT_PREAGG_VQUAL_MAX_SPANS;
use crate::f2::agg::consts::SIFT_STAR_MAX_DIMS;

// PG OIDs

// SiftColKind / Store / Type / Flags / Op

// SiftPreaggDimKind extras
use crate::f2::agg::consts::SIFT_PDIM_TS_DAY;
use crate::f2::agg::consts::SIFT_PDIM_TS_MONTH;
const SIFT_PDIM_TS_MINUTE: u8 = 7;
const SIFT_PDIM_TS_HOUR: u8 = 8;
const SIFT_PDIM_TS_WEEK: u8 = 9;
const SIFT_PDIM_TS_QUARTER: u8 = 10;
const SIFT_PDIM_TS_YEAR: u8 = 11;
const SIFT_PDIM_DATE_MINUTE: u8 = 14;
const SIFT_PDIM_DATE_HOUR: u8 = 15;
const SIFT_PDIM_DATE_WEEK: u8 = 16;
const SIFT_PDIM_DATE_QUARTER: u8 = 17;

/// C-ABI mirror of `SiftPreaggFilterDim` (`src/col/f2/agg/preagg_elem.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggFilterDim {
    pub dim: *const c_void,
    pub raw_leaf: c_int,
}

/// C-ABI mirror of `SiftPreaggDictPred` (`src/col/f2/agg/preagg_elem.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggDictPred {
    pub expr: *mut c_void,
    pub attno: i16,
    pub vartype: u32,
    pub typmod: i32,
    pub collid: u32,
    pub col: c_int,
}

/// C-ABI mirror of `SiftPreaggDictMask` (`src/col/f2/agg/preagg_elem.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggDictMask {
    pub dict: *const CSiftGranuleDict,
    pub n: u32,
    pub null_pass: bool,
    pub bits: *mut u64,
}

/// C-ABI mirror of `SiftPreaggVqual` (`src/col/f2/agg/preagg_elem.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggVqual {
    pub always_true: bool,
    pub key_absent: bool,
    pub vartype: u32,
    pub attno: c_int,
    pub leaf: c_int,
    pub absent_zones: *mut c_void,
    pub excl: [SiftColPred; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub nexcl: c_int,
    pub dpred: [CSiftPreaggDictPred; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub ndpred: c_int,
    pub nspans: c_int,
    pub lo: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub hi: [i64; SIFT_PREAGG_VQUAL_MAX_SPANS],
}

/// C-ABI mirror of `SiftPreaggElemBind` (`src/col/f2/agg/preagg_elem.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggElemBind {
    pub pred_dim: *mut c_int,
    pub excl_dim: [c_int; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub dpred_dim: [c_int; SIFT_PREAGG_VQUAL_MAX_SPANS],
    pub dpred_masks: *mut CSiftPreaggDictMask,
    pub excl_psets: *mut CSiftPredSet,
    pub vq: *mut CSiftPreaggVqual,
    pub vq_implied: bool,
    pub vq_zones: *const SiftZone,
    pub vq_zones_done: bool,
    pub vq_month_dim: c_int,
    pub range_month_dim: c_int,
    pub range_day_only: bool,
    pub month_key_dim: c_int,
    pub cal_stride: i64,
    pub cal_typid: u32,
    pub cal_date_source: bool,
    pub month_zones: *const SiftZone,
    pub month_zones_done: bool,
    pub fdims: *const CSiftPreaggFilterDim,
    pub nfdims: c_int,
    pub fdim_cube: [c_int; SIFT_STAR_MAX_DIMS],
}

const _: () = {
    assert!(size_of::<CSiftPreaggFilterDim>() == 16);
    assert!(size_of::<CSiftPreaggDictPred>() == 32);
    assert!(size_of::<CSiftPreaggDictMask>() == 24);
};

use crate::f2e_f2agg_ffi::preagg_core_ffi::pred::{
    sift_agg_preagg_vqual_compile, sift_agg_preagg_vqual_implied, sift_agg_preagg_vqual_month,
    sift_agg_preagg_vqual_zone,
};

use crate::r3_f2as_ffi::migrated_qual_ops::sift_agg_preagg_dpred_eval_mask;

unsafe extern "C" {
    // Thin PG_TRY-guarded / non-throwing C helpers in `f2e_preagg_hooks.c` / `f2e_pg_hooks.c`.

}

#[inline]
const fn is_date_day_dim(kind: u8) -> bool {
    kind == SIFT_PDIM_INT64 || kind == SIFT_PDIM_DATE_DAY
}

#[inline]
const fn trunc_is_date(kind: u8) -> bool {
    kind >= SIFT_PDIM_DATE_DAY && kind <= SIFT_PDIM_DATE_YEAR
}

#[inline]
const fn trunc_stride(kind: u8) -> i64 {
    crate::f2e_f2agg_ffi::preagg_trunc_stride(kind)
}

#[inline]
const fn trunc_refines(source: i64, target: i64) -> bool {
    sift_f2_preagg::spec::trunc_refines(source, target)
}

#[inline]
const fn ts_finite(t: i64) -> bool {
    sift_f2_preagg::spec::ts_finite(t)
}

#[inline]
const fn calendar_date_ts(day: i64) -> Option<i64> {
    sift_f2_preagg::spec::date_to_timestamp(day)
}

#[inline]
const fn calendar_trunc(ts: i64, stride: i64) -> Option<i64> {
    sift_f2_preagg::spec::calendar_trunc(ts, stride)
}

#[inline]
const fn zone_has_int_range(z: &SiftZone) -> bool {
    (z.flags & (SIFT_ZONE_NONE | SIFT_ZONE_FLOAT)) == 0
}

#[inline]
const fn pag_bins_size(c: &CSiftPreaggCubeDesc) -> usize {
    if c.bin_meas != 0 { 24 } else { 0 }
}

#[inline]
const fn pag_enum_size(c: &CSiftPreaggCubeDesc) -> usize {
    let a = if (c.flags & SIFT_PCUBE_ELEM_ENUM) != 0 {
        48
    } else {
        0
    };
    let b = if (c.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0 {
        16
    } else {
        0
    };
    a + b
}

#[inline]
const fn pag_fact_size(c: &CSiftPreaggCubeDesc) -> usize {
    if (c.flags & SIFT_PCUBE_PER_FACT) != 0 {
        8 + (c.nmeasures as usize) * 48 + pag_bins_size(c) + pag_enum_size(c)
    } else {
        0
    }
}

#[inline]
const fn pag_cell_size(c: &CSiftPreaggCubeDesc) -> usize {
    let ndist = (c.ndistinct as usize) * if c.bin_meas != 0 { 6 } else { 1 };
    144 + (c.nmeasures as usize) * 48
        + pag_bins_size(c)
        + pag_fact_size(c)
        + ndist * 8
        + (c.nsketches as usize) * 8
}

#[inline]
const fn pag_fact_count_offset(c: &CSiftPreaggCubeDesc) -> usize {
    144 + (c.nmeasures as usize) * 48 + pag_bins_size(c)
}

#[inline]
const fn cal_dim_rank(kind: u8) -> i32 {
    match kind {
        SIFT_PDIM_INT64 => 0,
        SIFT_PDIM_DATE_MINUTE | SIFT_PDIM_TS_MINUTE => 1,
        SIFT_PDIM_DATE_HOUR | SIFT_PDIM_TS_HOUR => 2,
        SIFT_PDIM_DATE_DAY | SIFT_PDIM_TS_DAY => 3,
        SIFT_PDIM_DATE_WEEK | SIFT_PDIM_TS_WEEK => 4,
        SIFT_PDIM_MONTH | SIFT_PDIM_DATE_MONTH | SIFT_PDIM_TS_MONTH => 5,
        SIFT_PDIM_DATE_QUARTER | SIFT_PDIM_TS_QUARTER => 6,
        SIFT_PDIM_DATE_YEAR | SIFT_PDIM_TS_YEAR => 7,
        _ => 99,
    }
}

#[inline]
const fn cell_day(cd: &CSiftPreaggCubeDesc, grp: &CSiftPreaggGroupHdr, dim: usize) -> i32 {
    let key = grp.keys[dim];
    if cd.dim_kind[dim] == SIFT_PDIM_INT64 {
        key as i32
    } else if !ts_finite(key) {
        if key < 0 { i32::MIN } else { i32::MAX }
    } else {
        pag_floor_div(key, SIFT_DATEBIN_DAY) as i32
    }
}

/// Finds dimension matching `(leaf, kind)` in `cd`, or `-1` (`sift_agg_preagg_find_dim_kind`).
///
/// # Safety
/// `cd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_find_dim_kind(
    cd: *const CSiftPreaggCubeDesc,
    leaf: c_int,
    kind: u32,
) -> c_int {
    if cd.is_null() {
        return -1;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if c_int::from(cdr.dim_leaf[d]) == leaf && u32::from(cdr.dim_kind[d]) == kind {
            return d as c_int;
        }
    }
    -1
}

/// Returns whether physical leaf `part_leaf` corresponds to a top-level scalar row dimension
/// (`sift_agg_preagg_row_dim_leaf`).
///
/// # Safety
/// `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_row_dim_leaf(
    o: *const CSiftF2GranOffer,
    part_leaf: u16,
) -> bool {
    if o.is_null() {
        return false;
    }
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
    if or.schema.is_null() {
        return false;
    }
    // SAFETY: `or.schema` is valid.
    let ncols = unsafe { (*or.schema).ncols };
    // SAFETY: `or.schema.cols` holds `ncols` entries.
    let cols = unsafe { (*or.schema).cols }.cast::<SiftColDef>();
    for c in 0..ncols.max(0) as usize {
        // SAFETY: `c < ncols`.
        let d = unsafe { &*cols.add(c) };
        if d.parent < 0 && d.lane == 0 && d.kind == SIFT_COLK_SCALAR && d.lanes <= 1 {
            // SAFETY: `c < ncols` within `or.phys`.
            if unsafe { or.offer_leaf(c as c_int) } == c_int::from(part_leaf) {
                return true;
            }
        }
    }
    false
}

/// Checks whether a leaf is eligible for granule-zone constant distinct optimization
/// (`sift_agg_preagg_zone_const_col_ok`).
///
/// # Safety
/// `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_zone_const_col_ok(
    o: *const CSiftF2GranOffer,
    raw_leaf: c_int,
    phys_leaf: c_int,
) -> bool {
    if o.is_null() || raw_leaf < 0 || phys_leaf < 0 {
        return false;
    }
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
    if or.schema.is_null() {
        return false;
    }
    // SAFETY: `raw_leaf` indexes `or.schema.cols`.
    let d = unsafe {
        &*(*or.schema)
            .cols
            .cast::<SiftColDef>()
            .add(raw_leaf as usize)
    };
    let has_path = if d.path.is_null() {
        false
    } else {
        // SAFETY: `d.path` is NUL-terminated.
        unsafe { *d.path != 0 }
    };
    d.parent < 0
        && d.lane == 0
        && d.lanes <= 1
        && (d.flags & SIFT_COLD_LOSSY) == 0
        && !has_path
        && d.store == SIFT_COLS_INT
}

/// Checks whether at least one granule of `o->part` has a constant/empty zone on `phys_leaf`
/// (`sift_agg_preagg_zone_const_part_ok`).
///
/// # Safety
/// `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_zone_const_part_ok(
    o: *const CSiftF2GranOffer,
    raw_leaf: c_int,
    phys_leaf: c_int,
) -> bool {
    if o.is_null() {
        return false;
    }
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
    if or.gd.is_null() || or.part.is_null() {
        return false;
    }
    // SAFETY: reads part header dimensions directly.
    let (_ncols, ng) = unsafe { crate::f2e_f2agg_ffi::part_hdr_dims(or.part) };
    if ng == 0 {
        return false;
    }
    // SAFETY: `o` is valid.
    if !unsafe { sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys_leaf) } {
        return false;
    }
    // SAFETY: reads/caches part zones for `phys_leaf`.
    let zones = unsafe { sift_agg_preagg_read_zones(o, ptr::null_mut(), phys_leaf) };
    if zones.is_null() {
        return false;
    }
    let check_ng = if ng > 1 { ng - 1 } else { ng };
    for g in 0..check_ng as usize {
        // SAFETY: `g < ng` within `zones`.
        let z = unsafe { &*zones.add(g) };
        if (z.flags & SIFT_ZONE_NONE) != 0
            || (z.nnull == 0 && zone_has_int_range(z) && z.min_bits == z.max_bits)
        {
            return true;
        }
    }
    false
}

/// Binds a `COUNT(DISTINCT)` attribute across the 3 tiers: cube dim -> stored distinct list -> zone const
/// (`sift_agg_preagg_bind_dist_attr`).
///
/// # Safety
/// `o`, `cd`, `ddict`, `mode_out`, and `idx_out` must be valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_bind_dist_attr(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    raw_leaf: c_int,
    phys_leaf: c_int,
    is_str: bool,
    col_zone_ok: bool,
    allow_list: bool,
    ddict: *mut CSiftKeyDict,
    mode_out: *mut u8,
    idx_out: *mut c_int,
) -> bool {
    let want_kind = if is_str {
        SIFT_PDIM_DICT32
    } else {
        SIFT_PDIM_INT64
    };
    // SAFETY: `cd` is valid.
    let dim = unsafe { sift_agg_preagg_find_dim_kind(cd, phys_leaf, u32::from(want_kind)) };
    if dim >= 0 {
        // SAFETY: output pointers are valid.
        unsafe {
            *mode_out = DIST_SRC_DIM;
            *idx_out = dim;
        }
        return true;
    }
    if allow_list {
        // SAFETY: `cd` is valid.
        let d = unsafe { sift_agg_preagg_find_dist(cd, phys_leaf) };
        if d >= 0 {
            // SAFETY: `d` indexes `ddict`.
            let dict_ok = unsafe {
                sift_agg_preagg_dist_dict(o, phys_leaf, u32::from(want_kind), ddict.add(d as usize))
            };
            if dict_ok {
                // SAFETY: output pointers are valid.
                unsafe {
                    *mode_out = DIST_SRC_LIST;
                    *idx_out = d;
                }
                return true;
            }
        }
    }
    if !is_str && col_zone_ok {
        // SAFETY: `o` is valid.
        if unsafe { sift_agg_preagg_zone_const_col_ok(o, raw_leaf, phys_leaf) } {
            // SAFETY: output pointers are valid.
            unsafe {
                *mode_out = DIST_SRC_ZONE_CONST;
                *idx_out = phys_leaf;
            }
            return true;
        }
    }
    false
}

/// Scores a cube's distinct-tier binding (lower is better: dim=0, list=+10, zone_const=+20)
/// (`sift_agg_preagg_dist_score`).
///
/// # Safety
/// `dist_mode` must hold `naggs` readable entries when `naggs > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_dist_score(dist_mode: *const u8, naggs: c_int) -> c_int {
    if dist_mode.is_null() || naggs <= 0 {
        return 0;
    }
    // SAFETY: `dist_mode` holds `naggs` entries.
    let modes = unsafe { slice::from_raw_parts(dist_mode, naggs as usize) };
    let mut score = 0i32;
    for &m in modes {
        if m == DIST_SRC_LIST {
            score += 10;
        } else if m == DIST_SRC_ZONE_CONST {
            score += 20;
        }
    }
    score
}

/// Reads and caches `SEC_ZONES` for physical leaf `phys` on `o->part`
/// (`sift_agg_preagg_read_zones`).
///
/// # Safety
/// `o` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_read_zones(
    o: *const CSiftF2GranOffer,
    _pcx: *mut HostMemCtx,
    phys: c_int,
) -> *const SiftZone {
    if o.is_null() {
        return ptr::null();
    }
    // SAFETY: PG_TRY-guarded C hook reads/caches `part->zone_cache[phys]`.
    unsafe { sift_f2e_pg_part_read_zones_cached(o, phys, SiftErrBuf::uninit_header().as_mut_ptr()) }
}

/// Validates all 3 distinct tiers for an offered granule's selected cells
/// (`sift_agg_preagg_dist3_cells_ok`).
///
/// # Safety
/// All pointers must match `sift_agg_preagg_dist3_cells_ok`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_dist3_cells_ok(
    o: *const CSiftF2GranOffer,
    pcx: *mut HostMemCtx,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CSiftPreaggGranPrefix,
    cells: *const u32,
    ncells: u32,
    naggs: c_int,
    dist_mode: *const u8,
    dist: *const c_int,
    dist_str: *const bool,
    bin_mask: *const u8,
    pbind: *const CSiftPreaggPredBind,
    dist_zones: *mut *const SiftZone,
    dist_zones_done: *mut bool,
) -> bool {
    if o.is_null() || naggs <= 0 {
        return true;
    }
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
    let mut ld: Vec<c_int> = Vec::new();
    let mut ls: Vec<bool> = Vec::new();
    let mut lb: Vec<u8> = Vec::new();

    for j in 0..naggs as usize {
        // SAFETY: `j < naggs`.
        let mode = unsafe { *dist_mode.add(j) };
        if mode == DIST_SRC_NONE || mode == DIST_SRC_DIM {
            continue;
        }
        // SAFETY: `j < naggs`.
        let dj = unsafe { *dist.add(j) };
        if mode == DIST_SRC_ZONE_CONST {
            if or.gd.is_null() || pbind.is_null() {
                return false;
            }
            // SAFETY: `j < naggs`.
            if !unsafe { *dist_zones_done.add(j) } {
                // SAFETY: reads/caches zones for `dj`.
                let zs = unsafe { sift_agg_preagg_read_zones(o, pcx, dj) };
                // SAFETY: `j < naggs`.
                unsafe {
                    *dist_zones.add(j) = zs;
                    *dist_zones_done.add(j) = true;
                }
            }
            // SAFETY: `j < naggs`.
            let dz = unsafe { *dist_zones.add(j) };
            // SAFETY: `pbind` is valid.
            let pbr = unsafe { &*pbind };
            if dz.is_null() {
                return false;
            }
            // SAFETY: checks exceptions for `(or.g, dj)`.
            if unsafe { sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, or.g, dj) } {
                return false;
            }
            // SAFETY: `or.g` indexes `dz`.
            let z = unsafe { &*dz.add(or.g as usize) };
            // SAFETY: non-throwing accessor.
            let nrows = unsafe { crate::f2e_f2agg_ffi::gd_nrows(or.gd.cast()) };
            if z.nnull != nrows
                && (z.nnull != 0 || !zone_has_int_range(z) || z.min_bits != z.max_bits)
            {
                return false;
            }
        } else {
            ld.push(dj);
            // SAFETY: `j < naggs`.
            ls.push(unsafe { *dist_str.add(j) });
            if !bin_mask.is_null() {
                // SAFETY: `j < naggs`.
                lb.push(unsafe { *bin_mask.add(j) });
            }
        }
    }
    if !ld.is_empty() {
        let lb_ptr = if bin_mask.is_null() {
            ptr::null()
        } else {
            lb.as_ptr()
        };
        // SAFETY: delegates to Rust `sift_agg_preagg_dist_cells_ok`.
        return unsafe {
            sift_agg_preagg_dist_cells_ok(
                cd,
                gran,
                cells,
                ncells,
                ld.len() as c_int,
                ld.as_ptr(),
                ls.as_ptr(),
                lb_ptr,
            )
        };
    }
    true
}
