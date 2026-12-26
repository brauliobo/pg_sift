//! C-ABI FFI exports for Format 1 segment header mirror checksum, validation, and range lookup
//! (`src/col/f1/seg/int.h`), replacing pure logic of `src/col/f1/seg/mirror.c`.

use crate::guard::opt_slice;
use core::ffi::c_void;
use core::slice;

const MIRROR_MAGIC: u32 = 0x3152_524D;
const MIRROR_HDR_SIZE: usize = 24;
const MIRROR_RANGE_SIZE: usize = 16;

/// C-ABI mirror of `MirrorHeader` (`src/col/f1/seg/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct MirrorHeaderC {
    pub magic: u32,
    pub nranges: u32,
    pub len: u64,
    pub sum: u64,
}

/// C-ABI mirror of `MirrorRange` (`src/col/f1/seg/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct MirrorRangeC {
    pub off: u64,
    pub len: u32,
    pub at: u32,
}

#[inline]
fn read_hdr(blk: &[u8]) -> MirrorHeaderC {
    MirrorHeaderC {
        magic: u32::from_le_bytes([blk[0], blk[1], blk[2], blk[3]]),
        nranges: u32::from_le_bytes([blk[4], blk[5], blk[6], blk[7]]),
        len: u64::from_le_bytes([
            blk[8], blk[9], blk[10], blk[11], blk[12], blk[13], blk[14], blk[15],
        ]),
        sum: u64::from_le_bytes([
            blk[16], blk[17], blk[18], blk[19], blk[20], blk[21], blk[22], blk[23],
        ]),
    }
}

#[inline]
fn read_range(blk: &[u8], i: u32) -> MirrorRangeC {
    let base = MIRROR_HDR_SIZE + (i as usize) * MIRROR_RANGE_SIZE;
    MirrorRangeC {
        off: u64::from_le_bytes([
            blk[base],
            blk[base + 1],
            blk[base + 2],
            blk[base + 3],
            blk[base + 4],
            blk[base + 5],
            blk[base + 6],
            blk[base + 7],
        ]),
        len: u32::from_le_bytes([blk[base + 8], blk[base + 9], blk[base + 10], blk[base + 11]]),
        at: u32::from_le_bytes([
            blk[base + 12],
            blk[base + 13],
            blk[base + 14],
            blk[base + 15],
        ]),
    }
}

/// Multiplicative word hash of a segment mirror block (`seg_mirror_sum`).
///
/// # Safety
/// `data` must hold `len` readable bytes when `len > 0`.
pub unsafe extern "C" fn seg_mirror_sum(data: *const c_void, len: usize) -> u64 {
    // SAFETY: caller guarantees `data` holds `len` readable bytes.
    let bytes = unsafe { opt_slice(data.cast::<u8>(), len) };
    sift_f1_store::seg_aux::seg_mirror_sum(bytes)
}

/// Validates a mirror block attached to a segment header page.
///
/// Return codes:
/// - `0`: no mirror present (`room < 24` or magic mismatch)
/// - `1`: valid mirror attached
/// - `-1`: header len/nranges malformed (`*out_hdr` filled)
/// - `-2`: range `*out_bad_idx` lies outside stream or block
///
/// # Safety
/// `blk` must hold `room` readable bytes; `out_hdr` and `out_bad_idx` must be writable.
pub unsafe extern "C" fn sift_rs_mirror_validate(
    blk: *const u8,
    room: usize,
    stream_size: u64,
    out_hdr: *mut MirrorHeaderC,
    out_bad_idx: *mut u32,
) -> i32 {
    if blk.is_null() || room < MIRROR_HDR_SIZE {
        return 0;
    }
    // SAFETY: caller guarantees `blk` has `room` readable bytes.
    let raw = unsafe { slice::from_raw_parts(blk, room) };
    let h = read_hdr(raw);
    if !out_hdr.is_null() {
        // SAFETY: caller guarantees `out_hdr` is writable.
        unsafe { *out_hdr = h };
    }
    if h.magic != MIRROR_MAGIC {
        return 0;
    }
    let min_len = (MIRROR_HDR_SIZE as u64) + u64::from(h.nranges) * (MIRROR_RANGE_SIZE as u64);
    if h.len > (room as u64) || h.len < min_len {
        return -1;
    }
    let mut prev_end = 0u64;
    for i in 0..h.nranges {
        let r = read_range(raw, i);
        let rlen = u64::from(r.len);
        if r.len == 0
            || u64::from(r.at) + rlen > h.len
            || r.off + rlen > stream_size
            || (i > 0 && r.off < prev_end)
        {
            if !out_bad_idx.is_null() {
                // SAFETY: caller guarantees `out_bad_idx` is writable.
                unsafe { *out_bad_idx = i };
            }
            return -2;
        }
        prev_end = r.off + rlen;
    }
    1
}

/// Binary-searches the mirror block for a range covering `[off, off + len)`.
/// Returns true and writes the byte offset inside `blk` to `*out_at` if found.
///
/// # Safety
/// `blk` must be a previously validated mirror block; `out_at` must be writable.
pub unsafe extern "C" fn sift_rs_mirror_find(
    blk: *const u8,
    off: u64,
    len: usize,
    out_at: *mut usize,
) -> bool {
    if blk.is_null() || out_at.is_null() {
        return false;
    }
    // SAFETY: validated mirror block has at least `MIRROR_HDR_SIZE` bytes.
    let hdr_bytes = unsafe { slice::from_raw_parts(blk, MIRROR_HDR_SIZE) };
    let h = read_hdr(hdr_bytes);
    let total = h.len as usize;
    // SAFETY: validated mirror block has `h.len` readable bytes.
    let raw = unsafe { slice::from_raw_parts(blk, total) };
    let mut lo = 0u32;
    let mut hi = h.nranges;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let r = read_range(raw, mid);
        if r.off + u64::from(r.len) <= off {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == h.nranges {
        return false;
    }
    let r = read_range(raw, lo);
    if r.off > off || off + (len as u64) > r.off + u64::from(r.len) {
        return false;
    }
    // SAFETY: caller guarantees `out_at` is writable.
    unsafe { *out_at = (r.at as usize) + ((off - r.off) as usize) };
    true
}
