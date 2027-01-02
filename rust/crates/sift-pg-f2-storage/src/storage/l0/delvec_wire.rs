use core::ffi::{CStr, c_char};
use core::ops::Range;
pub use sift_f2_l0::delvec::DvHeader;
use sift_f2_l0::delvec::{
    DvCoverage, SIFT_DV_COV_SIZE, SIFT_DV_ENTRY_SIZE, SIFT_DV_FLAG_DELTA_TAIL, SIFT_DV_HDR_SIZE, SIFT_DV_MAGIC,
};
use sift_f2_l0::delvec_codec::{check_v2_coverage, dv_base_crc};
use sift_f2_wire::page::crc32c;
use sift_host::pg_consts_shared::SIFT_DV_FLAG_ALL_SETTLED;
pub fn sift_dv_cov_check_stream(buf: &[u8]) -> Result<usize, &'static CStr> {
    let Ok(hdr) = DvHeader::decode(buf) else {
        return Err(c"the v2 deletion vector is too short for its coverage header");
    };
    if !hdr.is_v2() {
        return Ok(SIFT_DV_HDR_SIZE);
    }
    if buf.len() < SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE {
        return Err(c"the v2 deletion vector is too short for its coverage header");
    }
    let Ok(cov) = DvCoverage::decode(&buf[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE]) else {
        return Err(c"the v2 deletion vector is too short for its coverage header");
    };
    let expect_nwords = u64::from(hdr.ngranules).div_ceil(64);
    let expect_off = (SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE) as u64 + expect_nwords * 8;
    if cov.coverage_flags != 0 || u64::from(cov.nwords) != expect_nwords || u64::from(cov.entries_off) != expect_off {
        return Err(c"the v2 deletion vector coverage header does not match its granule count");
    }
    if expect_off > buf.len() as u64 {
        return Err(c"the v2 deletion vector coverage bitmap lies outside the base stream");
    }
    match check_v2_coverage(buf, buf.len()) {
        Ok((off, _)) => Ok(off),
        Err(_) => Err(c"the v2 deletion vector coverage bitmap checksum does not match"),
    }
}
pub unsafe extern "C" fn sift_dvd_base_crc(bytes: *const c_char, base_len: u32) -> u32 {
    if bytes.is_null() || (base_len as usize) < SIFT_DV_HDR_SIZE {
        return 0;
    }
    unsafe {
        let buf = sift_pg_base::guard::opt_slice(bytes.cast::<u8>(), base_len as usize);
        dv_base_crc(buf, base_len as usize).unwrap_or_else(|e| crate::storage::common::raise_sift_err(e))
    }
}
pub fn sift_dvd_check_stream(buf: &[u8], part_gen: u64, dv_gen: u64) -> Result<(usize, usize), &'static CStr> {
    let Ok(hdr) = DvHeader::decode(buf) else {
        return Err(c"the deletion vector has the wrong magic or size");
    };
    if hdr.magic != SIFT_DV_MAGIC || !hdr.version_ok() || hdr.stream_len as usize != buf.len() {
        return Err(c"the deletion vector has the wrong magic or size");
    }
    let tail = (hdr.flags & SIFT_DV_FLAG_DELTA_TAIL) != 0;
    if tail && ((hdr.pad as usize) < SIFT_DV_HDR_SIZE || hdr.pad > hdr.stream_len || (hdr.pad & 3) != 0) {
        return Err(c"the delta tail of the deletion vector starts outside it");
    }
    let blen = if tail { hdr.pad } else { hdr.stream_len };
    let ent_off = sift_dv_cov_check_stream(&buf[..blen as usize])?;
    let expect_crc = if tail {
        dv_base_crc(buf, blen as usize).map_err(|_| c"the deletion vector has the wrong checksum")?
    } else {
        crc32c(&buf[12..])
    };
    if hdr.crc32c != expect_crc {
        return Err(c"the deletion vector has the wrong checksum");
    }
    let entries_end = ent_off as u64 + u64::from(hdr.ndirty_granules) * (SIFT_DV_ENTRY_SIZE as u64);
    if hdr.part_gen != part_gen || hdr.dv_gen != dv_gen || entries_end > u64::from(blen) {
        return Err(c"the deletion vector belongs to another part or generation");
    }
    Ok((blen as usize, ent_off))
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
    let (_, entries_off) = sift_dvd_check_stream(list, part_gen, header.dv_gen).ok()?;
    let (entries, _) = list[entries_off..].as_chunks::<SIFT_DV_ENTRY_SIZE>();
    let dead = |entry: &[u8; SIFT_DV_ENTRY_SIZE]| {
        let granule = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
        if granules.contains(&granule) { u64::from(u16::from_le_bytes([entry[6], entry[7]])) } else { 0 }
    };
    Some(entries[..header.ndirty_granules as usize].iter().map(dead).sum())
}
