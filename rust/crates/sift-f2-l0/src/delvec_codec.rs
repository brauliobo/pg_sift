//! Wire encoding, decoding, v2 coverage checks, base CRC32C, and delta-tail
//! append/fold for `DV20` ver 1/2 deletion vectors (`src/col/f2/del/delvec_{v2,delta,write}.c`).

use sift_f2_wire::page::crc32c;
use sift_host::SiftError;

use crate::delvec::{DvCoverage, DvHeader, SIFT_DV_COV_SIZE, SIFT_DV_HDR_SIZE, corrupt};
use crate::wire::read_u64;

/// Validates v2 coverage header & bitmap CRC32C (`sift_dv_cov_check_stream`).
/// Returns `(entries_off, optional_coverage_bitmap_words)`.
pub fn check_v2_coverage(
    bytes: &[u8],
    base_len: usize,
) -> Result<(usize, Option<Vec<u64>>), SiftError> {
    let hdr = DvHeader::decode(bytes)?;
    if !hdr.is_v2() {
        return Ok((SIFT_DV_HDR_SIZE, None));
    }
    if base_len < SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE {
        return Err(corrupt("v2 deletion vector too short for coverage header"));
    }
    let cov = DvCoverage::decode(&bytes[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE])?;
    let expect_nwords = hdr.ngranules.div_ceil(64);
    let bitmap_bytes = (expect_nwords as usize) * 8;
    let expect_off = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE + bitmap_bytes;
    if cov.coverage_flags != 0
        || cov.nwords != expect_nwords
        || cov.entries_off as usize != expect_off
    {
        return Err(corrupt(
            "v2 deletion vector coverage header does not match granule count",
        ));
    }
    if expect_off > base_len {
        return Err(corrupt(
            "v2 deletion vector coverage bitmap lies outside base stream",
        ));
    }
    let bm_start = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE;
    let bm_slice = &bytes[bm_start..expect_off];
    let crc = if cov.nwords > 0 { crc32c(bm_slice) } else { 0 };
    if crc != cov.bitmap_crc {
        return Err(corrupt("v2 deletion vector coverage bitmap CRC mismatch"));
    }
    let mut words = Vec::with_capacity(cov.nwords as usize);
    for w in 0..cov.nwords as usize {
        words.push(read_u64(bm_slice, w * 8)?);
    }
    Ok((expect_off, Some(words)))
}

/// Computes `sift_dvd_base_crc`: CRC32C of `bytes[12..base_len]` with delta-mutable
/// header fields and v2 coverage bitmap zeroed.
pub fn dv_base_crc(bytes: &[u8], base_len: usize) -> Result<u32, SiftError> {
    if base_len < SIFT_DV_HDR_SIZE || base_len > bytes.len() {
        return Err(corrupt("invalid base_len for dv_base_crc"));
    }
    let mut tmp = bytes[..base_len].to_vec();
    tmp[32..48].fill(0);
    tmp[48..56].fill(0);
    tmp[60..64].fill(0);
    tmp[68..72].fill(0);
    let hdr = DvHeader::decode(&tmp)?;
    if hdr.is_v2() && base_len >= SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE {
        let cov = DvCoverage::decode(&tmp[SIFT_DV_HDR_SIZE..SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE])?;
        tmp[SIFT_DV_HDR_SIZE + 4..SIFT_DV_HDR_SIZE + 8].fill(0);
        let bm_start = SIFT_DV_HDR_SIZE + SIFT_DV_COV_SIZE;
        let bm_end = bm_start.saturating_add((cov.nwords as usize) * 8);
        if bm_end <= base_len {
            tmp[bm_start..bm_end].fill(0);
        }
    }
    Ok(crc32c(&tmp[12..base_len]))
}
