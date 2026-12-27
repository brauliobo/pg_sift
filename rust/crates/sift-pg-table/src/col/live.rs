use crate::host_helpers::write_err;
use crate::types::SIFT_BLKS_PER_SB;
use core::ffi::c_int;
use sift_abi::align::align8_u64;
use sift_abi::bytes::u64_at;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_FIELDS;
use sift_f1_store::live::{SIFT_LIVE2_BOUNDS_MAGIC, SIFT_LIVE2_BOUNDS_MAX};
use sift_pg_base::abi::consts::SIFT_SEG_SCOPE;
pub const SIFT_LIVE2_BOUND_ENTRY_SIZE: usize = (16 + SIFT_BLKS_PER_SB + 7) & !7;
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_SEG_TOMB;
pub use sift_pg_base::abi::engine::{SiftLive2BoundsHdrC, SiftLive2HeaderDataC};
pub use sift_pg_col::host::types::SiftSegEntryC;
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
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_dir_clear_order(
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    order: *mut c_int,
) -> c_int {
    unsafe { dir_clear_order_rs(segs, nsegs, order) }
}
pub unsafe fn dir_clear_order_rs(
    segs: *const SiftSegEntryC,
    nsegs: c_int,
    order: *mut c_int,
) -> c_int {
    unsafe {
        if segs.is_null() || order.is_null() || nsegs <= 0 {
            return 0;
        }
        let slice = core::slice::from_raw_parts(segs, nsegs as usize);
        let mut n = 0usize;
        for want_scope in [true, false] {
            for (i, seg) in slice.iter().enumerate() {
                if seg.kind != SIFT_SEG_TOMB && ((seg.flags & SIFT_SEG_SCOPE) != 0) == want_scope {
                    *order.add(n) = i as c_int;
                    n += 1;
                }
            }
        }
        n as c_int
    }
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live_check(
    npages: u32,
    nsb: u32,
    nbits: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    live_check_rs(npages, nsb, nbits, err)
}
pub fn live_check_rs(npages: u32, nsb: u32, nbits: u64, err: *mut SiftErrBuf) -> SiftStatus {
    let total = live_start(nsb) + nbits.div_ceil(8);
    if npages == 0 || total > u64::from(npages) * (SIFT_PAGE_PAYLOAD as u64) {
        let msg =
            format!("{npages} LIVE pages cannot hold {nsb} dirty bits and {nbits} liveness bits.");
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return SiftStatus::ErrCorruptIndex;
    }
    SiftStatus::Ok
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live_fill_page(
    page_idx: u32,
    nsb: u32,
    nbits: u64,
    page_data: *mut u8,
    used_out: *mut u32,
) {
    unsafe { live_fill_page_rs(page_idx, nsb, nbits, page_data, used_out) };
}
pub unsafe fn live_fill_page_rs(
    page_idx: u32,
    nsb: u32,
    nbits: u64,
    page_data: *mut u8,
    used_out: *mut u32,
) {
    unsafe {
        let start = live_start(nsb);
        let total = start + nbits.div_ceil(8);
        let lo = u64::from(page_idx) * (SIFT_PAGE_PAYLOAD as u64);
        let hi = (lo + (SIFT_PAGE_PAYLOAD as u64)).min(total);
        let used = (hi - lo) as usize;
        sift_pg_base::guard::write_opt(used_out, used as u32);
        if page_data.is_null() {
            return;
        }
        let dst = core::slice::from_raw_parts_mut(page_data, used);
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
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe extern "C" fn sift_rs_live_bits_unpack(
    raw: *const u8,
    sh: u32,
    n: u32,
    out: *mut u64,
    nwords: u32,
) {
    unsafe { live_bits_unpack_rs(raw, sh, n, out, nwords) };
}
pub unsafe fn live_bits_unpack_rs(raw: *const u8, sh: u32, n: u32, out: *mut u64, nwords: u32) {
    unsafe {
        if out.is_null() {
            return;
        }
        let dst = core::slice::from_raw_parts_mut(out, nwords as usize);
        dst.fill(0);
        if n == 0 || raw.is_null() {
            return;
        }
        let nw = (n as usize).div_ceil(64);
        let src = core::slice::from_raw_parts(raw, nw * 8 + 8);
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
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub extern "C" fn sift_rs_live2_bounds_cap(nsb: u32, nslots: u32) -> u32 {
    live2_bounds_cap_rs(nsb, nslots)
}
pub use sift_f1_store::live::live2_bounds_cap as live2_bounds_cap_rs;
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
    live2_header_check_rs(unsafe { &*h }, l_nsb, l_npages, l_nbits, err)
}
pub fn live2_header_check_rs(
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
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return SiftStatus::ErrCorruptIndex;
    }
    SiftStatus::Ok
}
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
    unsafe {
        if h.is_null() {
            return SiftStatus::ErrCorruptIndex;
        }
        let (mut start, mut len) = (0u64, 0u64);
        let st = live2_region_check_rs(&*h, sbidx, reg0, reg1, &mut start, &mut len, err);
        if st.is_ok() {
            sift_pg_base::guard::write_opt(start_out, start);
            sift_pg_base::guard::write_opt(len_out, len);
        }
        st
    }
}
pub fn live2_region_check_rs(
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
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return SiftStatus::ErrCorruptIndex;
    }
    *start_out = hr.rows_off + reg0;
    *len_out = reg1 - reg0;
    SiftStatus::Ok
}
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
    live2_bounds_hdr_check_rs(unsafe { &*bh }, off, written, npages, err)
}
pub fn live2_bounds_hdr_check_rs(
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
        unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &msg, "", "") };
        return -1;
    }
    1
}
