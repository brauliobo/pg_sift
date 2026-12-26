//! Cell spans and decoding of one granule of a preaggregate cube.

use super::{PREAGG_SPAN_BYTES, SIZEOF_SOA_GRAN, sift_r3_chunk_ctx};
use crate::c_host::sift_host_free;
use crate::f2_store::common::pg_alloc_cur;
use crate::f2_store::common::pg_alloc_in;
use crate::f2_store::preagg::types::{SiftPreaggCubeDesc, SiftPreaggReadSpec, read_spec_to_rust};
use crate::f2_store::preagg::v2_wire::{
    CPreaggGran, CPreaggPart, CPreaggRead, CPreaggSpan, SIFT_PAG_WIRE_LEGACY_V2, SIFT_PAG_WIRE_SOA,
    align8, layout_wire_cell_size,
};
use crate::f2c_preagg_derived_ffi::preagg_soa_read::sift_preagg_soa_gran_unpack_projected;
#[cfg(feature = "testing")]
use crate::f2c_preagg_derived_ffi::preagg_soa_read::{
    record_decode_blocks, record_soa_decode_phase,
};
#[cfg(feature = "testing")]
use crate::f2c_preagg_derived_ffi::sift_preagg_read_stats;
use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use sift_f2_preagg::soa_pack::SIFT_SOA_SLICE_ROW;
use sift_f2_preagg::soa_read::soa_gran_unpack_projected_into;
use sift_f2_preagg::wire::cube::compact_gran_unpack_into;
use sift_host::SiftError;

pub(super) fn span_unref(span: *mut CPreaggSpan) {
    if span.is_null() {
        return;
    }
    // SAFETY: `span` is a valid `CPreaggSpan` allocated in PG memory context.
    unsafe {
        (*span).refs -= 1;
        if (*span).refs == 0 {
            if !(*span).owned.is_null() {
                sift_host_free((*span).owned);
            }
            sift_host_free(span.cast());
        }
    }
}

pub(super) fn borrow_cell_span(
    r: &mut CPreaggRead,
    read_cx: *mut c_void,
    mlen: usize,
    span_out: &mut *mut CPreaggSpan,
) -> Result<*mut u8, SiftError> {
    let aligned = align8(mlen as u64) as usize;
    // SAFETY: `r.cell_span` is null or valid `CPreaggSpan`.
    if !r.cell_span.is_null() && unsafe { (*r.cell_span).refs } == 1 {
        r.cell_used = 0;
    }
    // SAFETY: `r.cell_span` is null or valid `CPreaggSpan`.
    let need_new =
        unsafe { r.cell_span.is_null() || r.cell_used + (aligned as u64) > (*r.cell_span).cap };
    if need_new {
        let cap = (PREAGG_SPAN_BYTES as usize).max(aligned);
        span_unref(r.cell_span);
        let raw =
            pg_alloc_in(read_cx, size_of::<CPreaggSpan>() + cap, false)?.cast::<CPreaggSpan>();
        // SAFETY: `raw` is newly allocated writable `CPreaggSpan`.
        unsafe {
            raw.write(CPreaggSpan {
                refs: 1,
                _pad: 0,
                cap: cap as u64,
                owned: ptr::null_mut(),
            });
        }
        r.cell_span = raw;
        r.cell_used = 0;
    }
    // SAFETY: `r.cell_span` has `cap >= r.cell_used + aligned`.
    let dst = unsafe {
        r.cell_span
            .cast::<u8>()
            .add(size_of::<CPreaggSpan>() + r.cell_used as usize)
    };
    r.cell_used += aligned as u64;
    *span_out = r.cell_span;
    Ok(dst)
}

fn unpack_v2_cells(cd: &SiftPreaggCubeDesc, src: &[u8], dst: &mut [u8], ncells: u32) {
    let csize = cd.cell_size() as usize;
    let wsize = layout_wire_cell_size(cd, SIFT_PAG_WIRE_LEGACY_V2) as usize;
    for i in 0..(ncells as usize) {
        let s = &src[i * wsize..(i + 1) * wsize];
        let d = &mut dst[i * csize..(i + 1) * csize];
        d[..144].fill(0);
        d[..48].copy_from_slice(&s[..48]);
        if csize > 144 {
            d[144..csize].copy_from_slice(&s[48..wsize]);
        }
    }
}

/// `bytes` writable bytes for the cells of one granule: in the cube's shared span when
/// borrowing, else in the current memory context.
fn cell_dest<'a>(
    r: &mut CPreaggRead,
    read_cx: *mut c_void,
    borrow: bool,
    bytes: usize,
    span_out: &mut *mut CPreaggSpan,
) -> Result<&'a mut [u8], SiftError> {
    let dst = if borrow {
        borrow_cell_span(r, read_cx, bytes, span_out)?
    } else {
        pg_alloc_cur(bytes, false)?
    };
    // SAFETY: `dst` is a fresh reservation of `bytes` writable bytes.
    Ok(unsafe { slice::from_raw_parts_mut(dst, bytes) })
}

fn unpack_soa_only(
    cd: &SiftPreaggCubeDesc,
    raw: &[u8],
    spec: *const c_void,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    let soa = pg_alloc_cur(SIZEOF_SOA_GRAN, true)?.cast::<c_void>();
    // SAFETY: pure Rust helper in `f2c_preagg_derived_ffi::preagg_soa_read`.
    let ok = unsafe {
        sift_preagg_soa_gran_unpack_projected(
            cd,
            raw.as_ptr().cast(),
            raw.len() as u64,
            spec.cast(),
            &mut out.cells,
            soa.cast(),
            &mut out.ncells,
            &mut out.pruned_all,
        )
    };
    if ok && out.ncells > 0 && out.cells.is_null() {
        out.soa = soa;
    } else {
        // SAFETY: `soa` not retained.
        unsafe { sift_host_free(soa) };
    }
    Ok(ok)
}

/// Decodes the AoS cells of a byte-addressed granule straight into their destination.
#[allow(clippy::too_many_arguments)]
fn unpack_byte_cells(
    cd: &SiftPreaggCubeDesc,
    layout: u32,
    raw: &[u8],
    spec: Option<&SiftPreaggReadSpec>,
    r: &mut CPreaggRead,
    read_cx: *mut c_void,
    borrow: bool,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    let r_cd = cd.to_rust();
    let mut dst: Result<*mut u8, SiftError> = Ok(ptr::null_mut());
    let span = &mut out.span;
    let alloc = |bytes| match cell_dest(r, read_cx, borrow, bytes, span) {
        Ok(buf) => {
            dst = Ok(buf.as_mut_ptr());
            Some(buf)
        }
        Err(e) => {
            dst = Err(e);
            None
        }
    };
    let ncells = if layout == SIFT_PAG_WIRE_SOA {
        unpack_soa_slice(cd, raw, spec, &mut out.pruned_all, alloc)
    } else {
        compact_gran_unpack_into(&r_cd, raw, alloc).ok()
    };
    let dst = dst?;
    let Some(ncells) = ncells else {
        return Ok(false);
    };
    out.ncells = ncells as u32;
    out.cells = if ncells > 0 {
        dst.cast()
    } else {
        ptr::null_mut()
    };
    Ok(true)
}

/// Runs the projected SoA-slice decoder, reporting an exceeded budget through `spec`.
fn unpack_soa_slice<'a>(
    c_cd: &SiftPreaggCubeDesc,
    raw: &[u8],
    spec: Option<&SiftPreaggReadSpec>,
    pruned_all: &mut bool,
    alloc: impl FnOnce(usize) -> Option<&'a mut [u8]>,
) -> Option<usize> {
    let budget = spec.map_or(ptr::null_mut(), |s| s.budget_exceeded);
    // SAFETY: the caller's spec and its `span_lo`/`span_hi` arrays are valid.
    let rs = spec.map(|s| unsafe { read_spec_to_rust(s) });
    let res = soa_gran_unpack_projected_into(&c_cd.to_rust(), raw, rs.as_ref(), alloc).ok()?;
    if !budget.is_null() {
        // SAFETY: caller passed writable `budget_exceeded`.
        unsafe { budget.write(res.budget_exceeded) };
    }
    *pruned_all = res.pruned_all;
    #[cfg(feature = "testing")]
    if !res.budget_exceeded {
        record_decode_blocks(
            res.stats.blocks_decoded,
            res.stats.blocks_pruned,
            res.stats.stream_bytes_decoded,
        );
        if let Some(&kind) = raw.first().filter(|_| res.ncells > 0) {
            record_soa_decode_phase(c_cd, kind, res.ncells);
        }
    }
    Some(res.ncells)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn unpack_cells_into(
    pp: &CPreaggPart,
    cd: &SiftPreaggCubeDesc,
    r: &mut CPreaggRead,
    layout: u32,
    byte_dir: bool,
    borrow: bool,
    raw: &[u8],
    mlen: usize,
    spec: *const c_void,
    out: &mut CPreaggGran,
) -> Result<bool, SiftError> {
    // SAFETY: `pp.read` is a valid PG chunk pointer.
    let read_cx = unsafe { sift_r3_chunk_ctx(pp.read.cast()) };
    if !byte_dir {
        let dst = cell_dest(r, read_cx, borrow, mlen, &mut out.span)?;
        out.cells = dst.as_mut_ptr().cast();
        out.borrowed = borrow;
        #[cfg(feature = "testing")]
        count_cell_dest(borrow);
        if layout == SIFT_PAG_WIRE_LEGACY_V2 {
            unpack_v2_cells(cd, raw, dst, out.ncells);
        } else {
            dst.copy_from_slice(&raw[..mlen]);
        }
        return Ok(true);
    }
    // SAFETY: `spec` is null or a valid `SiftPreaggReadSpec`.
    let rspec = unsafe { spec.cast::<SiftPreaggReadSpec>().as_ref() };
    let soa_only = layout == SIFT_PAG_WIRE_SOA
        && rspec.is_some_and(|s| s.soa_only)
        && raw.first() != Some(&SIFT_SOA_SLICE_ROW);
    let ok = if soa_only {
        unpack_soa_only(cd, raw, spec, out)?
    } else {
        unpack_byte_cells(cd, layout, raw, rspec, r, read_cx, borrow, out)?
    };
    if !ok {
        return Ok(false);
    }
    out.borrowed = borrow && out.soa.is_null();
    #[cfg(feature = "testing")]
    if !borrow || !out.cells.is_null() {
        count_cell_dest(borrow);
    }
    Ok(true)
}

#[cfg(feature = "testing")]
fn count_cell_dest(borrow: bool) {
    // SAFETY: single-backend test counters.
    unsafe {
        if borrow {
            sift_preagg_read_stats.cell_borrows += 1;
        } else {
            sift_preagg_read_stats.cell_allocs += 1;
        }
    }
}
