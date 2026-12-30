#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::bm25::simd::{
    SiftGrp, SiftKernels, andnot_wide_gen, ef_rank_inline, grp_and_count_inline, grp_and2_inline, grp_andnot_inline,
    grp_count_mask_inline, grp_or2_inline, grp_ranks_inline, grp_tids_inline, ld8, nbits64, om_scan_tail, or_wide_gen,
    popcount_words_inline, st8,
};
use core::arch::x86_64::*;
use core::ffi::c_int;
#[inline(always)]
unsafe fn and_wide_inline_avx2(d: *mut u8, a: *const u8, b: *const u8, w: u32) -> bool {
    unsafe {
        let mut acc = _mm256_setzero_si256();
        let mut q = 0u32;
        while q + 32 <= w {
            let x = _mm256_and_si256(
                _mm256_loadu_si256(a.add(q as usize).cast()),
                _mm256_loadu_si256(b.add(q as usize).cast()),
            );
            _mm256_storeu_si256(d.add(q as usize).cast(), x);
            acc = _mm256_or_si256(acc, x);
            q += 32;
        }
        if q + 16 <= w {
            let x = _mm_and_si128(_mm_loadu_si128(a.add(q as usize).cast()), _mm_loadu_si128(b.add(q as usize).cast()));
            _mm_storeu_si128(d.add(q as usize).cast(), x);
            acc = _mm256_or_si256(acc, _mm256_castsi128_si256(x));
            q += 16;
        }
        let mut t = 0u64;
        if q < w {
            t = ld8(a.add(q as usize)) & ld8(b.add(q as usize));
            st8(d.add(q as usize), t);
        }
        _mm256_testz_si256(acc, acc) == 0 || t != 0
    }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_popcount_avx2(p: *const u8, n: usize) -> u64 {
    unsafe {
        if n < 64 {
            return popcount_words_inline(p, n);
        }
        {
            let lut = _mm256_setr_epi8(
                0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4,
            );
            let low = _mm256_set1_epi8(0x0F);
            let zero = _mm256_setzero_si256();
            let mut acc = _mm256_setzero_si256();
            let mut i = 0usize;
            while i + 32 <= n {
                let v = _mm256_loadu_si256(p.add(i).cast());
                let c = _mm256_add_epi8(
                    _mm256_shuffle_epi8(lut, _mm256_and_si256(v, low)),
                    _mm256_shuffle_epi8(lut, _mm256_and_si256(_mm256_srli_epi16(v, 4), low)),
                );
                acc = _mm256_add_epi64(acc, _mm256_sad_epu8(c, zero));
                i += 32;
            }
            let sum = (_mm256_extract_epi64(acc, 0) as u64)
                .wrapping_add(_mm256_extract_epi64(acc, 1) as u64)
                .wrapping_add(_mm256_extract_epi64(acc, 2) as u64)
                .wrapping_add(_mm256_extract_epi64(acc, 3) as u64);
            sum + popcount_words_inline(p.add(i), n - i)
        }
    }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_and2_avx2(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    unsafe { grp_and2_inline(&*a, &*b, m, o, buf, |d, x, y, w| and_wide_inline_avx2(d, x, y, w)) };
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_or2_avx2(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_or2_inline(&*a, &*b, o, buf, |d, x, wx, y, wy, w| {
            or_wide_gen(d, x, wx, y, wy, w);
        });
    }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_andnot_avx2(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        grp_andnot_inline(&*a, &*b, o, buf, |d, x, y, wy, w| andnot_wide_gen(d, x, y, wy, w));
    }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_and_count_avx2(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe { grp_and_count_inline(&*a, &*b) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_count_mask_avx2(g: *const SiftGrp, m: *const u64) -> u64 {
    unsafe { grp_count_mask_inline(&*g, m, |p, n| bm25_popcount_avx2(p, n)) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_tids_avx2(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    unsafe { grp_tids_inline(&*g, m, out) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_ranks_avx2(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32 {
    unsafe { grp_ranks_inline(&*src, &*sub, rank) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_vop_avx2(o: *mut u64, a: *const u64, b: *const u64, n: usize, op: c_int) {
    unsafe {
        crate::bm25_vop_vec_body!(
            o,
            a,
            b,
            n,
            op,
            4,
            _mm256_loadu_si256,
            _mm256_storeu_si256,
            _mm256_and_si256,
            _mm256_or_si256,
            _mm256_andnot_si256
        );
    }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_ef_rank_avx2(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe { ef_rank_inline(highs, end, h, pos) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_tids_below_avx2(t: *const u64, n: u32, lim: u64) -> u32 {
    if n == 0 || t.is_null() {
        return 0;
    }
    unsafe { sift_simd::bm25::tids_below_avx2(sift_pg_base::guard::opt_slice(t, n as usize), lim) }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_om_scan_avx2(om: *const u64, nwords: u32, count: *mut u32, maxbit: *mut u32) {
    unsafe {
        let (mut c, mut hi, mut k) = (0u32, 1u32, 0u32);
        while k + 4 <= nwords {
            let v = _mm256_loadu_si256(om.add(k as usize).cast());
            if _mm256_testz_si256(v, v) == 0 {
                for j in 0..4u32 {
                    let w = *om.add((k + j) as usize);
                    if w != 0 {
                        let top = ((k + j) & 7) * 64 + nbits64(w);
                        c += w.count_ones();
                        if top > hi {
                            hi = top;
                        }
                    }
                }
            }
            k += 4;
        }
        om_scan_tail(om, k, nwords, (c, hi), count, maxbit);
    }
}
pub const AVX2_TABLE: SiftKernels = SiftKernels {
    popcount: bm25_popcount_avx2,
    and2: bm25_and2_avx2,
    or2: bm25_or2_avx2,
    andnot: bm25_andnot_avx2,
    and_count: bm25_and_count_avx2,
    count_mask: bm25_count_mask_avx2,
    tids: bm25_tids_avx2,
    ranks: bm25_ranks_avx2,
    vop: bm25_vop_avx2,
    ef_rank: bm25_ef_rank_avx2,
    tids_below: bm25_tids_below_avx2,
    om_scan: bm25_om_scan_avx2,
};
