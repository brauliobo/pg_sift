use crate::host_helpers::write_err;
use crate::types::SIFT_BLKS_PER_SB;
use core::ffi::c_int;
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f1_store::live::{
    check_bounds_header, check_rank_run, check_region_header, fill_rank_page, live2_bounds_cap, region_range,
    unpack_bits,
};
use sift_pg_base::abi::consts::SIFT_SEG_SCOPE;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub const SIFT_LIVE2_BOUND_ENTRY_SIZE: usize = (16 + SIFT_BLKS_PER_SB + 7) & !7;
use sift_pg_base::abi::consts_shared::SIFT_SEG_TOMB;
pub use sift_pg_base::abi::engine::{SiftLive2BoundsHdrC, SiftLive2HeaderDataC};
pub use sift_pg_col::host::types::SiftSegEntryC;
fn report<T>(checked: Result<T, String>, err: Option<&mut SiftErrBuf>) -> Option<T> {
    let err = err.map_or(core::ptr::null_mut(), core::ptr::from_mut);
    checked.map_err(|detail| unsafe { write_err(err, SiftStatus::ErrCorruptIndex, &detail, "", "") }).ok()
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe fn sift_rs_dir_clear_order(segs: *const SiftSegEntryC, nsegs: c_int, order: *mut c_int) -> c_int {
    unsafe { dir_clear_order_rs(opt_slice(segs, nsegs.max(0) as usize), nsegs, order) }
}
pub unsafe fn dir_clear_order_rs(segs: &[SiftSegEntryC], nsegs: c_int, order: *mut c_int) -> c_int {
    unsafe {
        if segs.is_empty() || order.is_null() || nsegs <= 0 {
            return 0;
        }
        let slice = segs;
        let mut n = 0usize;
        for want_scope in [true, false] {
            for (i, seg) in slice.iter().enumerate() {
                if seg.kind != SIFT_SEG_TOMB && ((seg.flags & SIFT_SEG_SCOPE) != 0) == want_scope {
                    order.add(n).write(i as i32);
                    n += 1;
                }
            }
        }
        n as i32
    }
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe fn sift_rs_live_check(npages: u32, nsb: u32, nbits: u64, err: *mut SiftErrBuf) -> SiftStatus {
    report(check_rank_run(npages, nsb, nbits), unsafe { err.as_mut() })
        .map_or(SiftStatus::ErrCorruptIndex, |()| SiftStatus::Ok)
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe fn sift_rs_live_fill_page(page_idx: u32, nsb: u32, nbits: u64, page_data: *mut u8, used_out: *mut u32) {
    let used = fill_rank_page(page_idx, nsb, nbits, unsafe { opt_slice_mut(page_data, SIFT_PAGE_PAYLOAD) });
    unsafe { sift_pg_base::guard::write_opt(used_out, used as u32) };
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe fn sift_rs_live_bits_unpack(raw: *const u8, sh: u32, n: u32, out: *mut u64, nwords: u32) {
    let nraw = (n as usize).div_ceil(64) * 8 + 8;
    let (raw, out) = unsafe { (opt_slice(raw, nraw), opt_slice_mut(out, nwords as usize)) };
    let mut words = unpack_bits(raw, sh, n);
    out.fill_with(|| words.next().unwrap_or(0));
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub fn sift_rs_live2_bounds_cap(nsb: u32, nslots: u32) -> u32 {
    live2_bounds_cap(nsb, nslots)
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe fn sift_rs_live2_header_check(
    h: *const SiftLive2HeaderDataC,
    l_nsb: u32,
    l_npages: u32,
    l_nbits: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if h.is_null() {
        return SiftStatus::ErrCorruptIndex;
    }
    let checked = check_region_header(unsafe { &*h }, l_npages, l_nsb, l_nbits);
    report(checked, unsafe { err.as_mut() }).map_or(SiftStatus::ErrCorruptIndex, |()| SiftStatus::Ok)
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe fn sift_rs_live2_region_check(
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
        let Some(region) = report(region_range(&*h, sbidx, reg0, reg1), err.as_mut()) else {
            return SiftStatus::ErrCorruptIndex;
        };
        sift_pg_base::guard::write_opt(start_out, region.start);
        sift_pg_base::guard::write_opt(len_out, region.end - region.start);
        SiftStatus::Ok
    }
}
#[cfg_attr(not(feature = "host-pg"), unsafe(no_mangle))]
pub unsafe fn sift_rs_live2_bounds_hdr_check(
    bh: *const SiftLive2BoundsHdrC,
    off: u64,
    written: u64,
    npages: u32,
    err: *mut SiftErrBuf,
) -> c_int {
    if bh.is_null() {
        return 0;
    }
    let checked = check_bounds_header(unsafe { &*bh }, SIFT_LIVE2_BOUND_ENTRY_SIZE, off, written, npages);
    report(checked, unsafe { err.as_mut() }).map_or(-1, c_int::from)
}
