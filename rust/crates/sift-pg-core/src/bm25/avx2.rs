//! x86-64 AVX2 + BMI1/2 + POPCNT BM25 bitmap kernels backing `sift_kern_avx2`,
//! replacing `src/bm25/bitmap/avx2.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::ffi::c_int;
use core::slice;

use crate::bm25::simd::EfPackArgs;
use crate::bm25::simd::GrpScanOut;
use crate::bm25::simd::PostwOut;
use crate::bm25::simd::SIFT_GROUP_PAGES;
use crate::bm25::simd::SIFT_GROUP_SHIFT;
use crate::bm25::simd::SiftGrp;
use crate::bm25::simd::SiftKernels;
use crate::bm25::simd::andnot_wide_gen;
use crate::bm25::simd::ef_rank_inline;
use crate::bm25::simd::finish_postw_stats;
use crate::bm25::simd::grp_and_count_inline;
use crate::bm25::simd::grp_and2_inline;
use crate::bm25::simd::grp_andnot_inline;
use crate::bm25::simd::grp_count_mask_inline;
use crate::bm25::simd::grp_or2_inline;
use crate::bm25::simd::grp_ranks_inline;
use crate::bm25::simd::grp_scan_tail;
use crate::bm25::simd::grp_tids_inline;
use crate::bm25::simd::ld8;
use crate::bm25::simd::max_off_tail;
use crate::bm25::simd::nbits64;
use crate::bm25::simd::om_scan_tail;
use crate::bm25::simd::or_wide_gen;
use crate::bm25::simd::popcount_words_inline;
use crate::bm25::simd::st8;

#[inline(always)]
unsafe fn and_wide_inline_avx2(d: *mut u8, a: *const u8, b: *const u8, w: u32) -> bool {
    // SAFETY: called inside `#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]`.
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
            let x = _mm_and_si128(
                _mm_loadu_si128(a.add(q as usize).cast()),
                _mm_loadu_si128(b.add(q as usize).cast()),
            );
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
    if n < 64 {
        // SAFETY: caller guarantees `p[..n]`.
        return unsafe { popcount_words_inline(p, n) };
    }
    // SAFETY: AVX2 enabled; `i + 32 <= n` keeps loads in bounds.
    unsafe {
        let lut = _mm256_setr_epi8(
            0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2, 3, 3, 4, 0, 1, 1, 2, 1, 2, 2, 3, 1, 2, 2, 3, 2,
            3, 3, 4,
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

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_and2_avx2(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees valid groups and output buffer.
    unsafe {
        grp_and2_inline(a, b, m, o, buf, |d, x, y, w| {
            and_wide_inline_avx2(d, x, y, w)
        })
    };
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_or2_avx2(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees valid groups and output buffer.
    unsafe {
        grp_or2_inline(a, b, o, buf, |d, x, wx, y, wy, w| {
            or_wide_gen(d, x, wx, y, wy, w);
        });
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_andnot_avx2(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees valid groups and output buffer.
    unsafe {
        grp_andnot_inline(a, b, o, buf, |d, x, y, wy, w| {
            andnot_wide_gen(d, x, y, wy, w)
        });
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_and_count_avx2(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees valid groups.
    unsafe { grp_and_count_inline(a, b) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_count_mask_avx2(g: *const SiftGrp, m: *const u64) -> u64 {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees valid group and optional mask.
    unsafe { grp_count_mask_inline(g, m, |p, n| bm25_popcount_avx2(p, n)) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_tids_avx2(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees valid group and output buffer.
    unsafe { grp_tids_inline(g, m, out) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_ranks_avx2(
    src: *const SiftGrp,
    sub: *const SiftGrp,
    rank: *mut u32,
) -> u32 {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees valid groups and rank buffer.
    unsafe { grp_ranks_inline(src, sub, rank) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_vop_avx2(o: *mut u64, a: *const u64, b: *const u64, n: usize, op: c_int) {
    // SAFETY: AVX2 enabled; raw pointers allow aliasing (`o == a` or `o == b`).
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
unsafe extern "C" fn bm25_ef_rank_avx2(
    highs: *const u8,
    end: *const u8,
    h: u64,
    pos: *mut u64,
) -> u64 {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees `highs..end` and writable `pos`.
    unsafe { ef_rank_inline(highs, end, h, pos) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_tids_below_avx2(t: *const u64, n: u32, lim: u64) -> u32 {
    if n == 0 || t.is_null() {
        return 0;
    }
    // SAFETY: AVX2 enabled; caller guarantees `t[..n]`.
    unsafe { sift_simd::bm25::tids_below_avx2(slice::from_raw_parts(t, n as usize), lim) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_max_off_avx2(t: *const u64, n: u32) -> u32 {
    // SAFETY: AVX2 enabled; caller guarantees `t[..n]`.
    unsafe {
        let mask = _mm256_set1_epi64x(0xFFFF);
        let mut vmax = _mm256_set1_epi32(1);
        let mut i = 0u32;
        while i + 4 <= n {
            let v = _mm256_and_si256(_mm256_loadu_si256(t.add(i as usize).cast()), mask);
            vmax = _mm256_max_epu32(vmax, v);
            i += 4;
        }
        let m128 = _mm_max_epu32(
            _mm256_castsi256_si128(vmax),
            _mm256_extracti128_si256(vmax, 1),
        );
        let m128 = _mm_max_epu32(m128, _mm_srli_si128(m128, 8));
        max_off_tail(t, i, n, _mm_cvtsi128_si32(m128) as u32)
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_grp_scan_avx2(
    t: *const u64,
    n: u32,
    gid: u32,
    cnt: *mut u32,
    npages: *mut u32,
    maxoff: *mut u32,
) {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees `t[..n]` and writable outputs.
    unsafe {
        let vgid = _mm256_set1_epi64x(i64::from(gid));
        let m_off = _mm256_set1_epi64x(0xFFFF);
        let m_pg = _mm256_set1_epi64x((SIFT_GROUP_PAGES - 1) as i64);
        let mut vmax = _mm256_setzero_si256();
        let mut prev_pg = _mm256_set1_epi64x(-1);
        let (mut j, mut np) = (0u32, 0u32);
        while j + 4 <= n {
            let v = _mm256_loadu_si256(t.add(j as usize).cast());
            let g = _mm256_srli_epi64(v, 16 + SIFT_GROUP_SHIFT as i32);
            if _mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpeq_epi64(g, vgid))) != 0xF {
                break;
            }
            vmax = _mm256_max_epu32(vmax, _mm256_and_si256(v, m_off));
            let pg = _mm256_and_si256(_mm256_srli_epi64(v, 16), m_pg);
            let shifted = _mm256_blend_epi32(
                _mm256_permute4x64_epi64(pg, 0x93),
                _mm256_permute4x64_epi64(prev_pg, 0xFF),
                0x03,
            );
            let eq =
                _mm256_movemask_pd(_mm256_castsi256_pd(_mm256_cmpeq_epi64(pg, shifted))) as u32;
            np += ((!eq) & 0xF).count_ones();
            prev_pg = pg;
            j += 4;
        }
        let m128 = _mm_max_epu32(
            _mm256_castsi256_si128(vmax),
            _mm256_extracti128_si256(vmax, 1),
        );
        let m128 = _mm_max_epu32(m128, _mm_srli_si128(m128, 8));
        let mo = _mm_cvtsi128_si32(m128) as u32;
        let last = if j > 0 {
            _mm256_extract_epi64(prev_pg, 3) as u32
        } else {
            u32::MAX
        };
        let out = GrpScanOut::new(cnt, npages, maxoff);
        grp_scan_tail(t, j, n, gid, (np, mo, last), out);
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_ef_pack_avx2(
    t: *const u64,
    cnt: u32,
    ob: u32,
    x0: u64,
    l: u32,
    lows: *mut u8,
    highs: *mut u8,
) {
    let args = EfPackArgs::new(t, cnt, ob, x0, l, lows, highs);
    // SAFETY: AVX2 enabled; `cnt <= SIFT_LIST_BLOCK` and caller guarantees `t, lows, highs`.
    unsafe {
        let vob = _mm_cvtsi32_si128(ob as i32);
        let vl = _mm_cvtsi32_si128(l as i32);
        let s1 = |v: u64| _mm256_set1_epi64x(v as i64);
        let sr16 = |v| _mm256_srli_epi64(v, 16);
        let vk0 = _mm256_setr_epi64x(0, 1, 2, 3);
        crate::bm25_ef_pack_vec_body!(
            args,
            4,
            (_mm256_loadu_si256, _mm256_storeu_si256, s1, vk0),
            (
                _mm256_sll_epi64,
                _mm256_srl_epi64,
                sr16,
                _mm256_and_si256,
                _mm256_or_si256,
                _mm256_sub_epi64,
                _mm256_add_epi64
            ),
            (vob, vl)
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_om_scan_avx2(
    om: *const u64,
    nwords: u32,
    count: *mut u32,
    maxbit: *mut u32,
) {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees `om[..nwords]` and writable outputs.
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

#[inline(always)]
fn hmax_u8_256(v: __m256i) -> u8 {
    // SAFETY: called inside `#[target_feature(enable = "avx2")]`.
    unsafe {
        let m = _mm_max_epu8(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
        let m = _mm_max_epu8(m, _mm_srli_si128(m, 8));
        let m = _mm_max_epu8(m, _mm_srli_si128(m, 4));
        let m = _mm_max_epu8(m, _mm_srli_si128(m, 2));
        _mm_cvtsi128_si32(_mm_max_epu8(m, _mm_srli_si128(m, 1))) as u8
    }
}

#[inline(always)]
unsafe fn hmin_u16_256(v: __m256i) -> u16 {
    // SAFETY: called inside `#[target_feature(enable = "avx2")]`.
    unsafe {
        let m = _mm_min_epu16(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
        let m = _mm_min_epu16(m, _mm_srli_si128(m, 8));
        let m = _mm_min_epu16(m, _mm_srli_si128(m, 4));
        _mm_cvtsi128_si32(_mm_min_epu16(m, _mm_srli_si128(m, 2))) as u16
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_postw_stats_avx2(
    bound: *const u8,
    tf: *const u8,
    n: u32,
    max_bound: *mut u8,
    nnib: *mut u32,
    nesc: *mut u32,
) {
    // SAFETY: AVX2+POPCNT enabled; caller guarantees `bound[..n]`, `tf[..n]`, and writable outputs.
    unsafe {
        let v1 = _mm256_set1_epi8(1);
        let v16 = _mm256_set1_epi8(16);
        let zero = _mm256_setzero_si256();
        let mut vmax = _mm256_set1_epi8(*max_bound as i8);
        let (mut nb, mut ne, mut i) = (0u32, 0u32, 0u32);
        while i + 32 <= n {
            let vt = _mm256_loadu_si256(tf.add(i as usize).cast());
            vmax = _mm256_max_epu8(vmax, _mm256_loadu_si256(bound.add(i as usize).cast()));
            nb += (!(_mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_subs_epu8(vt, v1), zero))
                as u32))
                .count_ones();
            ne += (!(_mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_subs_epu8(vt, v16), zero))
                as u32))
                .count_ones();
            i += 32;
        }
        finish_postw_stats(
            bound,
            tf,
            i,
            n,
            (hmax_u8_256(vmax), nb, ne),
            PostwOut {
                max_bound,
                nnib,
                nesc,
            },
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_bmw_minmax_avx2(
    tf: *const u8,
    dl: *const u16,
    n: u32,
    dl_unknown: c_int,
    max_tf: *mut u8,
    min_dl: *mut u16,
) {
    // SAFETY: AVX2 enabled; caller guarantees `tf[..n]`, optional `dl[..n]`, and writable outputs.
    unsafe {
        crate::bm25_bmw_minmax_vec_body!(
            tf,
            dl,
            n,
            dl_unknown,
            max_tf,
            min_dl,
            32,
            16,
            _mm256_setzero_si256(),
            _mm256_loadu_si256,
            _mm256_max_epu8,
            hmax_u8_256,
            _mm256_set1_epi16(-1i16),
            _mm256_loadu_si256,
            _mm256_min_epu16,
            hmin_u16_256
        );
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
    max_off: bm25_max_off_avx2,
    grp_scan: bm25_grp_scan_avx2,
    ef_pack: bm25_ef_pack_avx2,
    om_scan: bm25_om_scan_avx2,
    postw_stats: bm25_postw_stats_avx2,
    bmw_minmax: bm25_bmw_minmax_avx2,
};
