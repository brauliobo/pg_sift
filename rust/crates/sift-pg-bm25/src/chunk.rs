use super::{
    SIFT_CT_ARRAY, SIFT_CT_AUTO, SIFT_CT_PACKED, SIFT_GRP_BYTES, SIFT_MAX_W, active_kernels, ld32,
};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_char, c_int};
use core::{ptr, slice};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_bm25::bitmap::{
    ContainerType, chunk_check_cstr, chunk_count, chunk_decode_array_into, chunk_encode_with_scan,
    chunk_offsets, chunk_pagemask, chunk_width, decode_keylist_cstr, pages_count,
};
use sift_pg_core::bm25::simd::{SIFT_VEC_PRED_AND, SIFT_VEC_PRED_OR, SiftGrp};
const SIFT_VEC_PRED_ANDNOT: c_int = 2;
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_count(g: *const SiftGrp) -> u64 {
    unsafe {
        let gr = &*g;
        if gr.n != 0 {
            u64::from(gr.n)
        } else {
            (active_kernels().count_mask)(g, ptr::null())
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_count_mask(g: *const SiftGrp, mask: *const u64) -> u64 {
    unsafe { (active_kernels().count_mask)(g, mask) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_tids(g: *const SiftGrp, mask: *const u64, out: *mut u64) -> u32 {
    unsafe { (active_kernels().tids)(g, mask, out) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_and_count(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { (active_kernels().and_count)(a, b) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_grp_ranks(
    src: *const SiftGrp,
    sub: *const SiftGrp,
    rank: *mut u32,
) -> u32 {
    unsafe { (active_kernels().ranks)(src, sub, rank) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_and(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VEC_PRED_AND) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_or(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VEC_PRED_OR) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_andnot(o: *mut u64, a: *const u64, b: *const u64, np: usize) {
    unsafe { (active_kernels().vop)(o, a, b, np * SIFT_OFFMASK_WORDS, SIFT_VEC_PRED_ANDNOT) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_offmask_popcount(a: *const u64, np: usize) -> u64 {
    unsafe { (active_kernels().popcount)(a.cast::<u8>(), np * SIFT_OFFMASK_WORDS * 8) }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_chunk_bound(npages: u32) -> usize {
    4 + 32 + (npages as usize) * (SIFT_MAX_W as usize)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_count(chunk: *const u8) -> u32 {
    if chunk.is_null() {
        return 0;
    }
    chunk_count(unsafe { opt_slice(chunk, 4) })
}
pub fn sift_chunk_width(chunk: &[u8]) -> u32 {
    chunk_width(chunk) as u32
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_check(chunk: *const u8, len: u32) -> *const c_char {
    let data = unsafe { opt_slice(chunk, len as usize) };
    chunk_check_cstr(data).map_or(ptr::null(), |m| m.as_ptr())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_encode(
    pm: *const u64,
    om: *const u64,
    ctype: c_int,
    out: *mut u8,
) -> usize {
    unsafe {
        let pm_arr: [u64; 4] = [*pm, *pm.add(1), *pm.add(2), *pm.add(3)];
        let np = pages_count(&pm_arr);
        let (mut count, mut maxbit) = (0u32, 0u32);
        (active_kernels().om_scan)(om, np * SIFT_OFFMASK_WORDS as u32, &mut count, &mut maxbit);
        let om_slice = opt_slice(om, (np as usize) * SIFT_OFFMASK_WORDS);
        let ct = ctype_from_c(ctype);
        let size = chunk_encode_with_scan(&pm_arr, om_slice, count, maxbit, ct, None);
        if out.is_null() {
            return size;
        }
        let dst = slice::from_raw_parts_mut(out, size);
        chunk_encode_with_scan(&pm_arr, om_slice, count, maxbit, ct, Some(dst))
    }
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
    if w <= 32 {
        (e >> 8, e & 0xff)
    } else {
        (e >> 16, e & 0xffff)
    }
}
#[inline]
unsafe fn checked_chunk_bytes(chunk: *const u8) -> usize {
    unsafe {
        let h = ld32(chunk);
        let n = (h >> 8) as usize;
        let w = (h & 0x7f) as usize;
        if (h & 0x80) == 0 {
            let pm = chunk_pagemask(slice::from_raw_parts(chunk, 36));
            36 + (pages_count(&pm) as usize) * w
        } else {
            let es = if w <= 32 { 2usize } else { 4usize };
            4 + n * es
        }
    }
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
            let pages = chunk_pagemask(slice::from_raw_parts(chunk, 36));
            *g = SiftGrp {
                gid,
                w,
                base: 0,
                n,
                pages,
                off: chunk.add(36),
            };
            return;
        }
        let es = if w <= 32 { 2usize } else { 4usize };
        let (entries, dst_buf) = (
            opt_slice(chunk.add(4), (n as usize) * es),
            opt_slice_mut(buf, SIFT_GRP_BYTES),
        );
        let mut pages = [0u64; 4];
        if let Err(msg) = chunk_decode_array_into(entries, n, w as usize, &mut pages, dst_buf) {
            *err_out = msg.as_ptr();
            return;
        }
        *g = SiftGrp {
            gid,
            w,
            base: 0,
            n,
            pages,
            off: buf,
        };
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_pagemask(chunk: *const u8, pm: *mut u64) {
    unsafe {
        if chunk.is_null() || pm.is_null() {
            return;
        }
        let data = opt_slice(chunk, checked_chunk_bytes(chunk));
        let out = chunk_pagemask(data);
        sift_pg_base::guard::write_slice(pm, &out);
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_chunk_offsets(
    chunk: *const u8,
    sel: *const u64,
    om: *mut u64,
) -> u32 {
    unsafe {
        if chunk.is_null() || sel.is_null() || om.is_null() {
            return 0;
        }
        let (data, sel_arr) = (
            opt_slice(chunk, checked_chunk_bytes(chunk)),
            [*sel, *sel.add(1), *sel.add(2), *sel.add(3)],
        );
        let pm = chunk_pagemask(data);
        let max_np: usize = pm
            .iter()
            .zip(sel_arr.iter())
            .map(|(&p, &s)| (p & s).count_ones() as usize)
            .sum();
        if max_np == 0 {
            return 0;
        }
        let om_slice = opt_slice_mut(om, max_np * SIFT_OFFMASK_WORDS);
        chunk_offsets(data, &sel_arr, om_slice) as u32
    }
}
pub unsafe fn sift_rs_keylist_decode(
    blob: &[u8],

    out: *mut u64,
    err_out: &mut *const c_char,
) -> u32 {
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
            slice::from_raw_parts_mut(out, tids.len()).copy_from_slice(&tids);
        }
        tids.len() as u32
    }
}
