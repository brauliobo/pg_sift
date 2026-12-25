//! PAG2 wire structs, layout discriminators, descriptor unpackers, and section
//! validators split from `preagg_v2_read.rs`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_abi::format::SIFT_PDIM_DICT32;
use sift_abi::format::SIFT_PDIM_IMAGE32;
use sift_abi::format::SIFT_PDIM_INT64;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_preagg::wire::{
    SIFT_PAG_HAS_DIM_NULLS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT,
    SIFT_PREAGG_MAGIC, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST,
    SIFT_PREAGG_MAX_MEAS, SIFT_PREAGG_MAX_SKETCHES, SIFT_PREAGG_PACKED_VERSION,
    SIFT_PREAGG_SEEK_VERSION, SIFT_PREAGG_SKETCH_VERSION, SIFT_PREAGG_SOA_VERSION,
    SIFT_PREAGG_V2_PACKED_VERSION, SIFT_PREAGG_V2_SKETCH_VERSION, SIFT_PREAGG_V2_VERSION,
    SIFT_PREAGG_VERSION,
};
use sift_host::SiftError;

use crate::f2_derived_compact_ffi::SiftPartBuf;
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2c_preagg_derived_ffi::preagg_soa_pack::{
    SiftPreaggGranNulls, SiftPreaggSecHdr, SiftPreaggSketchSpec,
};
use crate::f2d_storage_ffi::abi::{SEC_PREAGG, SEC_PREAGG_ROLLUP, sift_f2d_part_section};
use crate::ffi_guard;

use super::pg_alloc_cur;

const SIFT_DERIVED_LEAF_BASE: u16 = 0xFF00;
const SIFT_PREAGG_V2_MAX_DIMS: u8 = 4;
const SIFT_PREAGG_V2_MAX_MEAS: u8 = 8;
const SIFT_PREAGG_V2_MAX_DIST: u8 = 4;
const SIFT_PREAGG_V2_MAX_SKETCHES: u8 = 8;
const SIFT_PSK_HLL32: u16 = 1;
const SIFT_PSK_KLL: u16 = 4;
const SIFT_PSK_KLL_TIMESTAMP: u16 = 6;
const SIFT_KLL_K_MIN: u16 = 64;
const SIFT_KLL_K_MAX: u16 = 1024;
const OFF_PART_HDR_NCOLS: usize = 30;
const OFF_PART_HDR_NGRANULES: usize = 48;

pub const SIFT_PAG_WIRE_INVALID: u32 = 0;
pub const SIFT_PAG_WIRE_LEGACY_V2: u32 = 1;
pub const SIFT_PAG_WIRE_LEGACY_RC8: u32 = 2;
pub const SIFT_PAG_WIRE_COMPACT: u32 = 3;
pub const SIFT_PAG_WIRE_SOA: u32 = 4;

/// C-ABI mirror of `SiftPreaggSpan` header (24 bytes, followed by flexible `data[]`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggSpan {
    pub refs: u32,
    pub _pad: u32,
    pub cap: u64,
    pub owned: *mut c_void,
}

const _: () = assert!(size_of::<CPreaggSpan>() == 24);

/// C-ABI mirror of `SiftPreaggRead` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggRead {
    pub dir: *mut u32,
    pub from: u64,
    pub to: u64,
    pub span: *mut CPreaggSpan,
    pub cell_span: *mut CPreaggSpan,
    pub cell_used: u64,
    pub nulls: *mut SiftPreaggGranNulls,
}

const _: () = assert!(size_of::<CPreaggRead>() == 56);

/// C-ABI mirror of `SiftPreaggPart` (13512 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggPart {
    pub part: *const c_void,
    pub hdr: SiftPreaggSecHdr,
    pub cube: [SiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub sketches: [[SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES]; SIFT_PREAGG_MAX_CUBES],
    pub sec_len: u64,
    pub sec_base: u64,
    pub sec_tag: u16,
    pub _pad: u16,
    pub wire_layout: u32,
    pub read: *mut CPreaggRead,
}

const _: () = assert!(size_of::<CPreaggPart>() == 13512);

/// C-ABI mirror of `SiftPreaggGran` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggGran {
    pub ncells: u32,
    pub granule: u32,
    pub cells: *mut c_void,
    pub rel: *mut c_void,
    pub pp: *const CPreaggPart,
    pub cx: *mut c_void,
    pub dist: SiftPartBuf,
    pub span: *mut CPreaggSpan,
    pub borrowed: bool,
    pub pruned_all: bool,
    pub _pad: [u8; 6],
    pub read_key: u64,
    pub soa: *mut c_void,
}

const _: () = assert!(size_of::<CPreaggGran>() == 96);

/// C-ABI mirror of legacy `SiftPreaggCubeDescV2` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CCubeDescV2 {
    ndims: u8,
    nmeasures: u8,
    ndistinct: u8,
    flags: u8,
    gran_dir_off: u32,
    cells_off: u64,
    dim_leaf: [u16; 4],
    dim_kind: [u8; 4],
    meas_kind: [u8; 8],
    meas_leaf: [u16; 8],
    dist_leaf: [u16; 4],
    max_groups_per_gran: u32,
    bin_meas: u8,
    nsketches: u8,
    enum_leaf: u16,
    pad: [u8; 4],
    bin_cut: [f64; 2],
}

const _: () = assert!(size_of::<CCubeDescV2>() == 88);

use crate::f2c_preagg_derived_ffi::host_try::host_try_unit;
use crate::r3_f2_gp_ffi::f2_part_ffi::read::sift_part_section;

unsafe extern "C" {
    fn sift_part_read_section_bytes(
        rel: *mut c_void,
        part: *const c_void,
        sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
        off: u64,
        len: u64,
        out: *mut c_void,
    );
    fn sift_part_section_length(
        rel: *mut c_void,
        part: *const c_void,
        sec: *const crate::r3_f2_gp_ffi::f2_part_ffi::CSecDirEntry,
    ) -> u64;
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) unsafe fn sift_r3_part_read_sec_bytes_try(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    off: u64,
    len: u64,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        host_try_unit(err, || {
            let sec = sift_part_section(part, tag);
            sift_part_read_section_bytes(rel, part, sec, off, len, out);
        })
    }
}

#[inline]
unsafe fn sift_r3_part_sec_len_try(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    out_len: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zero-Drop closure inside `SIFT_HOST_TRY`.
    unsafe {
        *out_len = 0;
        host_try_unit(err, || {
            *out_len = sift_part_section_length(rel, part, sec.cast());
        })
    }
}

#[inline]
pub(crate) fn corrupt(what: &str) -> SiftError {
    SiftError::CorruptIndex {
        msg: format!("The pre-aggregate section of a part is damaged: {what}."),
        detail: String::new(),
    }
}

#[inline]
pub(crate) const fn align8(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
pub(crate) const fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[inline]
pub(crate) const fn sec_within(base: u64, off: u64, len: u64, slen: u64) -> bool {
    base <= slen && range_within(off, len, slen - base)
}

#[inline]
pub(crate) const fn version_ok(v: u16) -> bool {
    matches!(
        v,
        SIFT_PREAGG_V2_VERSION
            | SIFT_PREAGG_V2_SKETCH_VERSION
            | SIFT_PREAGG_V2_PACKED_VERSION
            | SIFT_PREAGG_VERSION
            | SIFT_PREAGG_SKETCH_VERSION
            | SIFT_PREAGG_PACKED_VERSION
            | SIFT_PREAGG_SOA_VERSION
            | SIFT_PREAGG_SEEK_VERSION
    )
}

#[inline]
pub(crate) const fn version_is_legacy(v: u16) -> bool {
    matches!(
        v,
        SIFT_PREAGG_V2_VERSION | SIFT_PREAGG_V2_SKETCH_VERSION | SIFT_PREAGG_V2_PACKED_VERSION
    )
}

#[inline]
pub(crate) const fn version_is_soa(v: u16) -> bool {
    v == SIFT_PREAGG_SOA_VERSION || v == SIFT_PREAGG_SEEK_VERSION
}

#[inline]
pub(crate) const fn version_has_sketches(v: u16) -> bool {
    v != SIFT_PREAGG_V2_VERSION && v != SIFT_PREAGG_VERSION
}

#[inline]
pub(crate) const fn is_byte_dir(layout: u32) -> bool {
    layout == SIFT_PAG_WIRE_COMPACT || layout == SIFT_PAG_WIRE_SOA
}

#[inline]
pub(crate) const fn layout_cube_desc_size(layout: u32) -> u64 {
    if layout == SIFT_PAG_WIRE_LEGACY_V2 {
        size_of::<CCubeDescV2>() as u64
    } else {
        size_of::<SiftPreaggCubeDesc>() as u64
    }
}

#[inline]
pub(crate) fn layout_wire_cell_size(cd: &SiftPreaggCubeDesc, layout: u32) -> u32 {
    let hdr = if layout == SIFT_PAG_WIRE_LEGACY_V2 {
        48u32
    } else {
        144u32
    };
    hdr + (cd.cell_size() - 144)
}

pub(crate) fn preagg_read_raw(
    rel: *mut c_void,
    part: *const c_void,
    sec_tag: u16,
    sec_base: u64,
    off: u64,
    len: u64,
    out: *mut u8,
) -> Result<(), SiftError> {
    crate::guard::host_try(|eb| {
        // SAFETY: `sift_r3_part_read_sec_bytes_try` wraps PG read in `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_part_read_sec_bytes_try(rel, part, sec_tag, sec_base + off, len, out.cast(), eb)
        }
    })?;
    Ok(())
}

pub(crate) fn preagg_read_bytes(
    rel: *mut c_void,
    pp: &CPreaggPart,
    off: u64,
    len: u64,
    out: *mut u8,
) -> Result<(), SiftError> {
    preagg_read_raw(rel, pp.part, pp.sec_tag, pp.sec_base, off, len, out)
}

pub(crate) fn wire_layout_from_hdr(hdr: &SiftPreaggSecHdr, first_gran_dir_off: u32) -> u32 {
    if !version_ok(hdr.version) || hdr.ncubes < 1 || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
    {
        return SIFT_PAG_WIRE_INVALID;
    }
    if version_is_soa(hdr.version) {
        return SIFT_PAG_WIRE_SOA;
    }
    if !version_is_legacy(hdr.version) {
        return SIFT_PAG_WIRE_COMPACT;
    }
    if u64::from(first_gran_dir_off) == hdr.cubes_off + u64::from(hdr.ncubes) * 88 {
        return SIFT_PAG_WIRE_LEGACY_V2;
    }
    if u64::from(first_gran_dir_off) == hdr.cubes_off + u64::from(hdr.ncubes) * 152 {
        return SIFT_PAG_WIRE_LEGACY_RC8;
    }
    SIFT_PAG_WIRE_INVALID
}

pub(crate) fn v5_layout_from_span(cd: &SiftPreaggCubeDesc, last_dir: u32, span: u64) -> u32 {
    let wsize = u64::from(cd.cell_size());
    if last_dir == 0 {
        return SIFT_PAG_WIRE_INVALID;
    }
    if align8(u64::from(last_dir)) == span {
        return SIFT_PAG_WIRE_COMPACT;
    }
    if wsize > 0
        && u64::from(last_dir) <= span / wsize
        && align8(u64::from(last_dir) * wsize) == span
    {
        return SIFT_PAG_WIRE_LEGACY_RC8;
    }
    SIFT_PAG_WIRE_COMPACT
}

pub(crate) fn wire_layout_buf(sec: &[u8]) -> u32 {
    if sec.len() < size_of::<SiftPreaggSecHdr>() {
        return SIFT_PAG_WIRE_INVALID;
    }
    // SAFETY: `sec` holds at least 32 bytes.
    let hdr: SiftPreaggSecHdr = unsafe { ptr::read_unaligned(sec.as_ptr().cast()) };
    let slen = sec.len() as u64;
    if hdr.magic != SIFT_PREAGG_MAGIC
        || !version_ok(hdr.version)
        || hdr.ncubes < 1
        || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
    {
        return SIFT_PAG_WIRE_INVALID;
    }
    if version_is_soa(hdr.version) {
        return SIFT_PAG_WIRE_SOA;
    }
    if !version_is_legacy(hdr.version) {
        if hdr.cubes_off <= slen && u64::from(hdr.ncubes) * 152 <= slen - hdr.cubes_off {
            for k in 0..usize::from(hdr.ncubes) {
                let off = (hdr.cubes_off as usize) + k * 152;
                // SAFETY: `off + 152 <= sec.len()`.
                let cd: SiftPreaggCubeDesc =
                    unsafe { ptr::read_unaligned(sec.as_ptr().add(off).cast()) };
                let gdo = u64::from(cd.gran_dir_off);
                if gdo > slen || (u64::from(hdr.ngranules) + 1) * 4 > slen - gdo {
                    break;
                }
                let ld_off = (gdo + u64::from(hdr.ngranules) * 4) as usize;
                let last_dir = u32::from_le_bytes([
                    sec[ld_off],
                    sec[ld_off + 1],
                    sec[ld_off + 2],
                    sec[ld_off + 3],
                ]);
                if last_dir == 0 {
                    continue;
                }
                let next_off = if k + 1 < usize::from(hdr.ncubes) {
                    let noff = (hdr.cubes_off as usize) + (k + 1) * 152;
                    // SAFETY: `noff + 152 <= sec.len()`.
                    let ncd: SiftPreaggCubeDesc =
                        unsafe { ptr::read_unaligned(sec.as_ptr().add(noff).cast()) };
                    u64::from(ncd.gran_dir_off)
                } else if hdr.dist_off != 0 {
                    hdr.dist_off
                } else {
                    slen
                };
                if cd.cells_off <= next_off && next_off <= slen {
                    return v5_layout_from_span(&cd, last_dir, next_off - cd.cells_off);
                }
                break;
            }
        }
        return SIFT_PAG_WIRE_COMPACT;
    }
    if hdr.cubes_off > slen || slen - hdr.cubes_off < 8 {
        return SIFT_PAG_WIRE_INVALID;
    }
    let foff = (hdr.cubes_off + 4) as usize;
    let first_gdir = u32::from_le_bytes([sec[foff], sec[foff + 1], sec[foff + 2], sec[foff + 3]]);
    wire_layout_from_hdr(&hdr, first_gdir)
}

pub(crate) fn unpack_cube_desc(layout: u32, raw: &[u8]) -> SiftPreaggCubeDesc {
    if layout != SIFT_PAG_WIRE_LEGACY_V2 {
        // SAFETY: `raw` holds 152 bytes.
        return unsafe { ptr::read_unaligned(raw.as_ptr().cast()) };
    }
    // SAFETY: `raw` holds 88 bytes.
    let v2: CCubeDescV2 = unsafe { ptr::read_unaligned(raw.as_ptr().cast()) };
    let mut out = SiftPreaggCubeDesc {
        ndims: v2.ndims,
        nmeasures: v2.nmeasures,
        ndistinct: v2.ndistinct,
        flags: v2.flags,
        gran_dir_off: v2.gran_dir_off,
        cells_off: v2.cells_off,
        dim_leaf: [0; SIFT_PREAGG_MAX_DIMS],
        dim_kind: [0; SIFT_PREAGG_MAX_DIMS],
        meas_kind: [0; SIFT_PREAGG_MAX_MEAS],
        meas_leaf: [0; SIFT_PREAGG_MAX_MEAS],
        dist_leaf: [0; SIFT_PREAGG_MAX_DIST],
        max_groups_per_gran: v2.max_groups_per_gran,
        bin_meas: v2.bin_meas,
        nsketches: v2.nsketches,
        enum_leaf: v2.enum_leaf,
        bin_cut: v2.bin_cut,
    };
    out.dim_leaf[..4].copy_from_slice(&v2.dim_leaf);
    out.dim_kind[..4].copy_from_slice(&v2.dim_kind);
    out.meas_kind[..8].copy_from_slice(&v2.meas_kind);
    out.meas_leaf[..8].copy_from_slice(&v2.meas_leaf);
    out.dist_leaf[..4].copy_from_slice(&v2.dist_leaf);
    out
}

pub(crate) fn gran_wire_range(
    cd: &SiftPreaggCubeDesc,
    layout: u32,
    pf: *const u32,
    g: u32,
) -> (u64, u64) {
    // SAFETY: `pf` holds at least `g + 2` entries.
    let (a, b) = unsafe { (*pf.add(g as usize), *pf.add((g + 1) as usize)) };
    if !is_byte_dir(layout) {
        let wsize = u64::from(layout_wire_cell_size(cd, layout));
        (
            cd.cells_off + u64::from(a) * wsize,
            cd.cells_off + u64::from(b) * wsize,
        )
    } else {
        (cd.cells_off + u64::from(a), cd.cells_off + u64::from(b))
    }
}

pub(crate) fn check_places_impl(
    hdr: &SiftPreaggSecHdr,
    layout: u32,
    len: u64,
) -> Result<(), SiftError> {
    if hdr.magic != SIFT_PREAGG_MAGIC || layout == SIFT_PAG_WIRE_INVALID {
        return Err(corrupt("its header"));
    }
    if hdr.ncubes < 1
        || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
        || !hdr.cubes_off.is_multiple_of(8)
        || hdr.cubes_off > len
        || u64::from(hdr.ncubes) * layout_cube_desc_size(layout) > len - hdr.cubes_off
    {
        return Err(corrupt("its cubes"));
    }
    if hdr.dist_off > len {
        return Err(corrupt("its distinct values"));
    }
    Ok(())
}

pub(crate) fn check_cubes_impl(
    part: *const c_void,
    tag: u16,
    hdr: &SiftPreaggSecHdr,
    layout: u32,
    cubes: &[SiftPreaggCubeDesc],
    len: u64,
    nvirtual: c_int,
) -> Result<(), SiftError> {
    let narrow = layout == SIFT_PAG_WIRE_LEGACY_V2;
    let max_dims = if narrow {
        SIFT_PREAGG_V2_MAX_DIMS
    } else {
        SIFT_PREAGG_MAX_DIMS as u8
    };
    let max_meas = if narrow {
        SIFT_PREAGG_V2_MAX_MEAS
    } else {
        SIFT_PREAGG_MAX_MEAS as u8
    };
    let max_dist = if narrow {
        SIFT_PREAGG_V2_MAX_DIST
    } else {
        SIFT_PREAGG_MAX_DIST as u8
    };
    let max_sketches = if narrow {
        SIFT_PREAGG_V2_MAX_SKETCHES
    } else {
        SIFT_PREAGG_MAX_SKETCHES as u8
    };
    // SAFETY: `part` is a valid `SiftPart`.
    let (part_ncols, part_ng) = unsafe {
        let p = part.cast::<u8>();
        (
            p.add(OFF_PART_HDR_NCOLS).cast::<u16>().read(),
            p.add(OFF_PART_HDR_NGRANULES).cast::<u32>().read(),
        )
    };
    // SAFETY: non-throwing section lookup.
    let has_rollup =
        tag == SEC_PREAGG && !unsafe { sift_f2d_part_section(part, SEC_PREAGG_ROLLUP) }.is_null();
    let ng_ok = if tag == SEC_PREAGG_ROLLUP {
        hdr.ngranules >= 1 && (part_ng <= 1 || hdr.ngranules == part_ng)
    } else if has_rollup {
        hdr.ngranules == 1
    } else {
        hdr.ngranules == part_ng || hdr.ngranules == 1
    };
    if hdr.magic != SIFT_PREAGG_MAGIC
        || !version_ok(hdr.version)
        || hdr.ncubes < 1
        || usize::from(hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
        || !ng_ok
    {
        return Err(corrupt("its header"));
    }
    let virt_end = SIFT_DERIVED_LEAF_BASE.saturating_add(nvirtual.max(0) as u16);
    for cd in cubes {
        let sk_off = u64::from(cd.gran_dir_off) + align8((u64::from(hdr.ngranules) + 1) * 4);
        if cd.ndims > max_dims
            || cd.nmeasures > max_meas
            || cd.ndistinct > max_dist
            || cd.bin_meas > cd.nmeasures
            || cd.nsketches > max_sketches
            || (cd.nsketches != 0
                && (!version_has_sketches(hdr.version)
                    || cd.cells_off != sk_off + u64::from(cd.nsketches) * 8))
            || (cd.bin_meas != 0
                && (!cd.bin_cut[0].is_finite()
                    || !cd.bin_cut[1].is_finite()
                    || cd.bin_cut[0] >= cd.bin_cut[1]))
            || !cd.gran_dir_off.is_multiple_of(4)
            || u64::from(cd.gran_dir_off) + (u64::from(hdr.ngranules) + 1) * 4 > len
            || cd.cells_off > len
        {
            return Err(corrupt("a cube"));
        }
        for d in 0..usize::from(cd.ndims) {
            if cd.dim_kind[d] < SIFT_PDIM_INT64
                || cd.dim_kind[d] > SIFT_PDIM_IMAGE32
                || (cd.dim_leaf[d] >= part_ncols
                    && (cd.dim_leaf[d] < SIFT_DERIVED_LEAF_BASE
                        || cd.dim_leaf[d] >= virt_end
                        || cd.dim_kind[d] != SIFT_PDIM_DICT32))
            {
                return Err(corrupt("a dimension of a cube"));
            }
        }
        for m in 0..usize::from(cd.nmeasures) {
            if cd.meas_leaf[m] >= part_ncols {
                return Err(corrupt("a measure of a cube"));
            }
        }
        for d in 0..usize::from(cd.ndistinct) {
            if cd.dist_leaf[d] >= part_ncols {
                return Err(corrupt("a distinct column of a cube"));
            }
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0
            && ((cd.flags & SIFT_PCUBE_ELEM_ENUM) == 0 || cd.bin_meas == 0)
        {
            return Err(corrupt("non-null enum counts without a bucketed enum cube"));
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0
            && ((cd.flags & SIFT_PCUBE_PER_FACT) == 0 || cd.enum_leaf >= part_ncols)
        {
            return Err(corrupt("an enum column of a cube"));
        }
    }
    Ok(())
}

#[inline]
fn sketch_spec_ok(spec: SiftPreaggSketchSpec, ncols: u16) -> bool {
    if spec.leaf >= ncols
        || spec.pad != 0
        || spec.kind < SIFT_PSK_HLL32
        || spec.kind > SIFT_PSK_KLL_TIMESTAMP
    {
        return false;
    }
    if spec.kind < SIFT_PSK_KLL {
        spec.k == 0
    } else {
        spec.k >= SIFT_KLL_K_MIN && spec.k <= SIFT_KLL_K_MAX
    }
}

pub(crate) fn check_sketches_impl(
    part: *const c_void,
    cd: &SiftPreaggCubeDesc,
    sketches: &[SiftPreaggSketchSpec],
) -> Result<(), SiftError> {
    // SAFETY: `part` is a valid `SiftPart`.
    let part_ncols = unsafe {
        part.cast::<u8>()
            .add(OFF_PART_HDR_NCOLS)
            .cast::<u16>()
            .read()
    };
    for &s in sketches.iter().take(usize::from(cd.nsketches)) {
        if !sketch_spec_ok(s, part_ncols) {
            return Err(corrupt("a sketch column of a cube"));
        }
    }
    Ok(())
}

pub(crate) fn check_granule_dir_impl(
    cd: &SiftPreaggCubeDesc,
    layout: u32,
    dir: &[u32],
    ng: u32,
    len: u64,
) -> Result<(), SiftError> {
    if dir[0] != 0 {
        return Err(corrupt("the start of a cube's cell directory"));
    }
    let byte_dir = is_byte_dir(layout);
    let wsize = u64::from(layout_wire_cell_size(cd, layout));
    for g in 0..(ng as usize) {
        let ok = dir[g] <= dir[g + 1]
            && cd.cells_off <= len
            && if byte_dir {
                u64::from(dir[g + 1]) <= len - cd.cells_off
            } else {
                u64::from(dir[g + 1]) * wsize <= len - cd.cells_off
            };
        if !ok {
            return Err(corrupt("the cells of a granule"));
        }
    }
    Ok(())
}

/* ---- Validator SIFT_RS_CALL Entrypoints ---- */

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_check_places`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_check_places(
    hdr: *const SiftPreaggSecHdr,
    layout: u32,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `hdr` is valid per caller contract.
        check_places_impl(unsafe { &*hdr }, layout, len)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_check_cubes`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_check_cubes(
    part: *const c_void,
    tag: u16,
    hdr: *const SiftPreaggSecHdr,
    layout: u32,
    cube: *const SiftPreaggCubeDesc,
    len: u64,
    nvirtual: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `hdr` is valid.
        let h = unsafe { &*hdr };
        let nc = usize::from(h.ncubes).min(SIFT_PREAGG_MAX_CUBES);
        let cs = {
            // SAFETY: `cube` holds `nc` descriptors.
            unsafe { crate::guard::opt_slice(cube, nc) }
        };
        check_cubes_impl(part, tag, h, layout, cs, len, nvirtual)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_check_sketches`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_check_sketches(
    part: *const c_void,
    cd: *const SiftPreaggCubeDesc,
    sketches: *const SiftPreaggSketchSpec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cd` is valid.
        let c = unsafe { &*cd };
        let sk = if c.nsketches == 0 || sketches.is_null() {
            &[]
        } else {
            // SAFETY: `sketches` holds `c.nsketches` specs.
            unsafe { slice::from_raw_parts(sketches, usize::from(c.nsketches)) }
        };
        check_sketches_impl(part, c, sk)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_check_granule_dir`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_check_granule_dir(
    cd: *const SiftPreaggCubeDesc,
    layout: u32,
    dir: *const u32,
    ng: u32,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `cd` is valid and `dir` holds `ng + 1` entries.
        let (c, ds) = unsafe { (&*cd, slice::from_raw_parts(dir, (ng as usize) + 1)) };
        check_granule_dir_impl(c, layout, ds, ng, len)
    })
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_preagg_part_open_embedded`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_preagg_part_open_embedded(
    rel: *mut c_void,
    part: *const c_void,
    tag: u16,
    off: u64,
    len: u64,
    nvirtual: c_int,
    out_pp: *mut *mut CPreaggPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: non-throwing section lookup.
        let sec = unsafe { sift_f2d_part_section(part, tag) };
        let mut sec_total = 0u64;
        crate::guard::host_try(|eb| {
            // SAFETY: wraps `sift_part_section_length` in `SIFT_HOST_TRY`.
            unsafe { sift_r3_part_sec_len_try(rel, part, sec.cast(), &mut sec_total, eb) }
        })?;
        let raw_pp = pg_alloc_cur(size_of::<CPreaggPart>(), true)?.cast::<CPreaggPart>();
        // SAFETY: `raw_pp` is freshly allocated zeroed `CPreaggPart`.
        let pp = unsafe { &mut *raw_pp };
        pp.part = part;
        pp.sec_tag = tag;
        pp.sec_base = off;
        pp.sec_len = len;
        if len < size_of::<SiftPreaggSecHdr>() as u64 || !range_within(off, len, sec_total) {
            return Err(corrupt("its size"));
        }
        preagg_read_raw(
            rel,
            part,
            tag,
            off,
            0,
            size_of::<SiftPreaggSecHdr>() as u64,
            (&raw mut pp.hdr).cast::<u8>(),
        )?;
        if pp.hdr.magic != SIFT_PREAGG_MAGIC
            || !version_ok(pp.hdr.version)
            || pp.hdr.ncubes < 1
            || usize::from(pp.hdr.ncubes) > SIFT_PREAGG_MAX_CUBES
            || !pp.hdr.cubes_off.is_multiple_of(8)
            || pp.hdr.cubes_off > len
        {
            return Err(corrupt("its header"));
        }
        if version_is_legacy(pp.hdr.version) {
            if len - pp.hdr.cubes_off < 8 {
                return Err(corrupt("its cubes"));
            }
            let mut fg = [0u8; 4];
            preagg_read_raw(
                rel,
                part,
                tag,
                off,
                pp.hdr.cubes_off + 4,
                4,
                fg.as_mut_ptr(),
            )?;
            pp.wire_layout = wire_layout_from_hdr(&pp.hdr, u32::from_le_bytes(fg));
        } else {
            pp.wire_layout = if version_is_soa(pp.hdr.version) {
                SIFT_PAG_WIRE_SOA
            } else {
                SIFT_PAG_WIRE_COMPACT
            };
        }
        check_places_impl(&pp.hdr, pp.wire_layout, len)?;
        let nc = usize::from(pp.hdr.ncubes);
        if pp.wire_layout == SIFT_PAG_WIRE_LEGACY_V2 {
            let mut raw = vec![0u8; nc * size_of::<CCubeDescV2>()];
            preagg_read_raw(
                rel,
                part,
                tag,
                off,
                pp.hdr.cubes_off,
                raw.len() as u64,
                raw.as_mut_ptr(),
            )?;
            for k in 0..nc {
                pp.cube[k] = unpack_cube_desc(SIFT_PAG_WIRE_LEGACY_V2, &raw[k * 88..(k + 1) * 88]);
            }
        } else {
            preagg_read_raw(
                rel,
                part,
                tag,
                off,
                pp.hdr.cubes_off,
                (nc * size_of::<SiftPreaggCubeDesc>()) as u64,
                pp.cube.as_mut_ptr().cast::<u8>(),
            )?;
            if pp.wire_layout == SIFT_PAG_WIRE_COMPACT {
                for k in 0..nc {
                    let cd = &pp.cube[k];
                    if !range_within(
                        u64::from(cd.gran_dir_off),
                        (u64::from(pp.hdr.ngranules) + 1) * 4,
                        len,
                    ) {
                        break;
                    }
                    let mut ld = [0u8; 4];
                    preagg_read_raw(
                        rel,
                        part,
                        tag,
                        off,
                        u64::from(cd.gran_dir_off) + u64::from(pp.hdr.ngranules) * 4,
                        4,
                        ld.as_mut_ptr(),
                    )?;
                    let last_dir = u32::from_le_bytes(ld);
                    if last_dir == 0 {
                        continue;
                    }
                    let next_off = if k + 1 < nc {
                        u64::from(pp.cube[k + 1].gran_dir_off)
                    } else if pp.hdr.dist_off != 0 {
                        pp.hdr.dist_off
                    } else {
                        len
                    };
                    if cd.cells_off <= next_off && next_off <= len {
                        pp.wire_layout = v5_layout_from_span(cd, last_dir, next_off - cd.cells_off);
                    }
                    break;
                }
            }
        }
        check_cubes_impl(
            part,
            tag,
            &pp.hdr,
            pp.wire_layout,
            &pp.cube[..nc],
            len,
            nvirtual,
        )?;
        if (pp.hdr.flags & SIFT_PAG_HAS_DIM_NULLS) != 0
            && (pp.wire_layout == SIFT_PAG_WIRE_LEGACY_V2
                || !range_within(
                    pp.hdr.cubes_off + (nc as u64) * 152,
                    (nc as u64) * u64::from(pp.hdr.ngranules) * 8,
                    len,
                ))
        {
            return Err(corrupt("the NULL dimensions of its cubes"));
        }
        for k in 0..nc {
            let cd = pp.cube[k];
            let bytes = usize::from(cd.nsketches) * size_of::<SiftPreaggSketchSpec>();
            if bytes == 0 {
                continue;
            }
            preagg_read_raw(
                rel,
                part,
                tag,
                off,
                cd.cells_off - (bytes as u64),
                bytes as u64,
                pp.sketches[k].as_mut_ptr().cast::<u8>(),
            )?;
            check_sketches_impl(part, &cd, &pp.sketches[k])?;
        }
        pp.read = pg_alloc_cur(nc * size_of::<CPreaggRead>(), true)?.cast::<CPreaggRead>();
        // SAFETY: `out_pp` is writable.
        unsafe { out_pp.write(raw_pp) };
        Ok(())
    })
}
