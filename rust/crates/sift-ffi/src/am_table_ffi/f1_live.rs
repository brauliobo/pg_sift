//! C-ABI FFI exports for Format 1 segment liveness runs (`src/core/f1/live/live.h`),
//! replacing `src/core/f1/live/live.c`. Backed by `sift-f1-store::live`.

use core::ffi::c_int;
use sift_abi::align::align8_u64;
use sift_abi::bytes::u64_at;
use sift_abi::format::SIFT_PAGE_PAYLOAD;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::live::{SIFT_LIVE2_BOUNDS_MAGIC, SIFT_LIVE2_BOUNDS_MAX};

use crate::am_table_ffi::host_helpers::write_err;
pub use crate::bm25_engine::bmw128::sift_live2_bounds_checksum;
use crate::abi::consts::SIFT_SEG_SCOPE;

const SIFT_BLKS_PER_SB: usize = if cfg!(feature = "sb-shift-3") { 8 } else { 16 };
const SIFT_LIVE2_BOUND_ENTRY_SIZE: usize = (16 + SIFT_BLKS_PER_SB + 7) & !7;
const SIFT_SEG_TOMB: u8 = 4;
const SIFT_MAX_FIELDS: usize = sift_bm25::SIFT_MAX_FIELDS;

/// C-ABI mirror of `SiftSegEntry` in `src/core/f1/page.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSegEntryC {
    pub r#gen: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

/// C-ABI mirror of `SiftLive2HeaderData` in `src/core/f1/page.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLive2HeaderDataC {
    pub nsb: u32,
    pub ndead: u32,
    pub dead_dl: u64,
    pub nslots: u32,
    pub tbl_ndead: u32,
    pub reg_off: u64,
    pub rows_off: u64,
    pub tbl_off: u64,
}

/// C-ABI mirror of `SiftLive2BoundsHdr` in `src/core/f1/page.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLive2BoundsHdrC {
    pub magic: u32,
    pub cap: u32,
    pub nentries: u32,
    pub ndead: u32,
    pub checksum: u32,
    pub pad: u32,
}

#[inline]
fn live_start(nsb: u32) -> u64 {
    align8_u64(8 + u64::from(nsb).div_ceil(8))
}

#[inline]
fn live2_dirty_start(h: &SiftLive2HeaderDataC) -> u64 {
    h.reg_off
        .wrapping_sub(align8_u64(u64::from(h.nsb).div_ceil(8)))
}

#[inline]
fn live2_bytes(h: &SiftLive2HeaderDataC) -> u64 {
    h.tbl_off + u64::from(h.nslots) * 4
}

/// Orders segment indices for liveness clearing: scope segments first, then non-tombstone
/// segments in directory order (`sift_dir_clear_order`).
///
/// # Safety
/// `segs` must have `nsegs` entries; `order` must have room for `nsegs` ints.
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_dir_clear_order(
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    order: *mut c_int,
) -> c_int {
    // SAFETY: forwarded to `dir_clear_order_rs`.
    unsafe { dir_clear_order_rs(segs, nsegs, order) }
}

/// Rust-internal helper for `sift_dir_clear_order`.
///
/// # Safety
/// `segs` must have `nsegs` entries; `order` must have room for `nsegs` ints.
pub(crate) unsafe fn dir_clear_order_rs(
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    order: *mut c_int,
) -> c_int {
    if segs.is_null() || order.is_null() || nsegs <= 0 {
        return 0;
    }
    // SAFETY: caller guarantees `segs` has `nsegs` readable entries.
    let slice = unsafe { core::slice::from_raw_parts(segs, nsegs as usize) };
    let mut n = 0usize;
    for want_scope in [true, false] {
        for (i, seg) in slice.iter().enumerate() {
            if seg.kind != SIFT_SEG_TOMB && ((seg.flags & SIFT_SEG_SCOPE) != 0) == want_scope {
                // SAFETY: `n < nsegs` within `order`.
                unsafe { *order.add(n) = i as c_int };
                n += 1;
            }
        }
    }
    n as c_int
}

/// Validates that `npages` LIVE pages can hold `nsb` dirty bits and `nbits` liveness bits.
///
/// # Safety
/// `err` must be null or a valid writable `SiftErrBuf`.
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live_check(
    npages: u32,
    nsb: u32,
    nbits: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    live_check_rs(npages, nsb, nbits, err)
}

pub(crate) fn live_check_rs(npages: u32, nsb: u32, nbits: u64, err: *mut SiftErrBuf) -> SiftStatus {
    let total = live_start(nsb) + nbits.div_ceil(8);
    if npages == 0 || total > u64::from(npages) * (SIFT_PAGE_PAYLOAD as u64) {
        let msg =
            format!("{npages} LIVE pages cannot hold {nsb} dirty bits and {nbits} liveness bits.");
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return SiftStatus::ErrCorruptIndex;
    }
    SiftStatus::Ok
}

/// Initializes one page payload of a new Format 1 LIVE run (all rows live, no SB dirty).
///
/// # Safety
/// `page_data` must be writable for `hi - lo` bytes (`hi >= lo`).
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live_fill_page(
    page_idx: u32,
    nsb: u32,
    nbits: u64,
    page_data: *mut u8,
    used_out: *mut u32,
) {
    // SAFETY: forwarded to `live_fill_page_rs`.
    unsafe { live_fill_page_rs(page_idx, nsb, nbits, page_data, used_out) };
}

/// # Safety
/// `page_data` must be writable for `hi - lo` bytes (`hi >= lo`).
pub(crate) unsafe fn live_fill_page_rs(
    page_idx: u32,
    nsb: u32,
    nbits: u64,
    page_data: *mut u8,
    used_out: *mut u32,
) {
    let start = live_start(nsb);
    let total = start + nbits.div_ceil(8);
    let lo = u64::from(page_idx) * (SIFT_PAGE_PAYLOAD as u64);
    let hi = (lo + (SIFT_PAGE_PAYLOAD as u64)).min(total);
    let used = (hi - lo) as usize;
    if !used_out.is_null() {
        // SAFETY: `used_out` is writable.
        unsafe { *used_out = used as u32 };
    }
    if page_data.is_null() {
        return;
    }
    // SAFETY: `page_data` has `used` writable bytes.
    let dst = unsafe { core::slice::from_raw_parts_mut(page_data, used) };
    dst.fill(0);
    if page_idx == 0 && dst.len() >= 8 {
        dst[0..4].copy_from_slice(&nsb.to_le_bytes());
        dst[4..8].copy_from_slice(&0u32.to_le_bytes());
    }
    let b_start = lo.max(start);
    for b in b_start..hi {
        let r = (b - start) * 8;
        let rem = nbits - r;
        dst[(b - lo) as usize] = if rem >= 8 { 0xFF } else { (1u8 << rem) - 1 };
    }
}

/// Unpacks `n` liveness bits shifted by `sh` (`rank % 8`) from `raw` into `out[0..nwords)`.
///
/// # Safety
/// `raw` must have `ceil(n / 64) * 8 + 8` readable bytes; `out` must have `nwords` writable u64s.
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live_bits_unpack(
    raw: *const u8,
    sh: u32,
    n: u32,
    out: *mut u64,
    nwords: u32,
) {
    // SAFETY: forwarded to `live_bits_unpack_rs`.
    unsafe { live_bits_unpack_rs(raw, sh, n, out, nwords) };
}

/// # Safety
/// `raw` must have `ceil(n / 64) * 8 + 8` readable bytes; `out` must have `nwords` writable u64s.
pub(crate) unsafe fn live_bits_unpack_rs(
    raw: *const u8,
    sh: u32,
    n: u32,
    out: *mut u64,
    nwords: u32,
) {
    if out.is_null() {
        return;
    }
    // SAFETY: `out` has `nwords` writable u64s.
    let dst = unsafe { core::slice::from_raw_parts_mut(out, nwords as usize) };
    dst.fill(0);
    if n == 0 || raw.is_null() {
        return;
    }
    let nw = (n as usize).div_ceil(64);
    // SAFETY: `raw` has `nw * 8 + 8` readable bytes.
    let src = unsafe { core::slice::from_raw_parts(raw, nw * 8 + 8) };
    for (w, dst_slot) in dst.iter_mut().enumerate().take(nw) {
        let o = w * 8;
        let lo = u64_at(src, o);
        let hi = u64_at(src, o + 8);
        *dst_slot = if sh != 0 {
            (lo >> sh) | (hi << (64 - sh))
        } else {
            lo
        };
    }
    if !n.is_multiple_of(64) {
        dst[((n - 1) / 64) as usize] &= (1u64 << (n % 64)) - 1;
    }
}

/// Computes the dirty-block bound override capacity for a Format 2 LIVE run.
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub extern "C" fn sift_rs_live2_bounds_cap(nsb: u32, nslots: u32) -> u32 {
    live2_bounds_cap_rs(nsb, nslots)
}

pub(crate) fn live2_bounds_cap_rs(nsb: u32, nslots: u32) -> u32 {
    if nsb == 0 || nslots == 0 {
        return 0;
    }
    let max_pairs = u64::from(nsb) * u64::from(nslots);
    let want = (u64::from(nsb) * 16).max(256);
    max_pairs.min(want).min(SIFT_LIVE2_BOUNDS_MAX as u64) as u32
}

/// Validates a `SiftLive2HeaderData` against `(nsb, npages, nbits)`.
///
/// # Safety
/// `h` must be valid; `err` must be null or writable.
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live2_header_check(
    h: *const SiftLive2HeaderDataC,
    l_nsb: u32,
    l_npages: u32,
    l_nbits: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if h.is_null() {
        return SiftStatus::ErrCorruptIndex;
    }
    // SAFETY: caller guarantees valid `h`.
    live2_header_check_rs(unsafe { &*h }, l_nsb, l_npages, l_nbits, err)
}

pub(crate) fn live2_header_check_rs(
    h_ref: &SiftLive2HeaderDataC,
    l_nsb: u32,
    l_npages: u32,
    l_nbits: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hr = *h_ref;
    let hdr_sz = core::mem::size_of::<SiftLive2HeaderDataC>() as u64;
    let fdl_sz = (SIFT_MAX_FIELDS * 8) as u64;
    let dirty_start = live2_dirty_start(&hr);
    if hr.nsb != l_nsb
        || (dirty_start != hdr_sz && dirty_start != hdr_sz + fdl_sz)
        || hr.rows_off != hr.reg_off + (u64::from(l_nsb) + 1) * 8
        || hr.tbl_off < hr.rows_off
        || !hr.tbl_off.is_multiple_of(4)
        || live2_bytes(&hr) > u64::from(l_npages) * (SIFT_PAGE_PAYLOAD as u64)
        || u64::from(hr.ndead) > l_nbits
        || hr.tbl_ndead > hr.ndead
    {
        let msg = format!(
            "Liveness header of {} SBs, {} dead, {} slots, offsets {}/{}/{} does not fit {} LIVE pages and {} docs.",
            hr.nsb, hr.ndead, hr.nslots, hr.reg_off, hr.rows_off, hr.tbl_off, l_npages, l_nbits
        );
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return SiftStatus::ErrCorruptIndex;
    }
    SiftStatus::Ok
}

/// Validates a Format 2 LIVE region pair `(reg0, reg1)` for `sbidx`.
///
/// # Safety
/// `h`, `len_out`, and `err` must be valid pointers.
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live2_region_check(
    h: *const SiftLive2HeaderDataC,
    sbidx: u32,
    reg0: u64,
    reg1: u64,
    start_out: *mut u64,
    len_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if h.is_null() {
        return SiftStatus::ErrCorruptIndex;
    }
    let mut start = 0u64;
    let mut len = 0u64;
    // SAFETY: caller guarantees valid `h`.
    let st = live2_region_check_rs(unsafe { &*h }, sbidx, reg0, reg1, &mut start, &mut len, err);
    if st.is_ok() {
        // SAFETY: output pointers are null or writable.
        unsafe {
            if !start_out.is_null() {
                *start_out = start;
            }
            if !len_out.is_null() {
                *len_out = len;
            }
        }
    }
    st
}

pub(crate) fn live2_region_check_rs(
    h_ref: &SiftLive2HeaderDataC,
    sbidx: u32,
    reg0: u64,
    reg1: u64,
    start_out: &mut u64,
    len_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hr = *h_ref;
    if reg1 < reg0 || hr.rows_off + reg1 > hr.tbl_off {
        let msg = format!(
            "Region of SB {sbidx} spans {reg0} to {reg1} of {} bytes.",
            hr.tbl_off - hr.rows_off
        );
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return SiftStatus::ErrCorruptIndex;
    }
    *start_out = hr.rows_off + reg0;
    *len_out = reg1 - reg0;
    SiftStatus::Ok
}

/// Validates a `SiftLive2BoundsHdr` read at `off` within `written` bytes of `npages` LIVE pages.
///
/// Returns `1` if present and valid, `0` if absent (legacy segment), `-1` if corrupt (`err` set).
///
/// # Safety
/// `bh` and `err` must be valid pointers.
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live2_bounds_hdr_check(
    bh: *const SiftLive2BoundsHdrC,
    off: u64,
    written: u64,
    npages: u32,
    err: *mut SiftErrBuf,
) -> c_int {
    if bh.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `bh`.
    live2_bounds_hdr_check_rs(unsafe { &*bh }, off, written, npages, err)
}

pub(crate) fn live2_bounds_hdr_check_rs(
    bh_ref: &SiftLive2BoundsHdrC,
    off: u64,
    written: u64,
    npages: u32,
    err: *mut SiftErrBuf,
) -> c_int {
    let hdr = *bh_ref;
    if hdr.magic != SIFT_LIVE2_BOUNDS_MAGIC {
        return 0;
    }
    let bh_sz = core::mem::size_of::<SiftLive2BoundsHdrC>() as u64;
    if hdr.cap == 0
        || hdr.cap > SIFT_LIVE2_BOUNDS_MAX
        || hdr.nentries > hdr.cap
        || off + bh_sz + u64::from(hdr.cap) * (SIFT_LIVE2_BOUND_ENTRY_SIZE as u64) > written
    {
        let msg = format!(
            "Bound override header ({}/{} entries) does not fit {} LIVE pages.",
            hdr.nentries, hdr.cap, npages
        );
        // SAFETY: `err` is null or writable.
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return -1;
    }
    1
}
