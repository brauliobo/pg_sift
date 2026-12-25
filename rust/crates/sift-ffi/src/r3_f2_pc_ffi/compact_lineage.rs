//! Thin C-ABI shims bridging `src/col/f2/compact/{lineage.c, transform_draft.c, hybrid_splice.c}`
//! to `#![forbid(unsafe_code)]` `sift-f2-compact::lineage_codec`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::dict::is_code_map_identity;
use sift_f2_compact::digest::{CompactLineageDict, CompactLineageGran, CompactLineageSrc};
use sift_f2_compact::lineage_codec::{
    DictMapLookup, lineage_dict_map_lookup, lineage_gmap_is_concat,
};
use sift_f2_wire::transform_log::SiftTransformRun;
use sift_host::SiftError;

pub use crate::f2d_storage_ffi::abi_structs::{CSiftCompactLineageGran, CSiftCompactLineageSrc};
use crate::ffi_guard;
use crate::guard::opt_slice;

use super::pg_alloc_cur;

pub use sift_abi::ffi::CSiftCompactLineageHdr;
const _: () = assert!(size_of::<CSiftCompactLineageHdr>() == 56);

/// C-ABI mirror of `SiftCompactLineageDict` (`src/col/f2/compact/lineage.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCompactLineageDict {
    pub src_idx: u16,
    pub leaf: u16,
    pub ncodes: u32,
    pub off: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<CSiftCompactLineageDict>() == 16);

/// C-ABI mirror of `SiftCompactLineageView` (`src/col/f2/compact/lineage.h`, 120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactLineageView {
    pub hdr: CSiftCompactLineageHdr,
    pub sources: *const CSiftCompactLineageSrc,
    pub grans: *const CSiftCompactLineageGran,
    pub dicts: *const CSiftCompactLineageDict,
    pub codes: *const u32,
    pub gran_att_bloom: *const u64,
    pub event_folded_gs: *mut c_void,
    pub backing: *mut c_void,
    pub legacy_join: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CSiftCompactLineageView>() == 120);

/// C-ABI mirror of `SiftTransformPart` (`src/col/f2/compact/transform_log.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformPart {
    pub r#gen: u64,
    pub rows: u64,
    pub ndead: u64,
    pub dv_gen: u64,
    pub delta_digest: u64,
    pub ngranules: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<CSiftTransformPart>() == 48);

/// C-ABI mirror of `SiftTransformRun` (`src/col/f2/compact/transform_log.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTransformRun {
    pub src_idx: u32,
    pub src_first: u32,
    pub dst_idx: u32,
    pub dst_first: u32,
    pub count: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<CSiftTransformRun>() == 24);

#[inline]
fn to_src_rs(s: &CSiftCompactLineageSrc) -> CompactLineageSrc {
    CompactLineageSrc {
        src_gen: s.src_gen,
        dv_gen: s.dv_gen,
        live_rows: s.live_rows,
        ndead: s.ndead,
        ngranules: s.ngranules,
        flags: s.flags,
        reserved: s.reserved,
    }
}

#[inline]
fn to_gran_rs(g: &CSiftCompactLineageGran) -> CompactLineageGran {
    CompactLineageGran {
        src_idx: g.src_idx,
        src_granule: g.src_granule,
        flags: g.flags,
        reserved: g.reserved,
    }
}

#[inline]
fn to_dict_rs(d: &CSiftCompactLineageDict) -> CompactLineageDict {
    CompactLineageDict {
        src_idx: d.src_idx,
        leaf: d.leaf,
        ncodes: d.ncodes,
        off: d.off,
        flags: d.flags,
    }
}

#[inline]
pub(crate) fn to_xrun_c(r: SiftTransformRun) -> CSiftTransformRun {
    CSiftTransformRun {
        src_idx: r.src_idx,
        src_first: r.src_first,
        dst_idx: r.dst_idx,
        dst_first: r.dst_first,
        count: r.count,
        flags: r.flags,
    }
}

pub(crate) fn copy_bytes_to_pg(data: &[u8]) -> Result<*mut u8, SiftError> {
    let dst = pg_alloc_cur(data.len().max(1), false)?;
    if !data.is_empty() {
        // SAFETY: `dst` holds `data.len()` writable bytes.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
    }
    Ok(dst)
}

/// Checks whether `view` represents sequential whole-part granule concatenation.
///
/// # Safety
/// `view` and `out_ok` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lineage_gmap_is_concat(
    view: *const CSiftCompactLineageView,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `view` is valid per caller contract.
        let ok = if let Some(v) = unsafe { view.as_ref() } {
            // SAFETY: slice pointers match `v.hdr` counts.
            let srcs: Vec<CompactLineageSrc> =
                unsafe { opt_slice(v.sources, v.hdr.nsources as usize) }
                    .iter()
                    .map(to_src_rs)
                    .collect();
            // SAFETY: slice pointers match `v.hdr` counts.
            let grans: Vec<CompactLineageGran> =
                unsafe { opt_slice(v.grans, v.hdr.ngranules as usize) }
                    .iter()
                    .map(to_gran_rs)
                    .collect();
            lineage_gmap_is_concat(v.hdr.flags, &srcs, &grans)
        } else {
            false
        };
        // SAFETY: `out_ok` is writable.
        unsafe { out_ok.write(ok) };
        Ok(())
    })
}

/// Looks up the dictionary remap slice for `(src_idx, leaf)` in a `SiftCompactLineageView`.
///
/// # Safety
/// All pointer arguments must satisfy caller contracts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_lineage_dict_map(
    view: *const CSiftCompactLineageView,
    src_idx: u32,
    leaf: u16,
    unmapped_out: *mut bool,
    ncodes_out: *mut u32,
    codes_ptr_out: *mut *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: output pointers are writable.
        unsafe {
            unmapped_out.write(false);
            ncodes_out.write(0);
            codes_ptr_out.write(ptr::null());
        }
        // SAFETY: `view` is valid when non-null.
        let Some(v) = (unsafe { view.as_ref() }) else {
            return Ok(());
        };
        // SAFETY: arrays match `v.hdr` counts.
        let srcs: Vec<CompactLineageSrc> = unsafe { opt_slice(v.sources, v.hdr.nsources as usize) }
            .iter()
            .map(to_src_rs)
            .collect();
        // SAFETY: arrays match `v.hdr` counts.
        let dicts: Vec<CompactLineageDict> = unsafe { opt_slice(v.dicts, v.hdr.ndicts as usize) }
            .iter()
            .map(to_dict_rs)
            .collect();
        match lineage_dict_map_lookup(v.hdr.flags, &srcs, &dicts, src_idx, leaf, v.legacy_join) {
            DictMapLookup::Identity => {}
            DictMapLookup::Unmapped => {
                // SAFETY: `unmapped_out` is writable.
                unsafe { unmapped_out.write(true) };
            }
            DictMapLookup::Mapped { off, ncodes } => {
                // SAFETY: `v.codes` holds at least `off + ncodes` elements.
                unsafe {
                    ncodes_out.write(ncodes);
                    codes_ptr_out.write(v.codes.add(off as usize));
                }
            }
        }
        Ok(())
    })
}

/// Checks if a dictionary code map `[0..n)` is the identity mapping.
///
/// # Safety
/// `map` holds `n` readable `u32` elements when non-null; `out_ok` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_code_map_is_identity(
    map: *const u32,
    n: u32,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let ok = if map.is_null() {
            true
        } else {
            // SAFETY: `map` holds `n` readable elements.
            is_code_map_identity(unsafe { opt_slice(map, n as usize) })
        };
        // SAFETY: `out_ok` is writable.
        unsafe { out_ok.write(ok) };
        Ok(())
    })
}
