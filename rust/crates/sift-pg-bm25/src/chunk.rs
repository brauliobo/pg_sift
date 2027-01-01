use super::{SIFT_CT_ARRAY, SIFT_CT_AUTO, SIFT_CT_PACKED, SIFT_GRP_BYTES, active_kernels, ld32};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::seg_abi::GroupPages;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::bitmap::{
    ContainerType, chunk_decode_array_into, chunk_encode_with_scan, chunk_pagemask, decode_keylist_cstr, pages_count,
};
use sift_pg_core::bm25::simd::{SIFT_VEC_PRED_AND, SIFT_VEC_PRED_OR, SiftGrp};
#[inline]
pub(crate) const fn ctype_from_c(ctype: c_int) -> ContainerType {
    match ctype {
        SIFT_CT_AUTO => ContainerType::Auto,
        SIFT_CT_ARRAY => ContainerType::Array,
        SIFT_CT_PACKED => ContainerType::Packed,
        _ => ContainerType::Bitmap,
    }
}
pub(crate) unsafe fn sift_popcount(p: *const u8, n: usize) -> u64 {
    unsafe { (active_kernels().popcount)(p, n) }
}
pub unsafe fn sift_grp_count(g: *const SiftGrp) -> u64 {
    unsafe {
        let gr = &*g;
        if gr.n != 0 { u64::from(gr.n) } else { (active_kernels().count_mask)(g, ptr::null()) }
    }
}
pub unsafe fn sift_grp_count_mask(g: *const SiftGrp, mask: *const u64) -> u64 {
    unsafe { (active_kernels().count_mask)(g, mask) }
}
pub unsafe fn sift_grp_tids(g: *const SiftGrp, mask: *const u64, out: *mut u64) -> u32 {
    unsafe { (active_kernels().tids)(g, mask, out) }
}
pub unsafe fn sift_grp_and_count(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { (active_kernels().and_count)(a, b) }
}
pub unsafe fn sift_offmask_and(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VEC_PRED_AND) };
}
pub unsafe fn sift_offmask_or(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VEC_PRED_OR) };
}
/// The chunk of the pages in `pm`, whose offset masks are `om`, in the smallest container.
pub fn encode_chunk(pm: &GroupPages, om: &[u64]) -> Vec<u8> {
    let om = &om[..pages_count(pm) as usize * SIFT_OFFMASK_WORDS];
    let (mut count, mut maxbit) = (0u32, 0u32);
    // SAFETY: the kernel reads the words of `om`.
    unsafe { (active_kernels().om_scan)(om.as_ptr(), om.len() as u32, &mut count, &mut maxbit) };
    let mut chunk = vec![0u8; chunk_encode_with_scan(pm, om, count, maxbit, ContainerType::Auto, None)];
    chunk_encode_with_scan(pm, om, count, maxbit, ContainerType::Auto, Some(&mut chunk));
    chunk
}
#[inline]
pub(crate) unsafe fn read_array_entry(p: *const u8, w: u32, k: u32) -> (u32, u32) {
    let e = unsafe {
        if w <= 32 {
            u32::from(*p.add(2 * k as usize)) | (u32::from(*p.add(2 * k as usize + 1)) << 8)
        } else {
            ld32(p.add(4 * k as usize))
        }
    };
    if w <= 32 { (e >> 8, e & 0xff) } else { (e >> 16, e & 0xffff) }
}
pub unsafe fn sift_rs_chunk_grp(
    chunk: *const u8,
    gid: u32,
    g: *mut SiftGrp,
    buf: *mut u8,
    err_out: &mut *const c_char,
) {
    unsafe {
        *err_out = ptr::null();
        let h = ld32(chunk);
        let w = h & 0x7f;
        let n = h >> 8;
        if (h & 0x80) == 0 {
            let pages = chunk_pagemask(opt_slice(chunk, 36));
            *g = SiftGrp { gid, w, base: 0, n, pages, off: chunk.add(36) };
            return;
        }
        let es = if w <= 32 { 2usize } else { 4usize };
        let (entries, dst_buf) = (opt_slice(chunk.add(4), (n as usize) * es), opt_slice_mut(buf, SIFT_GRP_BYTES));
        let mut pages = GroupPages::default();
        if let Err(msg) = chunk_decode_array_into(entries, n, w as usize, &mut pages, dst_buf) {
            *err_out = msg.as_ptr();
            return;
        }
        *g = SiftGrp { gid, w, base: 0, n, pages, off: buf };
    }
}
pub unsafe fn sift_rs_keylist_decode(blob: &[u8], out: *mut u64, err_out: &mut *const c_char) -> u32 {
    unsafe {
        *err_out = ptr::null();
        let data = blob;
        let tids = match decode_keylist_cstr(data) {
            Ok(v) => v,
            Err(msg) => {
                *err_out = msg.as_ptr();
                return 0;
            }
        };
        if !tids.is_empty() && !out.is_null() {
            opt_slice_mut(out, tids.len()).copy_from_slice(&tids);
        }
        tids.len() as u32
    }
}
