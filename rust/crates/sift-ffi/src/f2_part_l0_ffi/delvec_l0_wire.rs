//! Live C-ABI FFI exports for `DV20` deletion vector wire validation (`delvec_v2.c`),
//! `L0SD` slab checksum validation (`l0/slab.c`), and `sift-f2-wire` / `sift-f2-fsm` /
//! `sift-granule::skip` / `sift-f2-l0::uniq` helpers.

use core::ffi::{c_char, c_void};
use core::slice;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_l0::delvec::{
    DvCoverage, DvHeader, SIFT_DV_COV_SIZE, SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_DELTA_TAIL,
    SIFT_DV_HDR_SIZE, SIFT_DV_MAGIC,
};
use sift_f2_l0::delvec_codec::{check_v2_coverage, dv_base_crc};
use sift_f2_l0::l0_wire::l0_slab_sum_ok;
use sift_f2_wire::page::crc32c;

/// Validates v2 coverage header and bitmap CRC32C (`sift_dv_cov_check_stream` from `delvec_v2.c`),
/// backed directly by `sift_f2_l0::delvec_codec::check_v2_coverage`.
///
/// # Safety
/// `bytes` must hold `base_len` readable bytes; `entries_off_out` must be a valid writable `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dv_cov_check_stream(
    bytes: *const c_char,
    base_len: u32,
    entries_off_out: *mut u32,
) -> *const c_char {
    if bytes.is_null() || entries_off_out.is_null() || (base_len as usize) < SIFT_DV_HDR_SIZE {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    }
    // SAFETY: caller guarantees `bytes` holds `base_len` readable bytes.
    let buf = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), base_len as usize) };
    let Ok(hdr) = DvHeader::decode(buf) else {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    };
    if !hdr.is_v2() {
        // SAFETY: caller guarantees `entries_off_out` is writable.
        unsafe { *entries_off_out = SIFT_DV_HDR_SIZE as u32 };
        return core::ptr::null();
    }
    if (base_len as usize) < SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    }
    let Ok(cov) = DvCoverage::decode(&buf[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE])
    else {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    };
    let expect_nwords = u64::from(hdr.ngranules).div_ceil(64);
    let expect_off = (SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE) as u64 + expect_nwords * 8;
    if cov.coverage_flags != 0
        || u64::from(cov.nwords) != expect_nwords
        || u64::from(cov.entries_off) != expect_off
    {
        return c"the v2 deletion vector coverage header does not match its granule count".as_ptr();
    }
    if expect_off > u64::from(base_len) {
        return c"the v2 deletion vector coverage bitmap lies outside the base stream".as_ptr();
    }
    match check_v2_coverage(buf, base_len as usize) {
        Ok((off, _)) => {
            // SAFETY: caller guarantees `entries_off_out` is writable.
            unsafe { *entries_off_out = off as u32 };
            core::ptr::null()
        }
        Err(_) => c"the v2 deletion vector coverage bitmap checksum does not match".as_ptr(),
    }
}

/// Computes `sift_dvd_base_crc` (replacing `delvec_v2.c`), backed directly by
/// `sift_f2_l0::delvec_codec::dv_base_crc`.
///
/// # Safety
/// `bytes` must hold `base_len` readable bytes (`base_len >= 72`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvd_base_crc(bytes: *const c_char, base_len: u32) -> u32 {
    if bytes.is_null() || (base_len as usize) < SIFT_DV_HDR_SIZE {
        return 0;
    }
    // SAFETY: caller guarantees `bytes` holds `base_len` readable bytes.
    let buf = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), base_len as usize) };
    dv_base_crc(buf, base_len as usize).unwrap_or(0)
}

/// Validates a `DV20` stream header, delta tail offset, v2 coverage, CRC32C, and identity
/// (replacing `sift_dvd_check_stream` in `delvec_v2.c`), backed by `sift_f2_l0::delvec_codec`.
///
/// # Safety
/// `bytes` must hold `len` readable bytes; `base_len` must be a valid writable `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dvd_check_stream(
    bytes: *const c_char,
    len: u32,
    part_gen: u64,
    dv_gen: u64,
    base_len: *mut u32,
) -> *const c_char {
    if bytes.is_null() || base_len.is_null() || (len as usize) < SIFT_DV_HDR_SIZE {
        return c"the deletion vector has the wrong magic or size".as_ptr();
    }
    // SAFETY: caller guarantees `bytes` holds `len` readable bytes.
    let buf = unsafe { slice::from_raw_parts(bytes.cast::<u8>(), len as usize) };
    let Ok(hdr) = DvHeader::decode(buf) else {
        return c"the deletion vector has the wrong magic or size".as_ptr();
    };
    if hdr.magic != SIFT_DV_MAGIC || !hdr.version_ok() || hdr.stream_len != len {
        return c"the deletion vector has the wrong magic or size".as_ptr();
    }
    let tail = (hdr.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;
    if tail && ((hdr.pad as usize) < SIFT_DV_HDR_SIZE || hdr.pad > len || (hdr.pad & 3) != 0) {
        return c"the delta tail of the deletion vector starts outside it".as_ptr();
    }
    let blen = if tail { hdr.pad } else { len };
    // SAFETY: caller guarantees `base_len` is writable.
    unsafe { *base_len = blen };
    let mut ent_off = SIFT_DV_HDR_SIZE as u32;
    // SAFETY: `bytes` holds `len >= blen` readable bytes.
    let cwhy = unsafe { sift_dv_cov_check_stream(bytes, blen, &mut ent_off) };
    if !cwhy.is_null() {
        return cwhy;
    }
    let expect_crc = if tail {
        dv_base_crc(buf, blen as usize).unwrap_or(0)
    } else {
        crc32c(&buf[12..])
    };
    if hdr.crc32c != expect_crc {
        return c"the deletion vector has the wrong checksum".as_ptr();
    }
    let entries_end =
        u64::from(ent_off) + u64::from(hdr.ndirty_granules) * (SIFT_DV_ENTRY_SIZE as u64);
    if hdr.part_gen != part_gen || hdr.dv_gen != dv_gen || entries_end > u64::from(blen) {
        return c"the deletion vector belongs to another part or generation".as_ptr();
    }
    core::ptr::null()
}

/// Live C-ABI replacement for `sift_l0_slab_sum_ok` (`src/col/f2/l0/slab.c`),
/// backed directly by `sift_f2_l0::l0_wire::l0_slab_sum_ok`.
///
/// # Safety
/// `page` must point to a valid `SIFT_RS_BLCKSZ` (8192) byte page image.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_l0_slab_sum_ok(page: *const c_void, allow_dir: bool) -> bool {
    if page.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `page` is an 8192-byte PostgreSQL page image.
    let img = unsafe { &*page.cast::<[u8; SIFT_RS_BLCKSZ]>() };
    l0_slab_sum_ok(img, allow_dir)
}
