pub use crate::bm25::seg_abi::CSiftLive;
use crate::common::corrupt_index_err;
use crate::consts::{SIFT_BLCKSZ, SIFT_PAGE_DATA_OFFSET, SIFT_PAGE_PAYLOAD};
use crate::store::shims::{sift_f1c_live_rewrite_page_try, sift_f1c_read_page_raw_try};
use crate::store::store::rel_name;
use sift_abi::bytes::u32_at;
pub use sift_f1_store::live_audit::{
    CSiftLiveAudit, CSiftLiveUnit, LiveWalkState, header_ok_of, live_start, page_bytes_of,
    special_ok,
};
#[inline]
const fn page_bytes(l: &CSiftLive, i: u32) -> u32 {
    page_bytes_of(l.nsb, l.nbits, i)
}
#[inline]
fn header_ok(l: &CSiftLive, i: u32, page: &[u8; SIFT_BLCKSZ]) -> bool {
    header_ok_of(l.nsb, l.nbits, i, page)
}
fn run_live_walk<'a>(
    l: &'a CSiftLive,
    units: &'a [CSiftLiveUnit],
) -> Result<LiveWalkState<'a>, sift_host::SiftError> {
    let mut prev_end = 0u64;
    for (i, u) in units.iter().enumerate() {
        if u.sbidx >= l.nsb || u.rank_base + u64::from(u.nrows) > l.nbits {
            return Err(corrupt_index_err(
                format!(
                    "sift index \"{}\" segment {} is corrupted",
                    rel_name(l.index),
                    l.seg_gen
                ),
                format!(
                    "Unit {i} of the segment (rows {} to {} of {}, superblock {} of {}) lies outside its liveness run.",
                    u.rank_base,
                    u.rank_base + u64::from(u.nrows),
                    l.nbits,
                    u.sbidx,
                    l.nsb
                ),
            ));
        }
        if u.rank_base < prev_end {
            return Err(corrupt_index_err(
                format!(
                    "sift index \"{}\" segment {} is corrupted",
                    rel_name(l.index),
                    l.seg_gen
                ),
                format!(
                    "Unit {i} of the segment starts at row {}, inside the unit before it.",
                    u.rank_base
                ),
            ));
        }
        prev_end = u.rank_base + u64::from(u.nrows);
    }
    let mut w = LiveWalkState::new(l.nsb, l.nbits, units);
    let mut page = [0u8; SIFT_BLCKSZ];
    for i in 0..l.npages {
        let blk = l.first + i;
        let nbytes = page_bytes(l, i);
        unsafe { sift_f1c_read_page_raw_try(l.index, blk, page.as_mut_ptr()) }?;
        let h_ok = header_ok(l, i, &page);
        let s_ok = special_ok(&page, l.seg_gen);
        if !h_ok && !s_ok {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::CorruptIndex {
                    msg: format!(
                        "sift index \"{}\" segment {} is corrupted",
                        rel_name(l.index),
                        l.seg_gen
                    ),
                    detail: format!(
                        "Liveness block {blk} has neither the header nor the special space of a liveness page."
                    ),
                },
            ));
        }
        if !h_ok || !s_ok {
            if w.audit.pages_damaged == 0 {
                w.audit.first_damaged = blk;
            }
            w.audit.pages_damaged += 1;
        }
        let payload = &page[SIFT_PAGE_DATA_OFFSET..SIFT_PAGE_DATA_OFFSET + nbytes as usize];
        if i == 0 {
            w.audit.ndead_header = u64::from(u32_at(payload, 4));
        }
        w.walk_page(i, payload, nbytes);
    }
    w.finish();
    Ok(w)
}
pub unsafe fn sift_rs_f1_live_audit(
    l: *const CSiftLive,
    units: &[CSiftLiveUnit],

    a_out: *mut CSiftLiveAudit,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (lv, us) = (&*l, units);
        let w = run_live_walk(lv, us)?;
        *a_out = w.audit;
        Ok(())
    }
}
pub unsafe fn sift_rs_f1_live_repair(
    l: *const CSiftLive,
    units: &[CSiftLiveUnit],

    a_out: *mut CSiftLiveAudit,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (lv, us) = (&*l, units);
        let mut w = run_live_walk(lv, us)?;
        let s = live_start(lv.nsb) as u64;
        for i in 0..lv.npages {
            let nbytes = page_bytes(lv, i);
            let p0 = i as u64 * (SIFT_PAGE_PAYLOAD as u64);
            let (h_ptr, h_len) = if p0 < s {
                let len = u64::from(nbytes).min(s - p0) as usize;
                (w.head.as_ptr().add(p0 as usize), len)
            } else {
                (core::ptr::null(), 0)
            };
            let written = sift_f1c_live_rewrite_page_try(
                lv.index,
                lv.first + i,
                lv.seg_gen,
                nbytes,
                h_ptr,
                h_len,
            )?;
            if written {
                w.audit.pages_written += 1;
            }
        }
        *a_out = w.audit;
        Ok(())
    }
}
