use core::ffi::c_char;
use core::ops::Range;
use sift_abi::SIFT_RS_BLCKSZ;
pub use sift_f2_l0::delvec::DvHeader;
use sift_f2_l0::delvec::{
    DvCoverage, SIFT_DV_COV_SIZE, SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_HDR_SIZE, SIFT_DV_MAGIC,
};
use sift_f2_l0::delvec_codec::{check_v2_coverage, dv_base_crc};
use sift_f2_l0::l0_wire::l0_slab_sum_ok;
use sift_f2_wire::page::crc32c;
use sift_host::pg_consts_shared::SIFT_DV_FLAG_ALL_SETTLED;
pub unsafe fn sift_dv_cov_check_stream(
    bytes: *const c_char,
    base_len: u32,
    entries_off_out: &mut u32,
) -> *const c_char {
    if bytes.is_null() || (base_len as usize) < SIFT_DV_HDR_SIZE {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    }
    let buf = unsafe { sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), base_len as usize) };
    let Ok(hdr) = DvHeader::decode(buf) else {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    };
    if !hdr.is_v2() {
        *entries_off_out = SIFT_DV_HDR_SIZE as u32;
        return core::ptr::null();
    }
    if (base_len as usize) < SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    }
    let Ok(cov) = DvCoverage::decode(&buf[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE]) else {
        return c"the v2 deletion vector is too short for its coverage header".as_ptr();
    };
    let expect_nwords = u64::from(hdr.ngranules).div_ceil(64);
    let expect_off = (SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE) as u64 + expect_nwords * 8;
    if cov.coverage_flags != 0 || u64::from(cov.nwords) != expect_nwords || u64::from(cov.entries_off) != expect_off {
        return c"the v2 deletion vector coverage header does not match its granule count".as_ptr();
    }
    if expect_off > u64::from(base_len) {
        return c"the v2 deletion vector coverage bitmap lies outside the base stream".as_ptr();
    }
    match check_v2_coverage(buf, base_len as usize) {
        Ok((off, _)) => {
            *entries_off_out = off as u32;
            core::ptr::null()
        }
        Err(_) => c"the v2 deletion vector coverage bitmap checksum does not match".as_ptr(),
    }
}
pub unsafe extern "C" fn sift_dvd_base_crc(bytes: *const c_char, base_len: u32) -> u32 {
    if bytes.is_null() || (base_len as usize) < SIFT_DV_HDR_SIZE {
        return 0;
    }
    let buf = unsafe { sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), base_len as usize) };
    dv_base_crc(buf, base_len as usize).unwrap_or(0)
}
pub unsafe fn sift_dvd_check_stream(
    bytes: *const c_char,
    len: u32,
    part_gen: u64,
    dv_gen: u64,
    base_len: &mut u32,
) -> *const c_char {
    unsafe {
        if bytes.is_null() || (len as usize) < SIFT_DV_HDR_SIZE {
            return c"the deletion vector has the wrong magic or size".as_ptr();
        }
        let buf = sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), len as usize);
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
        *base_len = blen;
        let mut ent_off = SIFT_DV_HDR_SIZE as u32;
        let cwhy = sift_dv_cov_check_stream(bytes, blen, &mut ent_off);
        if !cwhy.is_null() {
            return cwhy;
        }
        let expect_crc = if tail { dv_base_crc(buf, blen as usize).unwrap_or(0) } else { crc32c(&buf[12..]) };
        if hdr.crc32c != expect_crc {
            return c"the deletion vector has the wrong checksum".as_ptr();
        }
        let entries_end = u64::from(ent_off) + u64::from(hdr.ndirty_granules) * (SIFT_DV_ENTRY_SIZE as u64);
        if hdr.part_gen != part_gen || hdr.dv_gen != dv_gen || entries_end > u64::from(blen) {
            return c"the deletion vector belongs to another part or generation".as_ptr();
        }
        core::ptr::null()
    }
}
/// How many rows of `granules` a list of deletes names, if it is a settled one of `part_gen` and not after `dv_gen`.
pub fn settled_dead_rows(list: &[u8], part_gen: u64, dv_gen: u64, granules: Range<u32>) -> Option<u64> {
    let header = DvHeader::decode(list).ok()?;
    let settled = header.flags & (SIFT_DV_FLAG_ALL_SETTLED | SIFT_DV_FLAG_DELTA_TAIL) == SIFT_DV_FLAG_ALL_SETTLED;
    let known = header.part_gen == part_gen && (1..=dv_gen).contains(&header.dv_gen);
    if !settled || !known || granules.end > header.ngranules {
        return None;
    }
    if granules == (0..header.ngranules) {
        return Some(header.ndead_total);
    }
    let (bytes, len) = (list.as_ptr().cast(), u32::try_from(list.len()).ok()?);
    let (mut base_len, mut entries_off) = (0, 0);
    // SAFETY: the list has `len` bytes, and the first check sets how many of them the second may read.
    let valid = unsafe {
        sift_dvd_check_stream(bytes, len, part_gen, header.dv_gen, &mut base_len).is_null()
            && sift_dv_cov_check_stream(bytes, base_len, &mut entries_off).is_null()
    };
    let (entries, _) = list[entries_off as usize..].as_chunks::<SIFT_DV_ENTRY_SIZE>();
    let dead = |entry: &[u8; SIFT_DV_ENTRY_SIZE]| {
        let granule = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
        if granules.contains(&granule) { u64::from(u16::from_le_bytes([entry[6], entry[7]])) } else { 0 }
    };
    valid.then(|| entries[..header.ndirty_granules as usize].iter().map(dead).sum())
}
pub unsafe fn sift_l0_slab_sum_ok(page: *const u8, allow_dir: bool) -> bool {
    if page.is_null() {
        return false;
    }
    let img = unsafe { &*page.cast::<[u8; SIFT_RS_BLCKSZ]>() };
    l0_slab_sum_ok(img, allow_dir)
}
