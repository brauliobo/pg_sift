//! Live C-ABI FFI exports replacing pure logic in:
//! - `src/col/f2/preagg/cell_counts.c`
//! - `src/col/f2/preagg/family_meta.c`
//!
//! PG section read / catalog upgrade / `nodeToString` remain in `src/col/f2/preagg/pg_bridge.c`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_PDIM_DICT32;
use sift_abi::format::SIFT_PDIM_IMAGE32;
use sift_abi::pg::BLCKSZ;

use sift_f2_preagg::assemble::gran_cell_count;
use sift_f2_preagg::wire::{
    PreaggCubeDesc, PreaggGroupHdr, SIFT_PREAGG_MAGIC, SIFT_PREAGG_MAX_CUBES,
    SIFT_PREAGG_MAX_SKETCHES, WireLayout, detect_wire_layout,
};

const SIFT_PAG_CELL_COUNTS_MAGIC: u32 = 0x4343_4150; // "PACC"
const SIFT_PAG_CELL_COUNTS_VERSION: u16 = 1;
const SIFT_PAG_FAMILY_META_MAGIC: u32 = 0x4D46_4150; // "PAFM"
const SIFT_PAG_FAMILY_META_VERSION_1: u16 = 1;
const SIFT_PAG_FAMILY_META_VERSION: u16 = 2;

const SIFT_CFAM_CAL_DAY: u16 = 1 << 0;
const SIFT_CFAM_CAL_WEEK: u16 = 1 << 1;
const SIFT_CFAM_CAL_MONTH: u16 = 1 << 2;
const SIFT_CFAM_CAL_QUARTER: u16 = 1 << 3;
const SIFT_CFAM_CAL_YEAR: u16 = 1 << 4;
const SIFT_CFAM_CAL_MINUTE: u16 = 1 << 5;
const SIFT_CFAM_CAL_HOUR: u16 = 1 << 6;
const SIFT_CFAM_CAL_DATE_SRC: u16 = 1 << 7;
const SIFT_CFAM_CAL_TS_SRC: u16 = 1 << 8;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_CFAM_DICT_BASE_REF;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_CFAM_DICT_IMAGE32;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_CFAM_DICT_OWN;

use crate::f2_derived_compact_ffi::host_alloc_bytes;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;

use super::soa_pack::{SiftPreaggSecHdr, SiftPreaggSketchSpec};
use super::soa_read::host_alloc_copy;

const SIFT_PAG_CUBE_META_VER1_SIZE: usize = 56;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PDIM_DATE_DAY;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PDIM_DATE_YEAR;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PDIM_TS_DAY;
use crate::f2::preagg::common::SIFT_PDIM_MONTH;
/// C-ABI mirror of `SiftPreaggCellCountsHdr` in `src/col/f2/preagg/cell_counts.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCellCountsHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftPreaggCellCountsHdr>() == 16);

/// C-ABI mirror of `SiftPreaggGranCount` in `src/col/f2/preagg/cell_counts.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggGranCount {
    pub ncells: u32,
    pub min_block_cells: u16,
    pub prunable_dim_mask: u16,
}

const _: () = assert!(size_of::<SiftPreaggGranCount>() == 8);

/// C-ABI mirror of `SiftPreaggFamilyMetaHdr` in `src/col/f2/preagg/family_meta.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggFamilyMetaHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub grain: u8,
    pub pad0: u8,
    pub ncond_preds: u16,
    pub flags: u32,
    pub predicate_hash: u64,
    pub total_stream_bytes: u64,
}

const _: () = assert!(size_of::<SiftPreaggFamilyMetaHdr>() == 32);

/// C-ABI mirror of `SiftPreaggCubeMeta` in `src/col/f2/preagg/family_meta.h` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggCubeMeta {
    pub cube_idx: u8,
    pub ndims: u8,
    pub nmeasures: u8,
    pub ndistinct: u8,
    pub nsketches: u8,
    pub cube_flags: u8,
    pub cal_transforms: u16,
    pub dict_domains: u16,
    pub ncond_streams: u16,
    pub state_caps: u32,
    pub dims_hash: u64,
    pub predicate_hash: u64,
    pub cell_count: u64,
    pub stream_bytes: u64,
    pub block_count: u32,
    pub avg_cells_per_gran: u32,
    pub elem_count: u64,
    pub member_row_count: u64,
}

const _: () = assert!(size_of::<SiftPreaggCubeMeta>() == 72);

/// C-ABI mirror of `SiftPreaggFamilyMeta` in `src/col/f2/preagg/family_meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggFamilyMeta {
    pub hdr: SiftPreaggFamilyMetaHdr,
    pub cube: [SiftPreaggCubeMeta; SIFT_PREAGG_MAX_CUBES],
}

/// C-ABI mirror of `SiftPreaggRouteInput` in `src/col/f2/preagg/family_meta.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggRouteInput {
    pub selectivity: f64,
    pub groups: f64,
    pub uncovered_rows: f64,
    pub granule_grain: bool,
    pub has_scope: bool,
    pub has_lookup: bool,
    pub uncovered_preds: i32,
}

/// C-ABI mirror of `SiftPreaggPart` in `src/col/f2/preagg/v2_read.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggPartView {
    pub part: *const c_void,
    pub hdr: SiftPreaggSecHdr,
    pub cube: [SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub sketches: [[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES],
    pub sec_len: u64,
    pub sec_base: u64,
    pub sec_tag: u16,
    pub wire_layout: u32,
    pub read: *mut c_void,
}

#[inline]
const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

#[inline]
const fn align8(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
fn c_layout_to_rust(layout: u32) -> Option<WireLayout> {
    match layout {
        1 => Some(WireLayout::LegacyV2),
        2 => Some(WireLayout::LegacyRc8),
        3 => Some(WireLayout::Compact),
        4 => Some(WireLayout::Soa),
        _ => None,
    }
}

#[inline]
fn cube_dict_domains(cd: &SiftPreaggCubeDesc, base_domains: u16) -> u16 {
    let mut dom = 0u16;
    for d in 0..usize::from(cd.ndims) {
        if cd.dim_kind[d] == SIFT_PDIM_DICT32 {
            dom |= base_domains & (SIFT_CFAM_DICT_BASE_REF | SIFT_CFAM_DICT_OWN);
        } else if cd.dim_kind[d] == SIFT_PDIM_IMAGE32 {
            dom |= SIFT_CFAM_DICT_IMAGE32 | SIFT_CFAM_DICT_OWN;
        }
    }
    dom
}

#[inline]
fn rust_cd_to_c(cd: &PreaggCubeDesc) -> SiftPreaggCubeDesc {
    SiftPreaggCubeDesc {
        ndims: cd.ndims,
        nmeasures: cd.nmeasures,
        ndistinct: cd.ndistinct,
        flags: cd.flags,
        gran_dir_off: cd.gran_dir_off,
        cells_off: cd.cells_off,
        dim_leaf: cd.dim_leaf,
        dim_kind: cd.dim_kind,
        meas_kind: cd.meas_kind,
        meas_leaf: cd.meas_leaf,
        dist_leaf: cd.dist_leaf,
        max_groups_per_gran: cd.max_groups_per_gran,
        bin_meas: cd.bin_meas,
        nsketches: cd.nsketches,
        enum_leaf: cd.enum_leaf,
        bin_cut: cd.bin_cut,
    }
}

unsafe fn parse_pag_sec_hdr<'a>(
    pag_sec: *const c_void,
    pag_len: u64,
    len_out: *mut u64,
) -> Option<(&'a [u8], WireLayout, SiftPreaggSecHdr)> {
    if !len_out.is_null() {
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = 0 };
    }
    if pag_sec.is_null() || (pag_len as usize) < size_of::<SiftPreaggSecHdr>() {
        return None;
    }
    let len = usize::try_from(pag_len).ok()?;
    // SAFETY: `pag_sec` holds `len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(pag_sec.cast::<u8>(), len) };
    let layout = detect_wire_layout(raw).ok()?;
    // SAFETY: `raw.len() >= size_of::<SiftPreaggSecHdr>()`.
    let hdr: SiftPreaggSecHdr = unsafe { super::read_pod(raw.as_ptr()) };
    Some((raw, layout, hdr))
}

/// Serializes `SEC_PREAGG_CELL_COUNTS` from a complete `SEC_PREAGG` buffer.
///
/// # Safety
/// `pag_sec` must hold `pag_len` readable bytes when non-null; `len_out` must be writable.
pub(crate) unsafe extern "C" fn sift_preagg_cell_counts_serialize(
    pag_sec: *const c_void,
    pag_len: u64,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: `pag_sec` holds `pag_len` readable bytes when non-null.
    let Some((raw, layout, hdr)) = (unsafe { parse_pag_sec_hdr(pag_sec, pag_len, len_out) }) else {
        return ptr::null_mut();
    };
    let len = raw.len();
    if hdr.ngranules == 0 {
        return ptr::null_mut();
    }
    let nc = usize::from(hdr.ncubes);
    let ng = hdr.ngranules as usize;
    let cd_size = layout.cube_desc_wire_size();
    let Some(cd_end) = (hdr.cubes_off as usize).checked_add(nc.saturating_mul(cd_size)) else {
        return ptr::null_mut();
    };
    if cd_end > len {
        return ptr::null_mut();
    }
    let nentries = nc.saturating_mul(ng);
    let total_bytes = size_of::<SiftPreaggCellCountsHdr>()
        .saturating_add(nentries.saturating_mul(size_of::<SiftPreaggGranCount>()));
    if total_bytes > 0x3fff_ffff {
        return ptr::null_mut();
    }
    let mut out = Vec::with_capacity(total_bytes);
    let cc_hdr = SiftPreaggCellCountsHdr {
        magic: SIFT_PAG_CELL_COUNTS_MAGIC,
        version: SIFT_PAG_CELL_COUNTS_VERSION,
        ncubes: hdr.ncubes,
        ngranules: hdr.ngranules,
        flags: 0,
    };
    // SAFETY: `cc_hdr` is a POD `#[repr(C)]` struct.
    out.extend_from_slice(unsafe {
        slice::from_raw_parts(
            (&raw const cc_hdr).cast::<u8>(),
            size_of::<SiftPreaggCellCountsHdr>(),
        )
    });

    let dir_bytes = (ng + 1) * 4;
    for k in 0..nc {
        let off = (hdr.cubes_off as usize) + k * cd_size;
        let Ok(r_cd) = PreaggCubeDesc::decode(layout, &raw[off..off + cd_size]) else {
            return ptr::null_mut();
        };
        let gd = r_cd.gran_dir_off as usize;
        if gd > len || dir_bytes > len - gd {
            return ptr::null_mut();
        }
        for g in 0..ng {
            let p0 = gd + g * 4;
            let s0 = u32::from_le_bytes([raw[p0], raw[p0 + 1], raw[p0 + 2], raw[p0 + 3]]);
            let s1 = u32::from_le_bytes([raw[p0 + 4], raw[p0 + 5], raw[p0 + 6], raw[p0 + 7]]);
            let Ok(gc) = gran_cell_count(&r_cd, layout, raw, [s0, s1]) else {
                return ptr::null_mut();
            };
            let c_gc = SiftPreaggGranCount {
                ncells: gc.ncells,
                min_block_cells: gc.min_block_cells,
                prunable_dim_mask: gc.prunable_dim_mask,
            };
            // SAFETY: `c_gc` is a POD `#[repr(C)]` struct.
            out.extend_from_slice(unsafe {
                slice::from_raw_parts(
                    (&raw const c_gc).cast::<u8>(),
                    size_of::<SiftPreaggGranCount>(),
                )
            });
        }
    }
    // SAFETY: active PG memory context.
    let dst = unsafe { host_alloc_copy(&out) };
    if dst.is_null() {
        return ptr::null_mut();
    }
    if !len_out.is_null() {
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = out.len() as u64 };
    }
    dst.cast::<c_void>()
}

/// Validates a `SEC_PREAGG_CELL_COUNTS` payload, optionally cross-checking against `pag_sec`.
///
/// # Safety
/// `data` must hold `len` bytes when non-null; `pag_sec` must hold `pag_len` bytes when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_cell_counts_validate(
    data: *const c_void,
    len: u64,
    pag_sec: *const c_void,
    pag_len: u64,
) -> bool {
    // SAFETY: `data` holds `len` readable bytes when non-null.
    let Some(hdr) = (unsafe { super::read_sec_pod::<SiftPreaggCellCountsHdr>(data, len) }) else {
        return false;
    };
    if hdr.magic != SIFT_PAG_CELL_COUNTS_MAGIC
        || hdr.version != SIFT_PAG_CELL_COUNTS_VERSION
        || hdr.ncubes < 1
        || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
        || hdr.ngranules == 0
    {
        return false;
    }
    let expected = (size_of::<SiftPreaggCellCountsHdr>() as u64)
        .saturating_add(u64::from(hdr.ncubes) * u64::from(hdr.ngranules) * 8);
    if len != expected {
        return false;
    }
    if !pag_sec.is_null() && (pag_len as usize) >= size_of::<SiftPreaggSecHdr>() {
        let mut phdr = SiftPreaggSecHdr::default();
        // SAFETY: `pag_sec` holds at least `size_of::<SiftPreaggSecHdr>()` bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                pag_sec.cast::<u8>(),
                (&raw mut phdr).cast::<u8>(),
                size_of::<SiftPreaggSecHdr>(),
            );
        }
        if phdr.magic != SIFT_PREAGG_MAGIC
            || phdr.ncubes != hdr.ncubes
            || phdr.ngranules != hdr.ngranules
        {
            return false;
        }
    }
    true
}

/// Computes the calendar transform bitmask (`SIFT_CFAM_CAL_*`) of a cube descriptor.
///
/// # Safety
/// `cd` must be valid.
pub(crate) unsafe fn sift_preagg_cube_cal_transforms(cd: *const SiftPreaggCubeDesc) -> u16 {
    if cd.is_null() {
        return 0;
    }
    // SAFETY: `cd` is valid.
    let c = unsafe { &*cd };
    let mut mask = 0u16;
    for d in 0..usize::from(c.ndims) {
        let kind = c.dim_kind[d];
        if kind == SIFT_PDIM_MONTH {
            mask |= SIFT_CFAM_CAL_MONTH | SIFT_CFAM_CAL_DATE_SRC;
            continue;
        }
        if !(SIFT_PDIM_TS_DAY..=SIFT_PDIM_DATE_YEAR).contains(&kind) {
            continue;
        }
        let bit = match (kind - SIFT_PDIM_TS_DAY) % 7 {
            0 => SIFT_CFAM_CAL_DAY,
            1 => SIFT_CFAM_CAL_MONTH,
            2 => SIFT_CFAM_CAL_MINUTE,
            3 => SIFT_CFAM_CAL_HOUR,
            4 => SIFT_CFAM_CAL_WEEK,
            5 => SIFT_CFAM_CAL_QUARTER,
            6 => SIFT_CFAM_CAL_YEAR,
            _ => continue,
        };
        mask |= bit;
        mask |= if kind >= SIFT_PDIM_DATE_DAY {
            SIFT_CFAM_CAL_DATE_SRC
        } else {
            SIFT_CFAM_CAL_TS_SRC
        };
    }
    mask
}

/// Computes the order-independent canonical hash of `(dim_leaf, dim_kind)` pairs.
///
/// # Safety
/// `cd` must be valid.
pub(crate) unsafe fn sift_preagg_cube_dims_hash(cd: *const SiftPreaggCubeDesc) -> u64 {
    if cd.is_null() {
        return 0;
    }
    // SAFETY: `cd` is valid.
    let c = unsafe { &*cd };
    let mut h = fmix64(u64::from(c.ndims).wrapping_add(0x9E37_79B9_7F4A_7C15));
    for d in 0..usize::from(c.ndims) {
        let pair = (u64::from(c.dim_leaf[d]) << 8) | u64::from(c.dim_kind[d]);
        h ^= fmix64(pair.wrapping_add(1));
    }
    fmix64(h)
}

/// Computes the semantic state capability bitmask (`SIFT_CFAM_CAP_*`) of a cube.
///
/// # Safety
/// `cd` must be valid.
pub(crate) unsafe fn sift_preagg_cube_state_caps(
    cd: *const SiftPreaggCubeDesc,
    pag_flags: u32,
    ncond_streams: u16,
) -> u32 {
    if cd.is_null() {
        return 0;
    }
    // SAFETY: `cd` is valid.
    let c = unsafe { &*cd };
    let rcd = PreaggCubeDesc {
        nmeasures: c.nmeasures,
        ndistinct: c.ndistinct,
        nsketches: c.nsketches,
        flags: c.flags,
        ..PreaggCubeDesc::default()
    };
    sift_f2_preagg::spec::cube_state_caps(&rcd, pag_flags, ncond_streams)
}

/// Serializes `SEC_PREAGG_FAMILY_META` v2 from a `SEC_PREAGG` buffer.
///
/// # Safety
/// `pag_sec` must hold `pag_len` bytes; `cube_elems` null or `ncubes` `u64`s; `len_out` writable.
pub(crate) unsafe fn sift_preagg_family_meta_serialize(
    pag_sec: *const c_void,
    pag_len: u64,
    grain: u8,
    dict_domains: u16,
    predicate_hash: u64,
    ncond_preds: u16,
    cube_elems: *const u64,
    member_rows: u64,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: `pag_sec` holds `pag_len` readable bytes when non-null.
    let Some((raw, layout, hdr)) = (unsafe { parse_pag_sec_hdr(pag_sec, pag_len, len_out) }) else {
        return ptr::null_mut();
    };
    let len = raw.len();
    if hdr.magic != SIFT_PREAGG_MAGIC
        || hdr.ncubes < 1
        || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
    {
        return ptr::null_mut();
    }
    let nc = usize::from(hdr.ncubes);
    let ng = hdr.ngranules as usize;
    let cd_size = layout.cube_desc_wire_size();
    let dist_bytes = if hdr.dist_off > 0 && hdr.dist_off < pag_len {
        pag_len - hdr.dist_off
    } else {
        0
    };

    let mut r_cds = Vec::with_capacity(nc);
    let mut total_dist_cubes = 0u64;
    for k in 0..nc {
        let cd_off = (hdr.cubes_off as usize) + k * cd_size;
        if cd_off + cd_size > len {
            return ptr::null_mut();
        }
        let Ok(rcd) = PreaggCubeDesc::decode(layout, &raw[cd_off..cd_off + cd_size]) else {
            return ptr::null_mut();
        };
        if rcd.ndistinct > 0 || rcd.nsketches > 0 {
            total_dist_cubes += 1;
        }
        r_cds.push(rcd);
    }

    let total_bytes = size_of::<SiftPreaggFamilyMetaHdr>() + nc * size_of::<SiftPreaggCubeMeta>();
    // SAFETY: active PG memory context.
    let buf = unsafe { host_alloc_bytes(total_bytes, true) };
    if buf.is_null() {
        return ptr::null_mut();
    }
    let mhdr = SiftPreaggFamilyMetaHdr {
        magic: SIFT_PAG_FAMILY_META_MAGIC,
        version: SIFT_PAG_FAMILY_META_VERSION,
        ncubes: hdr.ncubes,
        grain,
        pad0: 0,
        ncond_preds,
        flags: hdr.flags,
        predicate_hash,
        total_stream_bytes: pag_len,
    };
    // SAFETY: `buf` holds header + `nc` `SiftPreaggCubeMeta` entries.
    let cubes_out: &mut [SiftPreaggCubeMeta] = unsafe { super::write_pod_and_tail(buf, &mhdr, nc) };

    for (k, rcd) in r_cds.iter().enumerate() {
        let ccd = rust_cd_to_c(rcd);
        let (cell_count, cells_bytes) =
            sift_f2_preagg::wire::cube::cube_dir_totals(rcd, layout, raw, ng as u32);
        let dist_share = if (rcd.ndistinct > 0 || rcd.nsketches > 0) && total_dist_cubes > 0 {
            dist_bytes / total_dist_cubes
        } else {
            0
        };
        let stream_bytes = align8(((ng as u64) + 1) * 4)
            + u64::from(rcd.nsketches) * (size_of::<SiftPreaggSketchSpec>() as u64)
            + cells_bytes
            + dist_share;
        let elem_count = if !cube_elems.is_null() {
            // SAFETY: `cube_elems` holds `nc` u64s.
            unsafe { *cube_elems.add(k) }
        } else {
            0
        };
        // SAFETY: `&ccd` is valid.
        let cal_transforms = unsafe { sift_preagg_cube_cal_transforms(&ccd) };
        // SAFETY: `&ccd` is valid.
        let state_caps = unsafe { sift_preagg_cube_state_caps(&ccd, hdr.flags, ncond_preds) };
        // SAFETY: `&ccd` is valid.
        let dims_hash = unsafe { sift_preagg_cube_dims_hash(&ccd) };

        cubes_out[k] = SiftPreaggCubeMeta {
            cube_idx: k as u8,
            ndims: rcd.ndims,
            nmeasures: rcd.nmeasures,
            ndistinct: rcd.ndistinct,
            nsketches: rcd.nsketches,
            cube_flags: rcd.flags,
            cal_transforms,
            dict_domains: cube_dict_domains(&ccd, dict_domains),
            ncond_streams: ncond_preds,
            state_caps,
            dims_hash,
            predicate_hash,
            cell_count,
            stream_bytes,
            block_count: stream_bytes.div_ceil(BLCKSZ as u64) as u32,
            avg_cells_per_gran: if hdr.ngranules > 0 {
                cell_count.div_ceil(u64::from(hdr.ngranules)) as u32
            } else {
                0
            },
            elem_count,
            member_row_count: if elem_count > 0 { member_rows } else { 0 },
        };
    }

    if !len_out.is_null() {
        // SAFETY: `len_out` is writable.
        unsafe { *len_out = total_bytes as u64 };
    }
    buf.cast::<c_void>()
}

/// Decodes a `SEC_PREAGG_FAMILY_META` v1 or v2 buffer into `out`.
///
/// # Safety
/// `raw` must hold `len` bytes when non-null; `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_family_meta_decode(
    raw: *const c_void,
    len: u64,
    out: *mut SiftPreaggFamilyMeta,
) -> bool {
    if out.is_null() {
        return false;
    }
    // SAFETY: `out` is writable per caller contract.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `raw` holds `len` readable bytes when non-null.
    let Some(hdr) = (unsafe { super::read_sec_pod::<SiftPreaggFamilyMetaHdr>(raw, len) }) else {
        return false;
    };
    if hdr.magic != SIFT_PAG_FAMILY_META_MAGIC
        || hdr.ncubes < 1
        || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
    {
        return false;
    }
    let cube_size = if hdr.version == SIFT_PAG_FAMILY_META_VERSION {
        size_of::<SiftPreaggCubeMeta>()
    } else if hdr.version == SIFT_PAG_FAMILY_META_VERSION_1 {
        SIFT_PAG_CUBE_META_VER1_SIZE
    } else {
        return false;
    };
    let need = size_of::<SiftPreaggFamilyMetaHdr>() + usize::from(hdr.ncubes) * cube_size;
    if (len as usize) < need {
        return false;
    }
    // SAFETY: `out` is writable.
    let dst = unsafe { &mut *out };
    dst.hdr = hdr;
    let src_base = raw.cast::<u8>();
    for k in 0..usize::from(hdr.ncubes) {
        // SAFETY: `need <= len` guarantees `k * cube_size` lies within `raw`.
        unsafe {
            ptr::copy_nonoverlapping(
                src_base.add(size_of::<SiftPreaggFamilyMetaHdr>() + k * cube_size),
                (&raw mut dst.cube[k]).cast::<u8>(),
                cube_size,
            );
        }
    }
    true
}

/// Synthesizes `SiftPreaggFamilyMeta` from an opened legacy `SiftPreaggPart`.
///
/// # Safety
/// `pp` null or valid; `out` valid and writable.
pub(crate) unsafe fn sift_preagg_family_meta_synth(
    pp: *const SiftPreaggPartView,
    grain: u8,
    dict_domains: u16,
    predicate_hash: u64,
    out: *mut SiftPreaggFamilyMeta,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: `out` is writable.
    unsafe { ptr::write_bytes(out, 0, 1) };
    // SAFETY: `pp` is null or valid.
    let Some(p) = (unsafe { pp.as_ref() }) else {
        return;
    };
    let ncubes = p.hdr.ncubes;
    if ncubes < 1 || usize::from(ncubes) > SIFT_PREAGG_MAX_CUBES {
        return;
    }
    let layout = c_layout_to_rust(p.wire_layout).unwrap_or(WireLayout::Compact);
    // SAFETY: `out` is writable.
    let dst = unsafe { &mut *out };
    dst.hdr = SiftPreaggFamilyMetaHdr {
        magic: SIFT_PAG_FAMILY_META_MAGIC,
        version: SIFT_PAG_FAMILY_META_VERSION,
        ncubes,
        grain,
        pad0: 0,
        ncond_preds: 0,
        flags: p.hdr.flags,
        predicate_hash,
        total_stream_bytes: p.sec_len,
    };
    for k in 0..usize::from(ncubes) {
        let cd = &p.cube[k];
        let next_off = if k + 1 < usize::from(ncubes) {
            u64::from(p.cube[k + 1].gran_dir_off)
        } else if p.hdr.dist_off > 0 {
            p.hdr.dist_off
        } else {
            p.sec_len
        };
        let stream_bytes = next_off.saturating_sub(u64::from(cd.gran_dir_off));
        let cells_bytes = next_off.saturating_sub(cd.cells_off);
        let wsize = cd.to_rust().wire_cell_size(layout) as u64;
        let cells = cells_bytes.checked_div(wsize).unwrap_or(0);
        // SAFETY: `cd` is valid.
        let cal_transforms = unsafe { sift_preagg_cube_cal_transforms(cd) };
        // SAFETY: `cd` is valid.
        let state_caps = unsafe { sift_preagg_cube_state_caps(cd, p.hdr.flags, 0) };
        // SAFETY: `cd` is valid.
        let dims_hash = unsafe { sift_preagg_cube_dims_hash(cd) };

        dst.cube[k] = SiftPreaggCubeMeta {
            cube_idx: k as u8,
            ndims: cd.ndims,
            nmeasures: cd.nmeasures,
            ndistinct: cd.ndistinct,
            nsketches: cd.nsketches,
            cube_flags: cd.flags,
            cal_transforms,
            dict_domains: cube_dict_domains(cd, dict_domains),
            ncond_streams: 0,
            state_caps,
            dims_hash,
            predicate_hash,
            cell_count: cells,
            stream_bytes,
            block_count: stream_bytes.div_ceil(BLCKSZ as u64) as u32,
            avg_cells_per_gran: if p.hdr.ngranules > 0 {
                cells.div_ceil(u64::from(p.hdr.ngranules)) as u32
            } else {
                0
            },
            elem_count: 0,
            member_row_count: 0,
        };
    }
}

/// Accumulates `src` family metadata into `dst`.
///
/// # Safety
/// `dst` must be valid and writable; `src` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_family_meta_accum(
    dst: *mut SiftPreaggFamilyMeta,
    src: *const SiftPreaggFamilyMeta,
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    // SAFETY: `dst` and `src` are valid.
    let d = unsafe { &mut *dst };
    // SAFETY: `src` is valid.
    let s = unsafe { &*src };
    if s.hdr.ncubes == 0 {
        return;
    }
    if d.hdr.ncubes == 0 {
        *d = *s;
        return;
    }
    if d.hdr.ncubes != s.hdr.ncubes {
        return;
    }
    d.hdr.total_stream_bytes += s.hdr.total_stream_bytes;
    for k in 0..usize::from(d.hdr.ncubes) {
        d.cube[k].cell_count += s.cube[k].cell_count;
        d.cube[k].stream_bytes += s.cube[k].stream_bytes;
        d.cube[k].block_count += s.cube[k].block_count;
        d.cube[k].elem_count += s.cube[k].elem_count;
        d.cube[k].member_row_count += s.cube[k].member_row_count;
        d.cube[k].cal_transforms |= s.cube[k].cal_transforms;
        d.cube[k].dict_domains |= s.cube[k].dict_domains;
        d.cube[k].state_caps |= s.cube[k].state_caps;
        if s.cube[k].ncond_streams > d.cube[k].ncond_streams {
            d.cube[k].ncond_streams = s.cube[k].ncond_streams;
        }
    }
}

/// Scales all count/byte fields in `fm` by `factor`.
///
/// # Safety
/// `fm` must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_family_meta_scale(fm: *mut SiftPreaggFamilyMeta, factor: f64) {
    if fm.is_null() {
        return;
    }
    // SAFETY: `fm` is valid and writable.
    let m = unsafe { &mut *fm };
    m.hdr.total_stream_bytes = ((m.hdr.total_stream_bytes as f64) * factor) as u64;
    for k in 0..usize::from(m.hdr.ncubes) {
        m.cube[k].cell_count = ((m.cube[k].cell_count as f64) * factor) as u64;
        m.cube[k].stream_bytes = ((m.cube[k].stream_bytes as f64) * factor) as u64;
        m.cube[k].block_count = ((m.cube[k].block_count as f64) * factor) as u32;
        m.cube[k].elem_count = ((m.cube[k].elem_count as f64) * factor) as u64;
        m.cube[k].member_row_count = ((m.cube[k].member_row_count as f64) * factor) as u64;
    }
}

/// Computes the unified cost-based cube routing score.
///
/// # Safety
/// `cm` and `in_ptr` must be valid.
pub(crate) unsafe fn sift_preagg_cube_route_cost(
    cm: *const SiftPreaggCubeMeta,
    in_ptr: *const SiftPreaggRouteInput,
) -> f64 {
    // SAFETY: `cm` is valid.
    let c = unsafe { &*cm };
    // SAFETY: `in_ptr` is valid.
    let r = unsafe { &*in_ptr };
    let sel = if r.granule_grain {
        r.selectivity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let projected_compressed_bytes =
        ((c.stream_bytes as f64) * sel) / (PreaggGroupHdr::WIRE_SIZE as f64);
    let candidate_cells = (c.cell_count as f64) * sel;
    let output_groups = if r.groups > 0.0 {
        r.groups.min(candidate_cells.max(1.0))
    } else {
        0.0
    };
    let uncovered_source_work = r.uncovered_rows + (r.uncovered_preds as f64) * 1000.0;
    let membership_lookup_work = (if r.has_scope {
        candidate_cells * 0.5
    } else {
        0.0
    }) + (if r.has_lookup { candidate_cells } else { 0.0 });
    projected_compressed_bytes
        + candidate_cells
        + output_groups
        + uncovered_source_work
        + membership_lookup_work
        + (c.ndims as f64) * 0.01
}
