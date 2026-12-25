//! Thin C-ABI FFI shim for `src/table/f2/col_delta/dir_cov.c`.
//!
//! All CDDIR v2 sparse coverage, CRC32C validation, page room/append/widen,
//! binary search, page marking, and parallel DSM view header logic lives in
//! `#![forbid(unsafe_code)]` `sift_table_f2::col_delta::dir_cov`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_table_f2::col_delta::dir_cov::{self, CdCovItem, DIR_ENTRY_SIZE};

use crate::am_table_ffi::host_helpers::{si_append, si_pad};
use crate::c_host::sift_host_stringinfo_len;
use crate::f1_tbl_dml_ffi::f2_col_delta::CSiftCdCoverage;
use crate::guard::{opt_slice, opt_slice_mut};
pub use crate::r3_tbl2_ffi::cd_dir_cov::CSiftCdCovHdr;
pub use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaDirEntry;
pub use crate::r3_tbl2_ffi::cd_dir_cov::CSiftColDeltaDirHdr;

/// C-ABI layout matching `SiftParCdViewHdr` (`src/table/f2/col_delta/dir_cov.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParCdViewHdr {
    pub magic: u32,
    pub nentries: u32,
    pub ncov: u32,
    pub flags: u32,
}

const _: () = assert!(size_of::<CSiftParCdViewHdr>() == 16);

impl CdCovItem for CSiftCdCoverage {
    #[inline]
    fn part_gen(self) -> u64 {
        self.part_gen
    }
    #[inline]
    fn word_no(self) -> u32 {
        self.word_no
    }
    #[inline]
    fn page_ordinal(self) -> u16 {
        self.page_ordinal
    }
    #[inline]
    fn flags(self) -> u16 {
        self.flags
    }
    #[inline]
    fn granules(self) -> u64 {
        self.granules
    }
    #[inline]
    fn set_granules(&mut self, granules: u64) {
        self.granules = granules;
    }
    #[inline]
    fn from_parts(
        part_gen: u64,
        word_no: u32,
        page_ordinal: u16,
        flags: u16,
        granules: u64,
    ) -> Self {
        Self {
            part_gen,
            word_no,
            page_ordinal,
            flags,
            granules,
        }
    }
}

/// Sorts and merges `cov[0..n]` in place, returning the merged length.
///
/// # Safety
/// `cov` must point to at least `n` writable `SiftCdCoverage` items when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_sort_merge(cov: *mut CSiftCdCoverage, n: u32) -> u32 {
    // SAFETY: caller guarantees `cov` has `n` writable items when non-null.
    let slice = unsafe { opt_slice_mut(cov, n as usize) };
    dir_cov::cov_sort_merge(slice) as u32
}

/// Extracts sparse granule coverage from raw delta record bytes into `out[0..cap]`.
///
/// # Safety
/// `bytes` must have `nbytes` readable bytes; `out` must have `cap` writable items.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_extract_records(
    bytes: *const u8,
    nbytes: u32,
    page_ordinal: u16,
    out: *mut CSiftCdCoverage,
    cap: u32,
) -> u32 {
    // SAFETY: caller guarantees `bytes` and `out` are valid for their lengths when non-null.
    let (buf, dst) = unsafe {
        (
            opt_slice(bytes, nbytes as usize),
            opt_slice_mut(out, cap as usize),
        )
    };
    dir_cov::cov_extract_records(buf, page_ordinal, dst) as u32
}

/// Extracts sparse granule coverage from an 8192-byte column-delta data page.
///
/// # Safety
/// `page` must point to an 8192-byte page; `out` must have `cap` writable items.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_extract_page(
    page: *const c_char,
    page_ordinal: u16,
    out: *mut CSiftCdCoverage,
    cap: u32,
) -> u32 {
    // SAFETY: `page` points to an 8192-byte page and `out` has `cap` writable items.
    let (buf, dst) = unsafe {
        (
            opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ),
            opt_slice_mut(out, cap as usize),
        )
    };
    dir_cov::cov_extract_page(buf, page_ordinal, dst) as u32
}

/// Returns true when `page` is a CDDIR v2 page carrying sparse coverage.
///
/// # Safety
/// `page` must point to an 8192-byte CDDIR page when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_page_is_v2(page: *const c_char) -> bool {
    // SAFETY: `page` points to an 8192-byte page when non-null.
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    dir_cov::page_is_v2(buf)
}

/// Returns pointer to the `SiftCdCovHdr` following directory entries on a CDDIR v2 page.
///
/// # Safety
/// `page` must point to an 8192-byte CDDIR v2 page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_page_hdr(page: *const c_char) -> *const CSiftCdCovHdr {
    // SAFETY: `page` points to an 8192-byte CDDIR v2 page.
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    let Some((ch_off, _)) = dir_cov::cov_page_offsets(buf) else {
        return ptr::null();
    };
    // SAFETY: `ch_off` was bounds-checked against `buf.len()` by `cov_page_offsets`.
    unsafe { page.cast::<u8>().add(ch_off).cast::<CSiftCdCovHdr>() }
}

/// Returns pointer to the `SiftCdCoverage` array on a CDDIR v2 page.
///
/// # Safety
/// `page` must point to an 8192-byte CDDIR v2 page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_page_items(page: *const c_char) -> *const CSiftCdCoverage {
    // SAFETY: `page` points to an 8192-byte CDDIR v2 page.
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    let Some((_, items_off)) = dir_cov::cov_page_offsets(buf) else {
        return ptr::null();
    };
    // SAFETY: `items_off` was bounds-checked against `buf.len()` by `cov_page_offsets`.
    unsafe { page.cast::<u8>().add(items_off).cast::<CSiftCdCoverage>() }
}

/// Validates a CDDIR v2 page's coverage header, length, CRC32C, and ordinals.
/// Returns NULL on success, or a static C error string.
///
/// # Safety
/// `page` must point to an 8192-byte CDDIR v2 page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_page_check(page: *const c_char) -> *const c_char {
    // SAFETY: `page` points to an 8192-byte page when non-null.
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    match dir_cov::cov_page_check(buf) {
        Ok(()) => ptr::null(),
        Err(msg) => msg.as_ptr(),
    }
}

/// Checks if a CDDIR v2 page has room for `add_entries` and `add_cov` additional items.
///
/// # Safety
/// `page` must point to an 8192-byte CDDIR page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_page_room(
    page: *const c_char,
    add_entries: c_int,
    add_cov: u32,
) -> bool {
    // SAFETY: `page` points to an 8192-byte page when non-null.
    let buf = unsafe { opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ) };
    dir_cov::cov_page_room(buf, add_entries, add_cov)
}

/// Checks whether widening the last entry on a CDDIR v2 page by `batch_bytes[0..nbytes]` fits.
///
/// # Safety
/// `page` must point to an 8192-byte CDDIR page; `batch_bytes` readable for `nbytes`.
pub unsafe extern "C" fn sift_rs_cddir_cov_can_widen_last(
    page: *const c_char,
    batch_bytes: *const u8,
    nbytes: u32,
) -> bool {
    // SAFETY: `page` is an 8192-byte page and `batch_bytes` has `nbytes` readable bytes.
    let (buf, batch) = unsafe {
        (
            opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ),
            opt_slice(batch_bytes, nbytes as usize),
        )
    };
    dir_cov::cov_can_widen_last(buf, batch)
}

/// Widens the coverage block of a CDDIR v2 page in place (caller seals the page after).
/// Returns false on overflow invariant failure.
///
/// # Safety
/// `page` must point to a writable 8192-byte CDDIR v2 page; `batch_bytes` readable for `nbytes`.
pub unsafe extern "C" fn sift_rs_cddir_cov_page_widen_last(
    page: *mut c_char,
    batch_bytes: *const u8,
    nbytes: u32,
) -> bool {
    // SAFETY: `page` is a writable 8192-byte page and `batch_bytes` has `nbytes` readable bytes.
    let (buf, batch) = unsafe {
        (
            opt_slice_mut(page.cast::<u8>(), SIFT_RS_BLCKSZ),
            opt_slice(batch_bytes, nbytes as usize),
        )
    };
    dir_cov::cov_page_widen_last(buf, batch)
}

/// Appends `ents[0..n]` and `cov[0..ncov]` to a CDDIR v2 page (caller handles `sift_cddir_upgrade`,
/// `chain_mask`, and `sift_page_seal`). Returns false on bounds check failure.
///
/// # Safety
/// `page`, `ents`, and `cov` (when `ncov > 0`) must be valid.
pub unsafe extern "C" fn sift_rs_cddir_cov_page_append(
    page: *mut c_char,
    ents: *const CSiftColDeltaDirEntry,
    n: c_int,
    cov: *const CSiftCdCoverage,
    ncov: u32,
    min_xid: u64,
    max_xid: u64,
) -> bool {
    if n <= 0 {
        return false;
    }
    let n_entries = n as usize;
    let n_cov = ncov as usize;
    // SAFETY: caller guarantees `page` is 8192 writable bytes, `ents` has `n` entries, and `cov` has `ncov` items.
    let (buf, ent_bytes, cov_bytes) = unsafe {
        (
            opt_slice_mut(page.cast::<u8>(), SIFT_RS_BLCKSZ),
            opt_slice(ents.cast::<u8>(), n_entries * DIR_ENTRY_SIZE),
            opt_slice(cov.cast::<u8>(), n_cov * size_of::<CSiftCdCoverage>()),
        )
    };
    dir_cov::cov_page_append(
        buf, ent_bytes, n_entries, cov_bytes, n_cov, min_xid, max_xid,
    )
}

/// Returns slice start pointer and count for `part_gen` inside sorted `cov[0..ncov]`.
///
/// # Safety
/// `cov` and `count_out` must be valid when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_for_gen(
    cov: *const CSiftCdCoverage,
    ncov: u32,
    part_gen: u64,
    count_out: *mut u32,
) -> *const CSiftCdCoverage {
    // SAFETY: caller guarantees `cov` has `ncov` readable items and `count_out` is writable when non-null.
    unsafe {
        let slice = opt_slice(cov, ncov as usize);
        let range = dir_cov::cov_for_gen_range(slice, part_gen);
        if !count_out.is_null() {
            *count_out = range.len() as u32;
        }
        if range.is_empty() {
            ptr::null()
        } else {
            cov.add(range.start)
        }
    }
}

/// Returns true if `(part_gen, granule_id)` is marked dirty in `cov[0..ncov]`.
///
/// # Safety
/// `cov` must be valid for `ncov` items when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_granule_dirty(
    cov: *const CSiftCdCoverage,
    ncov: u32,
    part_gen: u64,
    granule_id: u32,
) -> bool {
    // SAFETY: caller guarantees `cov` has `ncov` readable items when non-null.
    let slice = unsafe { opt_slice(cov, ncov as usize) };
    dir_cov::cov_granule_dirty(slice, part_gen, granule_id)
}

/// Marks `page_wanted[ord] = 1` for every delta page covering `(part_gen, granule_lo..=granule_hi)`.
///
/// # Safety
/// `cov` must be valid for `ncov` items; `page_wanted` must have `npages` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cddir_cov_mark_pages(
    cov: *const CSiftCdCoverage,
    ncov: u32,
    part_gen: u64,
    by_granule: bool,
    granule_lo: u32,
    granule_hi: u32,
    page_wanted: *mut u8,
    npages: c_int,
) -> c_int {
    if npages <= 0 {
        return 0;
    }
    // SAFETY: `cov` has `ncov` readable items and `page_wanted` has `npages` writable bytes.
    let (slice, wanted) = unsafe {
        (
            opt_slice(cov, ncov as usize),
            opt_slice_mut(page_wanted, npages as usize),
        )
    };
    dir_cov::cov_mark_pages(slice, part_gen, by_granule, granule_lo, granule_hi, wanted) as c_int
}

/// Appends a parallel CDDIR view (`SiftParCdViewHdr` + entries + coverage) to a host `StringInfo`.
///
/// # Safety
/// `shared` must be a valid `StringInfo`; `entries` and `cov` valid for their counts.
pub unsafe extern "C" fn sift_rs_par_cdview_append(
    shared: *mut c_void,
    entries: *const CSiftColDeltaDirEntry,
    nentries: c_int,
    cov: *const CSiftCdCoverage,
    ncov: u32,
    cov_complete: bool,
) -> u32 {
    if shared.is_null() || entries.is_null() || nentries <= 0 {
        return 0;
    }
    let hdr_bytes = dir_cov::par_cdview_encode_hdr(nentries as u32, ncov, cov_complete);
    // SAFETY: `shared` is a valid `StringInfo`; `entries` and `cov` are valid for their counts.
    unsafe {
        si_pad(shared, 0, 8);
        let off = sift_host_stringinfo_len(shared).max(0) as u32;
        let _ = si_append(shared, &hdr_bytes);
        let ent_bytes = opt_slice(entries.cast::<u8>(), (nentries as usize) * DIR_ENTRY_SIZE);
        let _ = si_append(shared, ent_bytes);
        if ncov > 0 && !cov.is_null() {
            let cov_bytes = opt_slice(
                cov.cast::<u8>(),
                (ncov as usize) * size_of::<CSiftCdCoverage>(),
            );
            let _ = si_append(shared, cov_bytes);
        }
        off
    }
}

/// Decodes a `SiftParCdViewHdr` from `base + off`, returning `false` on bad magic.
///
/// # Safety
/// `base + off` must point to a valid `SiftParCdViewHdr`; output pointers must be writable.
pub unsafe extern "C" fn sift_rs_par_cdview_decode(
    base: *const c_void,
    off: u32,
    entries_out: *mut *const CSiftColDeltaDirEntry,
    nentries_out: *mut c_int,
    cov_out: *mut *const CSiftCdCoverage,
    ncov_out: *mut u32,
    cov_complete_out: *mut bool,
    magic_out: *mut u32,
) -> bool {
    if base.is_null() {
        return true;
    }
    // SAFETY: caller guarantees `base + off` holds a serialized parallel CDDIR view and outputs are writable.
    unsafe {
        let p = base.cast::<u8>().add(off as usize);
        let hdr_bytes = core::slice::from_raw_parts(p, size_of::<CSiftParCdViewHdr>());
        match dir_cov::par_cdview_decode_hdr(hdr_bytes) {
            Err(magic) => {
                if !magic_out.is_null() {
                    *magic_out = magic;
                }
                false
            }
            Ok(layout) => {
                if !magic_out.is_null() {
                    *magic_out = dir_cov::SIFT_PAR_CDVIEW_MAGIC;
                }
                *entries_out = p.add(layout.entries_off).cast::<CSiftColDeltaDirEntry>();
                *nentries_out = layout.nentries as c_int;
                *cov_complete_out = layout.cov_complete;
                if layout.ncov > 0 {
                    *cov_out = p.add(layout.cov_off).cast::<CSiftCdCoverage>();
                    *ncov_out = layout.ncov;
                } else {
                    *cov_out = ptr::null();
                    *ncov_out = 0;
                }
                true
            }
        }
    }
}
