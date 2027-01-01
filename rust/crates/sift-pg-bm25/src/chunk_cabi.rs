//! C entry points that tools/codec and the bm25 fuzzer still call. Product code uses the safe Rust APIs.

use crate::chunk::{
    ctype_from_c, sift_grp_and_count as grp_and_count, sift_grp_count as grp_count,
    sift_grp_count_mask as grp_count_mask, sift_grp_tids as grp_tids, sift_offmask_and as off_and,
};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::{active_kernels, ld32};
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::bitmap::{chunk_check_cstr, chunk_encode_with_scan, chunk_offsets, chunk_pagemask, pages_count};
use sift_pg_core::bm25::simd::SiftGrp;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_count(g: *const SiftGrp) -> u64 {
    unsafe { grp_count(g) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_count_mask(g: *const SiftGrp, mask: *const u64) -> u64 {
    unsafe { grp_count_mask(g, mask) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_tids(g: *const SiftGrp, mask: *const u64, out: *mut u64) -> u32 {
    unsafe { grp_tids(g, mask, out) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_and_count(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { grp_and_count(a, b) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_ranks(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32 {
    unsafe { (active_kernels().ranks)(src, sub, rank) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_and(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    unsafe { off_and(o, a, b, np) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_popcount(a: *const u64, np: usize) -> u64 {
    unsafe { (active_kernels().popcount)(a.cast::<u8>(), np * SIFT_OFFMASK_WORDS * 8) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_check(chunk: *const u8, len: u32) -> *const c_char {
    chunk_check_cstr(unsafe { opt_slice(chunk, len as usize) }).map_or(ptr::null(), |m| m.as_ptr())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_encode(pm: *const u64, om: *const u64, ctype: c_int, out: *mut u8) -> usize {
    unsafe {
        let pm_arr = [*pm, *pm.add(1), *pm.add(2), *pm.add(3)];
        let np = pages_count(&pm_arr);
        let (mut count, mut maxbit) = (0u32, 0u32);
        (active_kernels().om_scan)(om, np * SIFT_OFFMASK_WORDS as u32, &mut count, &mut maxbit);
        let om_slice = opt_slice(om, (np as usize) * SIFT_OFFMASK_WORDS);
        let ct = ctype_from_c(ctype);
        let size = chunk_encode_with_scan(&pm_arr, om_slice, count, maxbit, ct, None);
        if out.is_null() {
            return size;
        }
        chunk_encode_with_scan(&pm_arr, om_slice, count, maxbit, ct, Some(opt_slice_mut(out, size)))
    }
}
unsafe fn chunk_bytes(chunk: *const u8) -> usize {
    unsafe {
        let h = ld32(chunk);
        let (n, w) = ((h >> 8) as usize, (h & 0x7f) as usize);
        if (h & 0x80) == 0 {
            36 + (pages_count(&chunk_pagemask(opt_slice(chunk, 36))) as usize) * w
        } else {
            4 + n * if w <= 32 { 2 } else { 4 }
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_pagemask(chunk: *const u8, pm: *mut u64) {
    unsafe {
        if chunk.is_null() || pm.is_null() {
            return;
        }
        sift_pg_base::guard::write_slice(pm, &chunk_pagemask(opt_slice(chunk, chunk_bytes(chunk))));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_offsets(chunk: *const u8, sel: *const u64, om: *mut u64) -> u32 {
    unsafe {
        if chunk.is_null() || sel.is_null() || om.is_null() {
            return 0;
        }
        let data = opt_slice(chunk, chunk_bytes(chunk));
        let sel_arr = [*sel, *sel.add(1), *sel.add(2), *sel.add(3)];
        let pm = chunk_pagemask(data);
        let max_np: usize = pm.iter().zip(sel_arr.iter()).map(|(&p, &s)| (p & s).count_ones() as usize).sum();
        if max_np == 0 {
            0
        } else {
            chunk_offsets(data, &sel_arr, opt_slice_mut(om, max_np * SIFT_OFFMASK_WORDS)) as u32
        }
    }
}
