use crate::bm25::simd::{SIFT_VEC_PRED_AND, SIFT_VEC_PRED_OR, nbits64};
use core::ffi::c_int;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
#[inline(always)]
pub(crate) unsafe fn om_scan_tail(
    om: *const u64,
    k: u32,
    nwords: u32,
    (mut c, mut hi): (u32, u32),
    count: *mut u32,
    maxbit: *mut u32,
) {
    unsafe {
        let om_slice = opt_slice(om, nwords as usize);
        for (offset, &w) in om_slice.get(k as usize..).unwrap_or(&[]).iter().enumerate() {
            let idx = k + offset as u32;
            if w != 0 {
                let top = (idx & 7) * 64 + nbits64(w);
                c += w.count_ones();
                if top > hi {
                    hi = top;
                }
            }
        }
        *count = c;
        *maxbit = hi;
    }
}
#[inline(always)]
pub(crate) unsafe fn vop_tail_inline(o: *mut u64, a: *const u64, b: *const u64, start: usize, n: usize, op: c_int) {
    unsafe {
        let out = opt_slice_mut(o, n);
        let sa = opt_slice(a, n);
        let sb = opt_slice(b, n);
        let iter = out
            .get_mut(start..)
            .unwrap_or(&mut [])
            .iter_mut()
            .zip(sa.get(start..).unwrap_or(&[]))
            .zip(sb.get(start..).unwrap_or(&[]));
        match op {
            SIFT_VEC_PRED_AND => {
                for ((dst, &av), &bv) in iter {
                    *dst = av & bv;
                }
            }
            SIFT_VEC_PRED_OR => {
                for ((dst, &av), &bv) in iter {
                    *dst = av | bv;
                }
            }
            _ => {
                for ((dst, &av), &bv) in iter {
                    *dst = av & !bv;
                }
            }
        }
    }
}
