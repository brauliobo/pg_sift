//! Live C-ABI FFI exports backed by `sift-f2-preagg`, replacing:
//! - `src/col/f2/preagg/v2_soa.c`
//! - `src/col/f2/preagg/v2_soa_fact.c` (unpack path)

use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_f2_preagg::soa_pack::{
    SIFT_SOA_SLICE_BLOCKS, SIFT_SOA_SLICE_ROW, SIFT_SOA_SLICE_SEEK_BLOCKS,
};
use sift_f2_preagg::soa_read::{
    PreaggSoaGran, soa_gran_lead_keys, soa_gran_unpack_projected_into,
    soa_gran_unpack_projected_into_soa,
};

thread_local! {
    static SOA_SCRATCH: RefCell<PreaggSoaGran> = RefCell::new(PreaggSoaGran::default());
}
use sift_f2_preagg::wire::{SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, Span};

use crate::f2_derived_compact_ffi::preagg_types::{
    SiftPreaggCubeDesc, SiftPreaggMeasure, SiftPreaggReadSpec, read_spec_to_rust,
};
use crate::f2_derived_compact_ffi::{
    SiftPartBuf, host_alloc_bytes, host_free_ptr, part_buf_reserve,
};

#[cfg(feature = "testing")]
use super::{
    F2C_PV_SOA_GET_MEAS_HEAD, F2C_PV_SOA_UNPACK_BINS, F2C_PV_SOA_UNPACK_FACT, f2c_phase_visit,
};
#[cfg(feature = "testing")]
use super::{sift_preagg_read_stats, sift_preagg_refresh_stats};

/// C-ABI mirror of `SiftPreaggSoaGran` in `src/col/f2/preagg/v2_soa.h` (432 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggSoaGran {
    pub ncells: u32,
    pub row_count: *mut u64,
    pub dim_null_mask: *mut u16,
    pub grp_flags: *mut u8,
    pub dim_mask: u16,
    pub dim_i64: [*mut i64; SIFT_PREAGG_MAX_DIMS],
    pub dim_u32: [*mut u32; SIFT_PREAGG_MAX_DIMS],
    pub meas_mask: u16,
    pub meas: [*mut SiftPreaggMeasure; SIFT_PREAGG_MAX_MEAS],
}

const _: () = assert!(size_of::<SiftPreaggSoaGran>() == 432);
const _: () = assert!(offset_of!(SiftPreaggSoaGran, row_count) == 8);
const _: () = assert!(offset_of!(SiftPreaggSoaGran, dim_i64) == 40);
const _: () = assert!(offset_of!(SiftPreaggSoaGran, dim_u32) == 168);
const _: () = assert!(offset_of!(SiftPreaggSoaGran, meas) == 304);

/// Allocates a host buffer for `src` and copies all elements into it.
///
/// # Safety
/// Must be called on a host thread with an active memory context.
pub(crate) unsafe fn host_alloc_copy<T: Copy>(src: &[T]) -> *mut T {
    if src.is_empty() {
        return ptr::null_mut();
    }
    let bytes = src.len().saturating_mul(size_of::<T>());
    // SAFETY: `host_alloc_bytes` allocates in the host memory context without longjmp.
    let dst = unsafe { host_alloc_bytes(bytes, false) };
    if dst.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `dst` has `bytes` writable bytes; `src` has `bytes` readable bytes.
    unsafe { ptr::copy_nonoverlapping(src.as_ptr().cast::<u8>(), dst, bytes) };
    dst.cast::<T>()
}

/// Inspects a PAG2 v8/v9 SoA granule slice header without decoding blocks.
///
/// # Safety
/// `wire` must hold `wlen` readable bytes when `wlen > 0`; non-null output pointers must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_soa_gran_inspect(
    _cd: *const SiftPreaggCubeDesc,
    wire: *const c_void,
    wlen: u64,
    nblocks_out: *mut u32,
    ncells_out: *mut u32,
    soa_bytes_out: *mut u64,
    row_bytes_out: *mut u64,
) -> bool {
    if wlen == 0 {
        return true;
    }
    if wire.is_null() {
        return false;
    }
    let Ok(len) = usize::try_from(wlen) else {
        return false;
    };
    // SAFETY: caller guarantees `wire` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(wire.cast::<u8>(), len) };
    let mut sp = Span::new(bytes);
    let Some(slice_kind) = sp.read_u8() else {
        return false;
    };
    if slice_kind == SIFT_SOA_SLICE_ROW {
        let Some(ncells) = sp.read_varint32() else {
            return false;
        };
        if !nblocks_out.is_null() {
            // SAFETY: caller guarantees `nblocks_out` is writable.
            unsafe { *nblocks_out = (*nblocks_out).wrapping_add(1) };
        }
        if !ncells_out.is_null() {
            // SAFETY: caller guarantees `ncells_out` is writable.
            unsafe { *ncells_out = (*ncells_out).wrapping_add(ncells) };
        }
        if !row_bytes_out.is_null() {
            // SAFETY: caller guarantees `row_bytes_out` is writable.
            unsafe { *row_bytes_out = (*row_bytes_out).wrapping_add(wlen) };
        }
        return true;
    }
    if slice_kind != SIFT_SOA_SLICE_BLOCKS && slice_kind != SIFT_SOA_SLICE_SEEK_BLOCKS {
        return false;
    }
    let (Some(nblocks), Some(ncells)) = (sp.read_varint32(), sp.read_varint32()) else {
        return false;
    };
    if !nblocks_out.is_null() {
        // SAFETY: caller guarantees `nblocks_out` is writable.
        unsafe { *nblocks_out = (*nblocks_out).wrapping_add(nblocks) };
    }
    if !ncells_out.is_null() {
        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = (*ncells_out).wrapping_add(ncells) };
    }
    if !soa_bytes_out.is_null() {
        // SAFETY: caller guarantees `soa_bytes_out` is writable.
        unsafe { *soa_bytes_out = (*soa_bytes_out).wrapping_add(wlen) };
    }
    true
}

unsafe fn parse_wire_slice<'a>(wire: *const c_void, wlen: u64) -> Option<&'a [u8]> {
    if wire.is_null() {
        return None;
    }
    let len = usize::try_from(wlen).ok()?;
    // SAFETY: caller guarantees `wire` holds `len` readable bytes.
    Some(unsafe { slice::from_raw_parts(wire.cast::<u8>(), len) })
}

#[allow(clippy::too_many_arguments)]
unsafe fn finish_empty_or_budget(
    budget_exceeded: bool,
    pruned_all: bool,
    ncells: usize,
    raw_ptr: *mut u8,
    spec: *const SiftPreaggReadSpec,
    cells_out: *mut *mut c_void,
    ncells_out: *mut u32,
    pruned_all_out: *mut bool,
    #[cfg(feature = "testing")] blocks_decoded: u32,
    #[cfg(feature = "testing")] blocks_pruned: u32,
    #[cfg(feature = "testing")] stream_bytes_decoded: u64,
) -> bool {
    if budget_exceeded {
        if !raw_ptr.is_null() {
            // SAFETY: `raw_ptr` was allocated by `host_alloc_bytes`.
            unsafe { host_free_ptr(raw_ptr.cast()) };
        }
        if !cells_out.is_null() {
            // SAFETY: caller guarantees `cells_out` is writable.
            unsafe { *cells_out = ptr::null_mut() };
        }
        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = 0 };
        if !spec.is_null() {
            // SAFETY: `spec` is valid.
            let be = unsafe { (*spec).budget_exceeded };
            if !be.is_null() {
                // SAFETY: caller guarantees `budget_exceeded` is writable.
                unsafe { *be = true };
            }
        }
        return true;
    }

    #[cfg(feature = "testing")]
    record_decode_blocks(blocks_decoded, blocks_pruned, stream_bytes_decoded);

    if pruned_all || ncells == 0 {
        if !raw_ptr.is_null() {
            // SAFETY: `raw_ptr` was allocated by `host_alloc_bytes`.
            unsafe { host_free_ptr(raw_ptr.cast()) };
        }
        if !cells_out.is_null() {
            // SAFETY: caller guarantees `cells_out` is writable.
            unsafe { *cells_out = ptr::null_mut() };
        }
        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = 0 };
        if pruned_all && !pruned_all_out.is_null() {
            // SAFETY: caller guarantees `pruned_all_out` is writable.
            unsafe { *pruned_all_out = true };
        }
        return true;
    }
    false
}

#[cfg(feature = "testing")]
pub(crate) fn record_decode_blocks(decoded: u32, pruned: u32, stream_bytes: u64) {
    // SAFETY: single-threaded PG backend stats struct.
    unsafe {
        sift_preagg_refresh_stats.blocks_read += i64::from(decoded);
        sift_preagg_refresh_stats.blocks_pruned += i64::from(pruned);
        sift_preagg_refresh_stats.stream_bytes_decoded += stream_bytes as i64;
    }
}

#[cfg(feature = "testing")]
pub(crate) fn record_soa_decode_phase(c_cd: &SiftPreaggCubeDesc, slice_kind: u8, ncells: usize) {
    if slice_kind != SIFT_SOA_SLICE_ROW {
        if c_cd.nmeasures > 0 {
            f2c_phase_visit(F2C_PV_SOA_GET_MEAS_HEAD);
        }
        if c_cd.bin_meas != 0 {
            f2c_phase_visit(F2C_PV_SOA_UNPACK_BINS);
        }
        if (c_cd.flags & sift_f2_preagg::wire::SIFT_PCUBE_PER_FACT) != 0 {
            f2c_phase_visit(F2C_PV_SOA_UNPACK_FACT);
        }
        // SAFETY: single-threaded PG backend stats struct.
        unsafe {
            sift_preagg_read_stats.soa_cells_decoded += ncells as u64;
        }
    }
}

/// Counts blocks and distinct leading-dimension key runs across one SoA granule slice.
///
/// # Safety
/// `cd` must be valid; `wire` must hold `wlen` readable bytes when `wlen > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_soa_gran_lead_keys(
    cd: *const SiftPreaggCubeDesc,
    wire: *const c_void,
    wlen: u64,
    nblocks_out: *mut u64,
    lead_keys_out: *mut u64,
) -> bool {
    if cd.is_null() {
        return false;
    }
    if wlen == 0 {
        return true;
    }
    // SAFETY: caller guarantees `wire` holds `wlen` readable bytes.
    let Some(bytes) = (unsafe { parse_wire_slice(wire, wlen) }) else {
        return false;
    };
    // SAFETY: `cd` is valid per caller contract.
    let r_cd = unsafe { (*cd).to_rust() };
    let Ok((nblocks, lead_keys)) = soa_gran_lead_keys(&r_cd, bytes) else {
        return false;
    };
    if !nblocks_out.is_null() {
        // SAFETY: caller guarantees `nblocks_out` is writable.
        unsafe { *nblocks_out = (*nblocks_out).wrapping_add(nblocks) };
    }
    if !lead_keys_out.is_null() {
        // SAFETY: caller guarantees `lead_keys_out` is writable.
        unsafe { *lead_keys_out = (*lead_keys_out).wrapping_add(lead_keys) };
    }
    true
}

/// Unpacks a PAG2 v8/v9 SoA granule slice with optional column projection and block pruning.
///
/// # Safety
/// `cd` and `ncells_out` must be valid; `wire` must hold `wlen` readable bytes when `wlen > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_soa_gran_unpack_projected(
    cd: *const SiftPreaggCubeDesc,
    wire: *const c_void,
    wlen: u64,
    spec: *const SiftPreaggReadSpec,
    cells_out: *mut *mut c_void,
    soa_out: *mut SiftPreaggSoaGran,
    ncells_out: *mut u32,
    pruned_all_out: *mut bool,
) -> bool {
    if cd.is_null() || ncells_out.is_null() {
        return false;
    }
    if !pruned_all_out.is_null() {
        // SAFETY: caller guarantees `pruned_all_out` is writable.
        unsafe { *pruned_all_out = false };
    }
    if !spec.is_null() {
        // SAFETY: `spec` is non-null.
        let be = unsafe { (*spec).budget_exceeded };
        if !be.is_null() {
            // SAFETY: caller guarantees `budget_exceeded` is writable.
            unsafe { *be = false };
        }
    }
    if !soa_out.is_null() {
        // SAFETY: caller guarantees `soa_out` is writable.
        unsafe { ptr::write_bytes(soa_out, 0, 1) };
    }
    if wlen == 0 {
        if !cells_out.is_null() {
            // SAFETY: caller guarantees `cells_out` is writable.
            unsafe { *cells_out = ptr::null_mut() };
        }
        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = 0 };
        return true;
    }
    if wire.is_null() {
        return false;
    }
    let Ok(len) = usize::try_from(wlen) else {
        return false;
    };
    // SAFETY: `cd` is valid per caller contract.
    let c_cd = unsafe { &*cd };
    let r_cd = c_cd.to_rust();
    // SAFETY: caller guarantees `wire` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(wire.cast::<u8>(), len) };
    #[cfg(feature = "testing")]
    let slice_kind = bytes[0];
    let r_spec = if spec.is_null() {
        None
    } else {
        // SAFETY: `spec` is non-null and valid per caller contract.
        let mut rs = unsafe { read_spec_to_rust(&*spec) };
        if soa_out.is_null() {
            rs.soa_only = false;
        }
        Some(rs)
    };
    let want_soa = bytes[0] != SIFT_SOA_SLICE_ROW
        && !soa_out.is_null()
        && r_spec.as_ref().is_some_and(|s| s.soa_only);

    if !want_soa {
        let mut raw_ptr: *mut u8 = ptr::null_mut();
        let Ok(res) =
            soa_gran_unpack_projected_into(&r_cd, bytes, r_spec.as_ref(), |total_bytes| {
                // SAFETY: active PG memory context; allocates once without longjmp.
                let p = unsafe { host_alloc_bytes(total_bytes, false) };
                if p.is_null() {
                    return None;
                }
                raw_ptr = p;
                // SAFETY: `p` holds `total_bytes` uniquely owned writable bytes.
                Some(unsafe { slice::from_raw_parts_mut(p, total_bytes) })
            })
        else {
            if !raw_ptr.is_null() {
                // SAFETY: `raw_ptr` was allocated by `host_alloc_bytes` above.
                unsafe { host_free_ptr(raw_ptr.cast()) };
            }
            return false;
        };

        // SAFETY: updates outputs and frees `raw_ptr` when budget exceeded or empty.
        if unsafe {
            finish_empty_or_budget(
                res.budget_exceeded,
                res.pruned_all,
                res.ncells,
                raw_ptr,
                spec,
                cells_out,
                ncells_out,
                pruned_all_out,
                #[cfg(feature = "testing")]
                res.stats.blocks_decoded,
                #[cfg(feature = "testing")]
                res.stats.blocks_pruned,
                #[cfg(feature = "testing")]
                res.stats.stream_bytes_decoded,
            )
        } {
            return true;
        }

        if !cells_out.is_null() {
            // SAFETY: caller guarantees `cells_out` is writable.
            unsafe { *cells_out = raw_ptr.cast::<c_void>() };
        } else if !raw_ptr.is_null() {
            // SAFETY: `raw_ptr` was allocated by `host_alloc_bytes`.
            unsafe { host_free_ptr(raw_ptr.cast::<c_void>()) };
        }
        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = res.ncells as u32 };
        #[cfg(feature = "testing")]
        record_soa_decode_phase(c_cd, slice_kind, res.ncells);
        return true;
    }

    SOA_SCRATCH.with(|cell| {
        let mut soa = cell.borrow_mut();
        let Ok(res) = soa_gran_unpack_projected_into_soa(&r_cd, bytes, r_spec.as_ref(), &mut soa)
        else {
            return false;
        };
        // SAFETY: updates outputs when budget exceeded or empty.
        if unsafe {
            finish_empty_or_budget(
                res.budget_exceeded,
                res.pruned_all,
                res.ncells,
                ptr::null_mut(),
                spec,
                cells_out,
                ncells_out,
                pruned_all_out,
                #[cfg(feature = "testing")]
                res.stats.blocks_decoded,
                #[cfg(feature = "testing")]
                res.stats.blocks_pruned,
                #[cfg(feature = "testing")]
                res.stats.stream_bytes_decoded,
            )
        } {
            return true;
        }

        // SAFETY: `soa_out` was verified non-null by `want_soa`.
        let out_g = unsafe { &mut *soa_out };
        out_g.ncells = soa.ncells as u32;
        out_g.dim_mask = soa.dim_mask;
        out_g.meas_mask = soa.meas_mask;
        // SAFETY: active PG memory context.
        out_g.row_count = unsafe { host_alloc_copy(&soa.row_count) };
        if let Some(ref nm) = soa.dim_null_mask {
            // SAFETY: active PG memory context.
            out_g.dim_null_mask = unsafe { host_alloc_copy(nm) };
        }
        if let Some(ref gf) = soa.grp_flags {
            // SAFETY: active PG memory context.
            out_g.grp_flags = unsafe { host_alloc_copy(gf) };
        }
        for d in 0..usize::from(c_cd.ndims) {
            if !soa.dim_u32[d].is_empty() {
                // SAFETY: active PG memory context.
                out_g.dim_u32[d] = unsafe { host_alloc_copy(&soa.dim_u32[d]) };
            }
            if !soa.dim_i64[d].is_empty() {
                // SAFETY: active PG memory context.
                out_g.dim_i64[d] = unsafe { host_alloc_copy(&soa.dim_i64[d]) };
            }
        }
        for m in 0..usize::from(c_cd.nmeasures) {
            if !soa.meas[m].is_empty() {
                let n = soa.meas[m].len();
                let total = n.saturating_mul(size_of::<SiftPreaggMeasure>());
                // SAFETY: active PG memory context; allocates `n` `SiftPreaggMeasure` slots directly.
                let dst = unsafe { host_alloc_bytes(total, false) }.cast::<SiftPreaggMeasure>();
                if !dst.is_null() {
                    // SAFETY: `dst` holds `n` writable `SiftPreaggMeasure` slots.
                    let out_slice = unsafe { slice::from_raw_parts_mut(dst, n) };
                    for (slot, &pm) in out_slice.iter_mut().zip(&soa.meas[m]) {
                        *slot = SiftPreaggMeasure::from(pm);
                    }
                }
                out_g.meas[m] = dst;
            }
        }
        if !cells_out.is_null() {
            // SAFETY: caller guarantees `cells_out` is writable.
            unsafe { *cells_out = ptr::null_mut() };
        }

        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = res.ncells as u32 };
        #[cfg(feature = "testing")]
        record_soa_decode_phase(c_cd, slice_kind, res.ncells);
        true
    })
}

/// Unpacks a PAG2 v8/v9 SoA granule slice directly into an AoS `SiftPartBuf`.
///
/// # Safety
/// `cd`, `cells_buf`, and `ncells_out` must be valid; `wire` must hold `wlen` bytes when `wlen > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_soa_gran_unpack_into(
    cd: *const SiftPreaggCubeDesc,
    wire: *const c_void,
    wlen: u64,
    cells_buf: *mut SiftPartBuf,
    ncells_out: *mut u32,
) -> bool {
    if cd.is_null() || cells_buf.is_null() || ncells_out.is_null() {
        return false;
    }
    if wlen == 0 {
        // SAFETY: caller guarantees `ncells_out` is writable.
        unsafe { *ncells_out = 0 };
        return true;
    }
    // SAFETY: caller guarantees `wire` holds `wlen` readable bytes.
    let Some(bytes) = (unsafe { parse_wire_slice(wire, wlen) }) else {
        return false;
    };
    // SAFETY: `cd` is valid per caller contract.
    let r_cd = unsafe { (*cd).to_rust() };
    #[cfg(feature = "testing")]
    let slice_kind = bytes[0];
    let mut written_bytes = 0usize;
    let Ok(res) = soa_gran_unpack_projected_into(&r_cd, bytes, None, |total_bytes| {
        // SAFETY: `cells_buf` is a valid `SiftPartBuf`.
        if !unsafe { part_buf_reserve(&mut *cells_buf, total_bytes as u64) } {
            return None;
        }
        written_bytes = total_bytes;
        // SAFETY: `part_buf_reserve` ensured `len + total_bytes <= cap`.
        let dst = unsafe { (*cells_buf).data.add((*cells_buf).len as usize) };
        // SAFETY: `dst` holds `total_bytes` uniquely owned writable bytes.
        Some(unsafe { slice::from_raw_parts_mut(dst, total_bytes) })
    }) else {
        return false;
    };
    #[cfg(feature = "testing")]
    {
        // SAFETY: single-threaded PG backend stats struct.
        unsafe {
            sift_preagg_refresh_stats.blocks_read += i64::from(res.stats.blocks_decoded);
            sift_preagg_refresh_stats.blocks_pruned += i64::from(res.stats.blocks_pruned);
            sift_preagg_refresh_stats.stream_bytes_decoded += res.stats.stream_bytes_decoded as i64;
            if res.ncells > 0 && slice_kind != SIFT_SOA_SLICE_ROW {
                let c_cd = &*cd;
                if c_cd.nmeasures > 0 {
                    f2c_phase_visit(F2C_PV_SOA_GET_MEAS_HEAD);
                }
                if c_cd.bin_meas != 0 {
                    f2c_phase_visit(F2C_PV_SOA_UNPACK_BINS);
                }
                if (c_cd.flags & sift_f2_preagg::wire::SIFT_PCUBE_PER_FACT) != 0 {
                    f2c_phase_visit(F2C_PV_SOA_UNPACK_FACT);
                }
                sift_preagg_read_stats.soa_cells_decoded += res.ncells as u64;
            }
        }
    }
    if res.ncells > 0 {
        // SAFETY: `cells_buf` is valid and `written_bytes` were decoded into its tail.
        unsafe { (*cells_buf).len += written_bytes as u64 };
    }
    // SAFETY: caller guarantees `ncells_out` is writable.
    unsafe { *ncells_out = res.ncells as u32 };
    true
}
