//! Live C-ABI FFI exports replacing pure helpers in `src/col/f2/preagg/v2_join.c`.

use crate::f2c_preagg_derived_ffi::pdl_pg::preagg_core::sift_f2c_limit_preagg_off_max;
use core::ffi::{c_char, c_int};
use core::mem::size_of;
use core::slice;
use sift_abi::format::SIFT_PCUBE_KIND;

use sift_f2_preagg::wire::{
    SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT, SIFT_PREAGG_MAX_CUBES,
};

use crate::f2_derived_compact_ffi::preagg_types::{SiftPreaggCubeDesc, SiftPreaggGroupHdr};
use crate::f2_derived_compact_ffi::{SiftPartBuf, part_buf_append};

use super::preagg_sketch::SiftPreaggSketchRef;
use super::preagg_soa_pack::{SiftPreaggSecHdr, SiftPreaggSketchSpec};

const SIFT_PAG_AGG_CAP: u64 = 64 << 20;

#[inline]
const fn align8(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
const fn join_sec_within(base: u64, off: u64, len: u64, slen: u64) -> bool {
    base <= slen && off <= slen - base && len <= (slen - base) - off
}

/// Returns true iff two `SiftPreaggCubeDesc` descriptors have identical cube shape & metadata.
///
/// # Safety
/// `a` and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_same_cube(
    a: *const SiftPreaggCubeDesc,
    b: *const SiftPreaggCubeDesc,
) -> bool {
    // SAFETY: `a` and `b` are valid per caller contract.
    let ca = unsafe { &*a };
    // SAFETY: `b` is valid per caller contract.
    let cb = unsafe { &*b };
    let mask =
        SIFT_PCUBE_KIND | SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM | SIFT_PCUBE_ELEM_ENUM_NN;
    ((ca.flags ^ cb.flags) & mask) == 0
        && ((ca.flags & SIFT_PCUBE_ELEM_ENUM) == 0 || ca.enum_leaf == cb.enum_leaf)
        && ca.ndims == cb.ndims
        && ca.nmeasures == cb.nmeasures
        && ca.ndistinct == cb.ndistinct
        && ca.nsketches == cb.nsketches
        && ca.max_groups_per_gran == cb.max_groups_per_gran
        && ca.dim_leaf == cb.dim_leaf
        && ca.dim_kind == cb.dim_kind
        && ca.meas_kind == cb.meas_kind
        && ca.meas_leaf == cb.meas_leaf
        && ca.dist_leaf == cb.dist_leaf
        && ca.bin_meas == cb.bin_meas
        && ca.bin_cut[0].to_bits() == cb.bin_cut[0].to_bits()
        && ca.bin_cut[1].to_bits() == cb.bin_cut[1].to_bits()
}

/// Copies all sketch blobs referenced by `group` from `sec` into `data`, updating offsets in place.
///
/// # Safety
/// `cd`, `group`, `sec` (`len` bytes), and `data` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_copy_sketches(
    cd: *const SiftPreaggCubeDesc,
    group: *mut SiftPreaggGroupHdr,
    sec: *const c_char,
    len: u64,
    data: *mut SiftPartBuf,
) -> bool {
    // SAFETY: `cd`, `sec`, `data` are valid per caller contract.
    let c = unsafe { &*cd };
    if c.nsketches == 0 {
        return true;
    }
    // SAFETY: `sec` holds at least `size_of::<SiftPreaggSecHdr>()` readable bytes.
    let hdr: SiftPreaggSecHdr = unsafe { super::read_pod(sec.cast::<u8>()) };
    let sk_off = (c.cell_size() as usize)
        - (c.cell_ndist() as usize + usize::from(c.nsketches)) * size_of::<SiftPreaggSketchRef>();
    // SAFETY: `sk_off` lies inside the AoS cell at `group`.
    let sk_ptr = unsafe { group.cast::<u8>().add(sk_off).cast::<SiftPreaggSketchRef>() };
    // SAFETY: `data` is valid and writable.
    let out = unsafe { &mut *data };
    for s in 0..usize::from(c.nsketches) {
        // SAFETY: `s < c.nsketches`.
        let r = unsafe { &mut *sk_ptr.add(s) };
        if r.len == 0 {
            continue;
        }
        let off = u64::from(r.off);
        let rlen = u64::from(r.len);
        if hdr.dist_off == 0 || !join_sec_within(hdr.dist_off, off, rlen, len) {
            return false;
        }
        r.off = out.len as u32;
        // SAFETY: `hdr.dist_off + off + rlen <= len` within `sec`.
        let bytes = unsafe {
            slice::from_raw_parts(
                sec.cast::<u8>().add((hdr.dist_off + off) as usize),
                r.len as usize,
            )
        };
        // SAFETY: `out` is valid.
        let _ = unsafe { part_buf_append(out, bytes) };
    }
    true
}

/// Checks whether a PAG2 section with per-cube `cell_bytes` and `dist_len` fits section limits.
///
/// # Safety
/// `cube` and `cell_bytes` must hold `ncubes` entries when `ncubes > 0`.
pub(crate) unsafe fn sift_preagg_v2_bytes_fit(
    ncubes: c_int,
    cube: *const SiftPreaggCubeDesc,
    ng: u32,
    cell_bytes: *const u64,
    dist_len: u64,
    ncells: u64,
) -> bool {
    let nc = ncubes.max(0) as usize;
    // SAFETY: pure C getter reading GUC limit.
    let off_max = unsafe { sift_f2c_limit_preagg_off_max() };
    let dir_bytes = align8((u64::from(ng) + 1) * 4);
    let mut dir_off = (size_of::<SiftPreaggSecHdr>() as u64)
        + (nc as u64) * (size_of::<SiftPreaggCubeDesc>() as u64);
    let cube_s = if nc == 0 {
        &[]
    } else {
        // SAFETY: `cube` holds `nc` entries.
        unsafe { slice::from_raw_parts(cube, nc) }
    };
    let cb_s = if nc == 0 {
        &[]
    } else {
        // SAFETY: `cell_bytes` holds `nc` entries.
        unsafe { slice::from_raw_parts(cell_bytes, nc) }
    };
    for j in 0..nc.saturating_sub(1) {
        dir_off += dir_bytes
            + u64::from(cube_s[j].nsketches) * (size_of::<SiftPreaggSketchSpec>() as u64)
            + cb_s[j];
    }
    let last_cube = if nc > 0 {
        dir_bytes
            + u64::from(cube_s[nc - 1].nsketches) * (size_of::<SiftPreaggSketchSpec>() as u64)
            + cb_s[nc - 1]
    } else {
        0
    };
    let total = dir_off + last_cube + dist_len;
    ncells <= u64::from(u32::MAX)
        && dist_len <= off_max
        && dir_off <= off_max
        && total <= u64::from(u32::MAX)
        && total <= SIFT_PAG_AGG_CAP
}

/// Checks whether a PAG2 section built from `SiftPartBuf` cell arrays fits section limits.
///
/// # Safety
/// `cube` and `cells` must hold `ncubes` entries; `dist` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_v2_cells_fit(
    ncubes: c_int,
    cube: *const SiftPreaggCubeDesc,
    ng: u32,
    cells: *const SiftPartBuf,
    dist: *const SiftPartBuf,
    ncells: u64,
) -> bool {
    let nc = (ncubes.max(0) as usize).min(SIFT_PREAGG_MAX_CUBES);
    let mut bytes = [0u64; SIFT_PREAGG_MAX_CUBES];
    if nc > 0 && !cells.is_null() {
        // SAFETY: `cells` holds `nc` entries.
        let cs = unsafe { slice::from_raw_parts(cells, nc) };
        for (dst, src) in bytes.iter_mut().zip(cs.iter()) {
            *dst = src.len;
        }
    }
    // SAFETY: `dist` is valid.
    let dlen = unsafe { (*dist).len };
    // SAFETY: delegates to `sift_preagg_v2_bytes_fit`.
    unsafe { sift_preagg_v2_bytes_fit(ncubes, cube, ng, bytes.as_ptr(), dlen, ncells) }
}
