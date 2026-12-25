//! Live C-ABI FFI exports backed by `sift-f2-preagg`, replacing:
//! - `src/col/f2/preagg/v2_soa_pack.c`
//! - `src/col/f2/preagg/v2_soa_fact.c` (pack path)

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_f2_preagg::compact::pack_granule;
use sift_f2_preagg::soa_pack::{SIFT_PAG_SOA_MIN_CELLS, SIFT_SOA_SLICE_SEEK_BLOCKS, soa_gran_pack};
use sift_f2_preagg::wire::{
    PreaggCell, PreaggCubeDesc, SIFT_PAG_HAS_DIM_NULLS, SIFT_PAG_HAS_DIM_NULLS_ANY,
    SIFT_PAG_HAS_DIM_NULLS_ZERO, SIFT_PAG_HAS_PACKED_DIST, SIFT_PAG_NULLS_HAS_ZERO,
    SIFT_PCUBE_ROLLUP_ELIDED, SIFT_PREAGG_MAGIC, SIFT_PREAGG_MAX_CUBES, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS, SIFT_PREAGG_MAX_SKETCHES,
    SIFT_PREAGG_PACKED_VERSION, SIFT_PREAGG_SEEK_VERSION, SIFT_PREAGG_SKETCH_VERSION,
    SIFT_PREAGG_SOA_VERSION, SIFT_PREAGG_VERSION, WireLayout,
};

use crate::f2_derived_compact_ffi::preagg_rollup::{
    sift_preagg_rollup_elidable, sift_preagg_rollup_elide,
};
use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggCubeDesc;
use crate::f2_derived_compact_ffi::{
    SiftPartBuf, host_alloc_bytes, host_free_ptr, part_buf_append, part_buf_free, read_u64_le,
};

use super::preagg_soa_read::host_alloc_copy;
use super::{
    F2C_PV_ELIDE, F2C_PV_ELIDE_CHILDREN, F2C_PV_ELIDE_GRANULE, F2C_PV_ELIDE_GROUP_END,
    F2C_PV_ELIDE_SAME_REFS, F2C_PV_SOA_BINS_PICK, F2C_PV_SOA_BINS_TRACK, F2C_PV_SOA_PACK_BINS,
    F2C_PV_SOA_PACK_FACT, F2C_PV_SOA_PUT_MEAS_HEAD, f2c_phase_visit, format_24_ext_write_allowed,
};

const F2C_PV_NULLS_ASSEMBLE: c_int = 50;
const F2C_PV_NULLS_CUBE: c_int = 51;
const F2C_PV_NULLS_ADD: c_int = 52;

/// C-ABI mirror of `SiftPreaggGranNulls` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggGranNulls {
    pub n: u16,
    pub pat: [u16; 3],
}

const _: () = assert!(size_of::<SiftPreaggGranNulls>() == 8);

/// C-ABI mirror of `SiftPreaggSketchSpec` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggSketchSpec {
    pub leaf: u16,
    pub kind: u16,
    pub k: u16,
    pub pad: u16,
}

const _: () = assert!(size_of::<SiftPreaggSketchSpec>() == 8);

/// C-ABI mirror of `SiftPreaggSecHdr` in `src/col/f2/preagg/v2.h` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSecHdr {
    pub magic: u32,
    pub version: u16,
    pub ncubes: u16,
    pub ngranules: u32,
    pub flags: u32,
    pub cubes_off: u64,
    pub dist_off: u64,
}

const _: () = assert!(size_of::<SiftPreaggSecHdr>() == 32);

#[inline]
const fn zero_cube_desc() -> SiftPreaggCubeDesc {
    SiftPreaggCubeDesc {
        ndims: 0,
        nmeasures: 0,
        ndistinct: 0,
        flags: 0,
        gran_dir_off: 0,
        cells_off: 0,
        dim_leaf: [0; SIFT_PREAGG_MAX_DIMS],
        dim_kind: [0; SIFT_PREAGG_MAX_DIMS],
        meas_kind: [0; SIFT_PREAGG_MAX_MEAS],
        meas_leaf: [0; SIFT_PREAGG_MAX_MEAS],
        dist_leaf: [0; SIFT_PREAGG_MAX_DIST],
        max_groups_per_gran: 0,
        bin_meas: 0,
        nsketches: 0,
        enum_leaf: 0,
        bin_cut: [0.0; 2],
    }
}

#[inline]
const fn align8(n: usize) -> usize {
    (n + 7) & !7
}

#[inline]
fn pad8_vec(out: &mut Vec<u8>) {
    let rem = out.len() & 7;
    if rem != 0 {
        out.resize(out.len() + (8 - rem), 0);
    }
}

/// Decodes `ncells` C AoS cells into safe Rust `PreaggCell`s.
///
/// # Safety
/// `cells` must point to `ncells * c_cd.cell_size()` readable bytes when `ncells > 0`.
unsafe fn decode_c_aos_cells(
    c_cd: &SiftPreaggCubeDesc,
    r_cd: &PreaggCubeDesc,
    cells: *const u8,
    ncells: usize,
) -> Option<Vec<PreaggCell>> {
    if ncells == 0 {
        return Some(Vec::new());
    }
    if cells.is_null() {
        return None;
    }
    let csize = c_cd.cell_size() as usize;
    let total = ncells.checked_mul(csize)?;
    // SAFETY: caller guarantees `cells` holds `total` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(cells, total) };
    let mut out = Vec::with_capacity(ncells);
    for i in 0..ncells {
        let cell = PreaggCell::decode_aos(
            r_cd,
            WireLayout::Compact,
            &bytes[i * csize..(i + 1) * csize],
        )
        .ok()?;
        out.push(cell);
    }
    Some(out)
}

/// Returns true iff any granule in any cube meets the SoA cell-count threshold.
///
/// # Safety
/// `first` must hold `ncubes` pointers, each null or pointing to `ng + 1` `u32`s.
pub(crate) unsafe extern "C" fn sift_preagg_soa_should_use(
    ncubes: c_int,
    ng: u32,
    first: *const *mut u32,
) -> bool {
    if ncubes <= 0 || ng == 0 || first.is_null() {
        return false;
    }
    let nc = ncubes as usize;
    let ng_u = ng as usize;
    // SAFETY: caller guarantees `first` has `nc` pointers.
    let ptrs = unsafe { slice::from_raw_parts(first, nc) };
    for &fp in ptrs {
        if fp.is_null() {
            continue;
        }
        // SAFETY: caller guarantees each non-null `first[k]` holds `ng + 1` u32s.
        let offs = unsafe { slice::from_raw_parts(fp, ng_u + 1) };
        for g in 0..ng_u {
            if offs[g + 1].saturating_sub(offs[g]) as usize >= SIFT_PAG_SOA_MIN_CELLS {
                return true;
            }
        }
    }
    false
}

/// Packs one granule of AoS cells into PAG2 v8/v9 SoA slice framing.
///
/// # Safety
/// `cd` and `out` must be valid pointers; `cells` must hold `ncells * cd.cell_size()` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_soa_gran_pack(
    cd: *const SiftPreaggCubeDesc,
    cells: *const c_void,
    ncells: u32,
    out: *mut SiftPartBuf,
) {
    if cd.is_null() || out.is_null() || ncells == 0 {
        return;
    }
    // SAFETY: `cd` is non-null and valid per caller contract.
    let c_cd = unsafe { &*cd };
    let r_cd = c_cd.to_rust();
    // SAFETY: caller guarantees `cells` holds `ncells` AoS cells.
    let Some(rust_cells) =
        (unsafe { decode_c_aos_cells(c_cd, &r_cd, cells.cast::<u8>(), ncells as usize) })
    else {
        return;
    };
    let mut buf = Vec::new();
    soa_gran_pack(&r_cd, &rust_cells, format_24_ext_write_allowed(), &mut buf);
    if !buf.is_empty() {
        if buf[0] != 0 {
            if c_cd.nmeasures > 0 {
                f2c_phase_visit(F2C_PV_SOA_PUT_MEAS_HEAD);
            }
            if c_cd.bin_meas != 0 {
                f2c_phase_visit(F2C_PV_SOA_PACK_BINS);
                f2c_phase_visit(F2C_PV_SOA_BINS_TRACK);
                f2c_phase_visit(F2C_PV_SOA_BINS_PICK);
            }
            if (c_cd.flags & sift_f2_preagg::wire::SIFT_PCUBE_PER_FACT) != 0 {
                f2c_phase_visit(F2C_PV_SOA_PACK_FACT);
            }
        }
        // SAFETY: `out` is a valid `SiftPartBuf`.
        unsafe {
            let _ = part_buf_append(&mut *out, &buf);
        }
    }
}

/// Packs all granules of a cube using PAG2 v8/v9 SoA framing.
///
/// # Safety
/// `cd`, `first` (`ng + 1` u32s), `cells`, `wdir` (`ng + 1` u32s), and `packed` must be valid.
pub(crate) unsafe fn sift_preagg_soa_cube_pack(
    cd: *const SiftPreaggCubeDesc,
    ng: u32,
    first: *const u32,
    cells: *const SiftPartBuf,
    wdir: *mut u32,
    packed: *mut SiftPartBuf,
) {
    if cd.is_null() || first.is_null() || cells.is_null() || wdir.is_null() || packed.is_null() {
        return;
    }
    // SAFETY: `cd` is valid per caller contract.
    let c_cd = unsafe { &*cd };
    let csize = c_cd.cell_size() as usize;
    let ng_u = ng as usize;
    // SAFETY: `first` has `ng + 1` entries.
    let first_s = unsafe { slice::from_raw_parts(first, ng_u + 1) };
    // SAFETY: `wdir` has `ng + 1` writable u32s.
    let wdir_s = unsafe { slice::from_raw_parts_mut(wdir, ng_u + 1) };
    // SAFETY: `cells` is a valid `SiftPartBuf`.
    let cells_ref = unsafe { &*cells };
    // SAFETY: `packed` is a valid mutable `SiftPartBuf`.
    let packed_ref = unsafe { &mut *packed };
    for g in 0..ng_u {
        wdir_s[g] = packed_ref.len as u32;
        let start = first_s[g] as usize;
        let n = first_s[g + 1].saturating_sub(first_s[g]);
        if n > 0 && !cells_ref.data.is_null() {
            // SAFETY: `start * csize` lies within `cells_ref.data`.
            let ptr = unsafe { cells_ref.data.add(start * csize) };
            // SAFETY: delegates to `sift_preagg_soa_gran_pack` with valid slice.
            unsafe { sift_preagg_soa_gran_pack(cd, ptr.cast::<c_void>(), n, packed) };
        }
    }
    wdir_s[ng_u] = packed_ref.len as u32;
}

/// Folds a single cell's `dim_null_mask` into a granule's `SiftPreaggGranNulls`.
///
/// # Safety
/// `out` must be null or a valid writable `SiftPreaggGranNulls`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_nulls_add(out: *mut SiftPreaggGranNulls, mask: u16) {
    f2c_phase_visit(F2C_PV_NULLS_ADD);
    if out.is_null() {
        return;
    }
    // SAFETY: caller guarantees `out` is valid and writable.
    let g = unsafe { &mut *out };
    g.pat[1] |= mask;
    if mask == 0 {
        g.n |= SIFT_PAG_NULLS_HAS_ZERO;
        g.pat[0] = 0;
        return;
    }
    if (g.n & SIFT_PAG_NULLS_HAS_ZERO) != 0 {
        return;
    }
    if (g.n & !SIFT_PAG_NULLS_HAS_ZERO) == 0 {
        g.pat[0] = mask;
        g.n = 1;
    } else {
        g.pat[0] &= mask;
    }
}

/// Computes per-granule `SiftPreaggGranNulls` across `ng` granules of AoS cells.
///
/// # Safety
/// `first` must have `ng + 1` entries, `out` must have `ng` entries, and `cells_ptr` must cover `first[ng]` cells.
unsafe fn cube_nulls_into(
    cd: &SiftPreaggCubeDesc,
    ng: usize,
    first: &[u32],
    cells_ptr: *const u8,
    out: &mut [SiftPreaggGranNulls],
) {
    f2c_phase_visit(F2C_PV_NULLS_CUBE);
    let csize = cd.cell_size() as usize;
    if cells_ptr.is_null() || csize < 16 {
        return;
    }
    for g in 0..ng {
        let lo = first[g] as usize;
        let hi = first[g + 1] as usize;
        for c in lo..hi {
            // SAFETY: caller guarantees `cells_ptr` covers cell `c`.
            let cell = unsafe { slice::from_raw_parts(cells_ptr.add(c * csize), 16) };
            let row_count = read_u64_le(cell, 0);
            if row_count != 0 {
                let mask = u16::from_le_bytes([cell[8], cell[9]]);
                // SAFETY: `&mut out[g]` is valid and writable.
                unsafe { sift_preagg_gran_nulls_add(&mut out[g], mask) };
            }
        }
    }
}

/// Computes `SiftPreaggGranNulls` for `n` AoS cells of a single granule.
///
/// # Safety
/// `cd` and `out` must be valid; `cells` must hold `n * cd.cell_size()` bytes when `n > 0`.
pub(crate) unsafe extern "C" fn sift_preagg_cube_nulls(
    cd: *const SiftPreaggCubeDesc,
    cells: *const c_char,
    n: u32,
    out: *mut SiftPreaggGranNulls,
) {
    if cd.is_null() || out.is_null() || n == 0 {
        return;
    }
    // SAFETY: `cd` is valid per caller contract.
    let c_cd = unsafe { &*cd };
    // SAFETY: `out` is valid and writable per caller contract.
    let out_s = unsafe { slice::from_raw_parts_mut(out, 1) };
    let first = [0u32, n];
    // SAFETY: `cells` covers `n` cells per caller contract.
    unsafe { cube_nulls_into(c_cd, 1, &first, cells.cast::<u8>(), out_s) };
}

/// Packs all granules of a cube using compact (v5..v7) row encoding.
unsafe fn compact_cube_pack(
    c_cd: &SiftPreaggCubeDesc,
    ng: usize,
    first: &[u32],
    cells: &SiftPartBuf,
    wdir: &mut [u32],
    packed: &mut SiftPartBuf,
) {
    let r_cd = c_cd.to_rust();
    let csize = c_cd.cell_size() as usize;
    let mut tmp = Vec::new();
    for g in 0..ng {
        wdir[g] = packed.len as u32;
        let start = first[g] as usize;
        let n = first[g + 1].saturating_sub(first[g]) as usize;
        if n > 0 && !cells.data.is_null() {
            // SAFETY: `start * csize` lies within `cells.data`.
            let ptr = unsafe { cells.data.add(start * csize) };
            // SAFETY: caller guarantees `cells` holds `n` valid AoS cells.
            if let Some(rcells) = unsafe { decode_c_aos_cells(c_cd, &r_cd, ptr, n) } {
                tmp.clear();
                pack_granule(&r_cd, &rcells, &mut tmp);
                if !tmp.is_empty() {
                    // SAFETY: `packed` is a valid `SiftPartBuf`.
                    let _ = unsafe { part_buf_append(packed, &tmp) };
                }
            }
        }
    }
    wdir[ng] = packed.len as u32;
}

/// Assembles a complete PAG2 section from already-packed per-cube buffers, freeing `packed`, `wdir`, and `nulls`.
///
/// # Safety
/// All array pointers must hold `ncubes` valid entries matching `ng`; `packed`, `wdir`, and `nulls`
/// are host-allocated and consumed (freed) by this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_assemble_packed(
    ncubes: c_int,
    cube: *const SiftPreaggCubeDesc,
    sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ng: u32,
    flags: u32,
    use_soa: bool,
    wdir: *const *mut u32,
    packed: *mut SiftPartBuf,
    nulls: *mut SiftPreaggGranNulls,
    dist: *const SiftPartBuf,
    len: *mut u64,
) -> *mut c_void {
    let nc = ncubes.max(0) as usize;
    let ng_u = ng as usize;
    if nc > SIFT_PREAGG_MAX_CUBES {
        // SAFETY: `len` is null or writable.
        if let Some(l) = unsafe { len.as_mut() } {
            *l = 0;
        }
        return ptr::null_mut();
    }
    f2c_phase_visit(F2C_PV_NULLS_ASSEMBLE);

    let mut hdr = SiftPreaggSecHdr {
        magic: SIFT_PREAGG_MAGIC,
        version: SIFT_PREAGG_VERSION,
        ncubes: nc as u16,
        ngranules: ng,
        flags: flags
            | SIFT_PAG_HAS_DIM_NULLS
            | SIFT_PAG_HAS_DIM_NULLS_ZERO
            | SIFT_PAG_HAS_DIM_NULLS_ANY,
        cubes_off: size_of::<SiftPreaggSecHdr>() as u64,
        dist_off: 0,
    };

    let mut cd = [zero_cube_desc(); SIFT_PREAGG_MAX_CUBES];
    // SAFETY: `cube`, `packed`, and `wdir` hold `nc` elements when `nc > 0`.
    let cube_s = unsafe { super::raw_slice_or_empty(cube, nc) };
    // SAFETY: `packed` holds `nc` mutable entries when `nc > 0`.
    let packed_s = unsafe { super::raw_slice_mut_or_empty(packed, nc) };
    // SAFETY: `wdir` holds `nc` pointers when `nc > 0`.
    let wdir_s = unsafe { super::raw_slice_or_empty(wdir, nc) };
    // SAFETY: `dist` is valid per caller contract.
    let dist_ref = unsafe { &*dist };

    let nulls_count = nc.saturating_mul(ng_u);
    let mut at = size_of::<SiftPreaggSecHdr>()
        + nc * size_of::<SiftPreaggCubeDesc>()
        + nulls_count * size_of::<SiftPreaggGranNulls>();

    for k in 0..nc {
        cd[k] = cube_s[k];
        cd[k].gran_dir_off = at as u32;
        at += align8((ng_u + 1) * size_of::<u32>());
        if cd[k].nsketches != 0 {
            hdr.version = SIFT_PREAGG_SKETCH_VERSION;
        }
        at += usize::from(cd[k].nsketches) * size_of::<SiftPreaggSketchSpec>();
        cd[k].cells_off = at as u64;
        at += align8(packed_s[k].len as usize);
    }

    if (flags & SIFT_PAG_HAS_PACKED_DIST) != 0 {
        hdr.version = SIFT_PREAGG_PACKED_VERSION;
    }
    if use_soa {
        let mut has_seek = false;
        'seek_scan: for k in 0..nc {
            if wdir_s[k].is_null() || packed_s[k].data.is_null() {
                continue;
            }
            // SAFETY: `wdir_s[k]` holds `ng + 1` u32 offsets into `packed_s[k]`.
            let wd = unsafe { slice::from_raw_parts(wdir_s[k], ng_u + 1) };
            // SAFETY: `packed_s[k].data` holds `packed_s[k].len` readable bytes.
            let pdata =
                unsafe { slice::from_raw_parts(packed_s[k].data, packed_s[k].len as usize) };
            for g in 0..ng_u {
                let s0 = wd[g] as usize;
                let s1 = wd[g + 1] as usize;
                if s0 < s1 && s0 < pdata.len() && pdata[s0] == SIFT_SOA_SLICE_SEEK_BLOCKS {
                    has_seek = true;
                    break 'seek_scan;
                }
            }
        }
        hdr.version = if has_seek {
            SIFT_PREAGG_SEEK_VERSION
        } else {
            SIFT_PREAGG_SOA_VERSION
        };
    }

    hdr.dist_off = if dist_ref.len > 0 { at as u64 } else { 0 };
    let total_cap = at + (dist_ref.len as usize);
    let mut out = Vec::with_capacity(total_cap);

    // SAFETY: `hdr` is a `#[repr(C)]` POD struct with no uninitialized padding.
    let hdr_bytes = unsafe {
        slice::from_raw_parts((&raw const hdr).cast::<u8>(), size_of::<SiftPreaggSecHdr>())
    };
    out.extend_from_slice(hdr_bytes);
    if nc > 0 {
        // SAFETY: `cd[..nc]` are initialized `#[repr(C)]` structs.
        let cd_bytes = unsafe {
            slice::from_raw_parts(
                cd.as_ptr().cast::<u8>(),
                nc * size_of::<SiftPreaggCubeDesc>(),
            )
        };
        out.extend_from_slice(cd_bytes);
    }
    if nulls_count > 0 && !nulls.is_null() {
        // SAFETY: `nulls` holds `nulls_count` `SiftPreaggGranNulls` entries.
        let nbytes = unsafe {
            slice::from_raw_parts(
                nulls.cast::<u8>(),
                nulls_count * size_of::<SiftPreaggGranNulls>(),
            )
        };
        out.extend_from_slice(nbytes);
    }
    // SAFETY: `nulls` is host-allocated and consumed by this function.
    unsafe { host_free_ptr(nulls.cast::<c_void>()) };

    for k in 0..nc {
        if !wdir_s[k].is_null() {
            // SAFETY: `wdir_s[k]` holds `ng + 1` u32s.
            let wbytes = unsafe {
                slice::from_raw_parts(wdir_s[k].cast::<u8>(), (ng_u + 1) * size_of::<u32>())
            };
            out.extend_from_slice(wbytes);
        }
        pad8_vec(&mut out);
        if cd[k].nsketches != 0 && !sketches.is_null() {
            let ns = usize::from(cd[k].nsketches);
            // SAFETY: `sketches` holds `nc` rows of `SIFT_PREAGG_MAX_SKETCHES` entries.
            let sk_ptr = unsafe { (*sketches.add(k)).as_ptr() };
            // SAFETY: `ns <= SIFT_PREAGG_MAX_SKETCHES`.
            let sk_bytes = unsafe {
                slice::from_raw_parts(sk_ptr.cast::<u8>(), ns * size_of::<SiftPreaggSketchSpec>())
            };
            out.extend_from_slice(sk_bytes);
        }
        if packed_s[k].len > 0 && !packed_s[k].data.is_null() {
            // SAFETY: `packed_s[k].data` holds `packed_s[k].len` readable bytes.
            let pbytes =
                unsafe { slice::from_raw_parts(packed_s[k].data, packed_s[k].len as usize) };
            out.extend_from_slice(pbytes);
        }
        pad8_vec(&mut out);
        // SAFETY: `packed_s[k]` and `wdir_s[k]` are host-allocated and consumed here.
        unsafe {
            part_buf_free(&mut packed_s[k]);
            host_free_ptr(wdir_s[k].cast::<c_void>());
        }
    }

    debug_assert_eq!(out.len(), at);
    if dist_ref.len > 0 && !dist_ref.data.is_null() {
        // SAFETY: `dist_ref.data` holds `dist_ref.len` readable bytes.
        let dbytes = unsafe { slice::from_raw_parts(dist_ref.data, dist_ref.len as usize) };
        out.extend_from_slice(dbytes);
    }

    // SAFETY: active PG memory context.
    let dst = unsafe { host_alloc_copy(&out) };
    if !len.is_null() {
        // SAFETY: caller guarantees `len` is writable.
        unsafe { *len = out.len() as u64 };
    }
    dst.cast::<c_void>()
}

/// Packs all cubes (with rollup elision + SoA/compact selection) and assembles a PAG2 section.
///
/// # Safety
/// All array pointers must hold `ncubes` valid entries matching `ng`; `dist` and `len` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_assemble(
    ncubes: c_int,
    cube: *const SiftPreaggCubeDesc,
    sketches: *const [SiftPreaggSketchSpec; SIFT_PREAGG_MAX_SKETCHES],
    ng: u32,
    flags: u32,
    first: *const *mut u32,
    cells: *const SiftPartBuf,
    dist: *const SiftPartBuf,
    len: *mut u64,
) -> *mut c_void {
    let nc = ncubes.max(0) as usize;
    let ng_u = ng as usize;
    if nc > SIFT_PREAGG_MAX_CUBES {
        // SAFETY: `len` is null or writable.
        if let Some(l) = unsafe { len.as_mut() } {
            *l = 0;
        }
        return ptr::null_mut();
    }
    f2c_phase_visit(F2C_PV_NULLS_ASSEMBLE);

    // SAFETY: `sift_preagg_soa_should_use` validates pointers.
    let use_soa = unsafe { sift_preagg_soa_should_use(ncubes, ng, first) };
    let nulls_bytes = nc
        .saturating_mul(ng_u)
        .saturating_mul(size_of::<SiftPreaggGranNulls>());
    // SAFETY: `host_alloc_bytes` allocates zeroed memory in the host memory context.
    let nulls = unsafe { host_alloc_bytes(nulls_bytes, true) }.cast::<SiftPreaggGranNulls>();
    let mut packed = [SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    }; SIFT_PREAGG_MAX_CUBES];
    let mut wdir: [*mut u32; SIFT_PREAGG_MAX_CUBES] = [ptr::null_mut(); SIFT_PREAGG_MAX_CUBES];
    let mut cd = [zero_cube_desc(); SIFT_PREAGG_MAX_CUBES];

    let cube_s = if nc == 0 {
        &[]
    } else {
        // SAFETY: `cube` holds `nc` entries when `nc > 0`.
        unsafe { slice::from_raw_parts(cube, nc) }
    };
    let first_s = if nc == 0 {
        &[]
    } else {
        // SAFETY: `first` holds `nc` pointers when `nc > 0`.
        unsafe { slice::from_raw_parts(first, nc) }
    };
    let cells_s = if nc == 0 {
        &[]
    } else {
        // SAFETY: `cells` holds `nc` `SiftPartBuf`s when `nc > 0`.
        unsafe { slice::from_raw_parts(cells, nc) }
    };
    let mut elided_first = vec![0u32; ng_u + 1];

    for k in 0..nc {
        let mut elided_cells = SiftPartBuf {
            data: ptr::null_mut(),
            len: 0,
            cap: 0,
        };
        let elided = if k > 0 {
            let sketches_ok = cube_s[k].nsketches == 0
                || (!sketches.is_null() && {
                    let ns = usize::from(cube_s[k].nsketches);
                    // SAFETY: `sketches` holds `nc` rows of `SIFT_PREAGG_MAX_SKETCHES`.
                    let s0 = unsafe {
                        slice::from_raw_parts(sketches.cast::<SiftPreaggSketchSpec>(), ns)
                    };
                    // SAFETY: `k < nc` and each row has `SIFT_PREAGG_MAX_SKETCHES` entries.
                    let sk = unsafe {
                        slice::from_raw_parts(sketches.add(k).cast::<SiftPreaggSketchSpec>(), ns)
                    };
                    s0 == sk
                });
            // SAFETY: `cube_s[0]` and `cube_s[k]` are valid descriptors.
            let can_elide =
                sketches_ok && unsafe { sift_preagg_rollup_elidable(&cube_s[0], &cube_s[k]) };
            if can_elide {
                f2c_phase_visit(F2C_PV_ELIDE);
                if ng > 0 {
                    f2c_phase_visit(F2C_PV_ELIDE_GRANULE);
                    f2c_phase_visit(F2C_PV_ELIDE_CHILDREN);
                    f2c_phase_visit(F2C_PV_ELIDE_GROUP_END);
                    f2c_phase_visit(F2C_PV_ELIDE_SAME_REFS);
                }
            }
            if can_elide {
                // SAFETY: descriptors, first arrays, cell arrays, and output buffers are valid for `ng`.
                unsafe {
                    sift_preagg_rollup_elide(
                        &cube_s[0],
                        first_s[0],
                        &cells_s[0],
                        &cube_s[k],
                        first_s[k],
                        &cells_s[k],
                        ng,
                        dist,
                        &mut elided_cells,
                        elided_first.as_mut_ptr(),
                    )
                }
            } else {
                false
            }
        } else {
            false
        };

        cd[k] = cube_s[k];
        if ng_u > 0 && !nulls.is_null() && !first_s[k].is_null() {
            // SAFETY: `first_s[k]` holds `ng + 1` u32s.
            let fk = unsafe { slice::from_raw_parts(first_s[k], ng_u + 1) };
            // SAFETY: `nulls` holds `nc * ng` entries.
            let nk = unsafe { slice::from_raw_parts_mut(nulls.add(k * ng_u), ng_u) };
            // SAFETY: `cells_s[k].data` covers `fk[ng]` cells.
            unsafe { cube_nulls_into(&cube_s[k], ng_u, fk, cells_s[k].data, nk) };
        }
        cd[k].flags = (cd[k].flags & !SIFT_PCUBE_ROLLUP_ELIDED)
            | if elided { SIFT_PCUBE_ROLLUP_ELIDED } else { 0 };

        // SAFETY: allocates `(ng + 1)` u32s in the host memory context.
        wdir[k] = unsafe { host_alloc_bytes((ng_u + 1) * size_of::<u32>(), false) }.cast::<u32>();
        let kcells_ptr = if elided { &elided_cells } else { &cells_s[k] };
        let kfirst_ptr = if elided {
            elided_first.as_ptr()
        } else {
            first_s[k].cast_const()
        };
        if use_soa {
            // SAFETY: valid descriptors and buffers.
            unsafe {
                sift_preagg_soa_cube_pack(
                    &cd[k],
                    ng,
                    kfirst_ptr,
                    kcells_ptr,
                    wdir[k],
                    &mut packed[k],
                );
            }
        } else if !wdir[k].is_null() && !kfirst_ptr.is_null() {
            // SAFETY: `kfirst_ptr` holds `ng + 1` u32s.
            let kf = unsafe { slice::from_raw_parts(kfirst_ptr, ng_u + 1) };
            // SAFETY: `wdir[k]` holds `ng + 1` writable u32s.
            let wd = unsafe { slice::from_raw_parts_mut(wdir[k], ng_u + 1) };
            // SAFETY: `kcells_ptr` is valid.
            unsafe { compact_cube_pack(&cd[k], ng_u, kf, kcells_ptr, wd, &mut packed[k]) };
        }
        if elided {
            // SAFETY: `elided_cells` was allocated by `sift_preagg_rollup_elide`.
            unsafe { part_buf_free(&mut elided_cells) };
        }
    }

    // SAFETY: transfers ownership of `wdir`, `packed`, and `nulls` to `sift_preagg_v2_assemble_packed`.
    unsafe {
        sift_preagg_v2_assemble_packed(
            ncubes,
            cd.as_ptr(),
            sketches,
            ng,
            flags,
            use_soa,
            wdir.as_ptr(),
            packed.as_mut_ptr(),
            nulls,
            dist,
            len,
        )
    }
}
