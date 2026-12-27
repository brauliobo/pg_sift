//! x86-64 AVX-512 (F/BW/VL/DQ/CD/VBMI/VBMI2/VPOPCNTDQ) BM25 bitmap kernels
//! backing `sift_kern_avx512`, replacing `src/bm25/bitmap/avx512.c`.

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
use crate::bm25::simd::ef_rank_inline;
use crate::bm25::simd::finish_postw_stats;
use crate::bm25::simd::grp_and_count_inline;
use crate::bm25::simd::grp_and2_inline;
use crate::bm25::simd::grp_andnot_inline;
use crate::bm25::simd::grp_count_mask_inline;
use crate::bm25::simd::grp_or2_inline;
use crate::bm25::simd::grp_pair_meta;
use crate::bm25::simd::grp_ranks_inline;
use crate::bm25::simd::grp_scan_tail;
use crate::bm25::simd::grp_set;
use crate::bm25::simd::grp_tids_inline;
use crate::bm25::simd::load_mask4;
use crate::bm25::simd::max_off_tail;
use crate::bm25::simd::nbits64;
use crate::bm25::simd::om_scan_tail;

#[inline(always)]
fn bz64(n: u32) -> u64 {
    // SAFETY: called inside `#[target_feature(enable = "...bmi2...")]`.
    unsafe { _bzhi_u64(u64::MAX, n) }
}

#[inline(always)]
fn hsum_u64x8(v: __m512i) -> u64 {
    // SAFETY: called inside `#[target_feature(enable = "avx512f,...")]`.
    unsafe {
        let s256 = _mm256_add_epi64(_mm512_castsi512_si256(v), _mm512_extracti64x4_epi64(v, 1));
        let s128 = _mm_add_epi64(
            _mm256_castsi256_si128(s256),
            _mm256_extracti128_si256(s256, 1),
        );
        (_mm_cvtsi128_si64(s128) as u64).wrapping_add(_mm_extract_epi64(s128, 1) as u64)
    }
}

#[inline(always)]
unsafe fn ldb_512(p: *const u8, n: u32) -> __m512i {
    // SAFETY: called inside `#[target_feature(enable = "avx512bw,avx512vl,bmi2")]`.
    unsafe {
        if p.is_null() {
            _mm512_setzero_si512()
        } else {
            _mm512_maskz_loadu_epi8(bz64(n), p.cast())
        }
    }
}

#[inline(always)]
unsafe fn and_wide_inline_avx512(d: *mut u8, a: *const u8, b: *const u8, w: u32) -> bool {
    // SAFETY: called inside AVX-512 target_feature; `w <= 64`, multiple of 8.
    unsafe {
        let k = bz64(w / 8) as __mmask8;
        let x = _mm512_and_si512(
            _mm512_maskz_loadu_epi64(k, a.cast()),
            _mm512_maskz_loadu_epi64(k, b.cast()),
        );
        _mm512_mask_storeu_epi64(d.cast(), k, x);
        _mm512_test_epi64_mask(x, x) != 0
    }
}

#[inline(always)]
unsafe fn or_wide_inline_avx512(d: *mut u8, a: *const u8, wa: u32, b: *const u8, wb: u32, w: u32) {
    // SAFETY: called inside AVX-512 target_feature; `w <= 64`.
    unsafe {
        _mm512_mask_storeu_epi8(
            d.cast(),
            bz64(w),
            _mm512_or_si512(ldb_512(a, wa), ldb_512(b, wb)),
        );
    }
}

#[inline(always)]
unsafe fn andnot_wide_inline_avx512(
    d: *mut u8,
    a: *const u8,
    b: *const u8,
    wb: u32,
    w: u32,
) -> bool {
    // SAFETY: called inside AVX-512 target_feature; `w <= 64`.
    unsafe {
        let x = _mm512_andnot_si512(ldb_512(b, wb), ldb_512(a, w));
        _mm512_mask_storeu_epi8(d.cast(), bz64(w), x);
        _mm512_test_epi64_mask(x, x) != 0
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_popcount_avx512(p: *const u8, n: usize) -> u64 {
    // SAFETY: AVX-512 VPOPCNTDQ + BW enabled; caller guarantees `p[..n]`.
    unsafe {
        let mut acc = _mm512_setzero_si512();
        let mut i = 0usize;
        while i + 64 <= n {
            acc = _mm512_add_epi64(
                acc,
                _mm512_popcnt_epi64(_mm512_loadu_si512(p.add(i).cast())),
            );
            i += 64;
        }
        if i < n {
            let tail = _mm512_maskz_loadu_epi8(bz64((n - i) as u32), p.add(i).cast());
            acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(tail));
        }
        hsum_u64x8(acc)
    }
}

#[inline(always)]
unsafe fn narrow_for_each_chunk<F>(
    a: *const SiftGrp,
    b: *const SiftGrp,
    w: usize,
    ch: u32,
    mut f: F,
) -> (u32, [u64; 4])
where
    F: FnMut(usize, u32, u64, u64, *const u8, *const u8, &mut [u64; 4]),
{
    // SAFETY: caller guarantees valid `a` and `b`.
    let (gid, _, _, a_pages, b_pages, mut pa, mut pb) = unsafe { grp_pair_meta(a, b) };
    let mask = if ch == 64 { u64::MAX } else { (1u64 << ch) - 1 };
    let mut pages = [0u64; 4];
    for j in 0..4usize {
        let mut h = 0u32;
        while h < 64 {
            let ma = (a_pages[j] >> h) & mask;
            let mb = (b_pages[j] >> h) & mask;
            f(j, h, ma, mb, pa, pb, &mut pages);
            // SAFETY: advancing by popcount(ma) and popcount(mb) elements stays within `a.off`/`b.off`.
            unsafe {
                pa = pa.add((ma.count_ones() as usize) * w);
                pb = pb.add((mb.count_ones() as usize) * w);
            }
            h += ch;
        }
    }
    (gid, pages)
}

macro_rules! narrow_avx512_kernels {
    ($mod_name:ident, $l:literal, $mt:ty, $ch:literal, $load:ident, $store:ident, $expand:ident, $compress:ident, $test:ident, $mov:ident) => {
        #[allow(trivial_numeric_casts)]
        mod $mod_name {
            use super::*;

            const W: usize = $l / 8;

            #[inline(always)]
            unsafe fn expand_chunk(p: *const u8, m: $mt) -> __m512i {
                // SAFETY: called inside AVX-512 VBMI2+BW+VL target_feature.
                unsafe {
                    let k = bz64(u64::from(m).count_ones()) as $mt;
                    $expand(m, $load(k, p.cast()))
                }
            }

            #[inline(always)]
            unsafe fn store_chunk(d: &mut *mut u8, keep: $mt, v: __m512i) {
                // SAFETY: called inside AVX-512 VBMI2+BW+VL target_feature.
                unsafe {
                    let k = bz64(u64::from(keep).count_ones()) as $mt;
                    $store((*d).cast(), k, $compress(keep, v));
                    *d = d.add((u64::from(keep).count_ones() as usize) * W);
                }
            }

            #[inline(always)]
            pub(crate) unsafe fn and2(
                a: *const SiftGrp,
                b: *const SiftGrp,
                m: *const u64,
                o: *mut SiftGrp,
                buf: *mut u8,
            ) {
                // SAFETY: called inside AVX-512 target_feature.
                unsafe {
                    let mw = load_mask4(m);
                    let mut d = buf;
                    let (gid, pages) =
                        narrow_for_each_chunk(a, b, W, $ch, |j, h, ma, mb, pa, pb, out_p| {
                            let mm = (ma & mb & (mw[j] >> h)) as $mt;
                            if mm != 0 {
                                let v = _mm512_and_si512(
                                    expand_chunk(pa, ma as $mt),
                                    expand_chunk(pb, mb as $mt),
                                );
                                let keep = $test(mm, v, v);
                                store_chunk(&mut d, keep, v);
                                out_p[j] |= u64::from(keep) << h;
                            }
                        });
                    grp_set(o, gid, W as u32, pages, buf);
                }
            }

            #[inline(always)]
            pub(crate) unsafe fn or2(
                a: *const SiftGrp,
                b: *const SiftGrp,
                o: *mut SiftGrp,
                buf: *mut u8,
            ) {
                // SAFETY: called inside AVX-512 target_feature.
                unsafe {
                    let mut d = buf;
                    let (gid, pages) =
                        narrow_for_each_chunk(a, b, W, $ch, |j, h, ma, mb, pa, pb, out_p| {
                            let mu = (ma | mb) as $mt;
                            if mu != 0 {
                                let v = _mm512_or_si512(
                                    expand_chunk(pa, ma as $mt),
                                    expand_chunk(pb, mb as $mt),
                                );
                                store_chunk(&mut d, mu, v);
                                out_p[j] |= u64::from(mu) << h;
                            }
                        });
                    grp_set(o, gid, W as u32, pages, buf);
                }
            }

            #[inline(always)]
            pub(crate) unsafe fn andnot(
                a: *const SiftGrp,
                b: *const SiftGrp,
                o: *mut SiftGrp,
                buf: *mut u8,
            ) {
                // SAFETY: called inside AVX-512 target_feature.
                unsafe {
                    let mut d = buf;
                    let (gid, pages) =
                        narrow_for_each_chunk(a, b, W, $ch, |j, h, ma, mb, pa, pb, out_p| {
                            let ma_m = ma as $mt;
                            let mb_m = mb as $mt;
                            if ma_m != 0 {
                                let va = expand_chunk(pa, ma_m);
                                let v = if (mb_m & ma_m) != 0 {
                                    _mm512_andnot_si512(expand_chunk(pb, mb_m), va)
                                } else {
                                    va
                                };
                                let keep = $test(ma_m, v, v);
                                store_chunk(&mut d, keep, v);
                                out_p[j] |= u64::from(keep) << h;
                            }
                        });
                    grp_set(o, gid, W as u32, pages, buf);
                }
            }

            #[inline(always)]
            pub(crate) unsafe fn and_count(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
                // SAFETY: called inside AVX-512 VPOPCNTDQ+VBMI2 target_feature.
                unsafe {
                    let mut acc = _mm512_setzero_si512();
                    let _ = narrow_for_each_chunk(a, b, W, $ch, |_, _, ma, mb, pa, pb, _| {
                        if (ma & mb) != 0 {
                            let prod = _mm512_and_si512(
                                expand_chunk(pa, ma as $mt),
                                expand_chunk(pb, mb as $mt),
                            );
                            acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(prod));
                        }
                    });
                    hsum_u64x8(acc)
                }
            }

            #[inline(always)]
            pub(crate) unsafe fn count_mask(g: *const SiftGrp, m: *const u64) -> u64 {
                // SAFETY: called inside AVX-512 VPOPCNTDQ+VBMI2 target_feature; `m` non-null.
                unsafe {
                    let mut acc = _mm512_setzero_si512();
                    let (g_pages, mut p) = ((*g).pages, (*g).off);
                    for (j, &mj) in sift_pg_base::guard::opt_slice(m, 4usize).iter().enumerate() {
                        let mut h = 0u32;
                        while h < 64 {
                            let mg = (g_pages[j] >> h) as $mt;
                            let mk = mg & ((mj >> h) as $mt);
                            if mk != 0 {
                                let masked = $mov(mk, expand_chunk(p, mg));
                                acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(masked));
                            }
                            p = p.add((u64::from(mg).count_ones() as usize) * W);
                            h += $ch;
                        }
                    }
                    hsum_u64x8(acc)
                }
            }
        }
    };
}

narrow_avx512_kernels!(
    n8,
    8,
    __mmask64,
    64,
    _mm512_maskz_loadu_epi8,
    _mm512_mask_storeu_epi8,
    _mm512_maskz_expand_epi8,
    _mm512_maskz_compress_epi8,
    _mm512_mask_test_epi8_mask,
    _mm512_maskz_mov_epi8
);
narrow_avx512_kernels!(
    n16,
    16,
    __mmask32,
    32,
    _mm512_maskz_loadu_epi16,
    _mm512_mask_storeu_epi16,
    _mm512_maskz_expand_epi16,
    _mm512_maskz_compress_epi16,
    _mm512_mask_test_epi16_mask,
    _mm512_maskz_mov_epi16
);
narrow_avx512_kernels!(
    n32,
    32,
    __mmask16,
    16,
    _mm512_maskz_loadu_epi32,
    _mm512_mask_storeu_epi32,
    _mm512_maskz_expand_epi32,
    _mm512_maskz_compress_epi32,
    _mm512_mask_test_epi32_mask,
    _mm512_maskz_mov_epi32
);
narrow_avx512_kernels!(
    n64,
    64,
    __mmask8,
    8,
    _mm512_maskz_loadu_epi64,
    _mm512_mask_storeu_epi64,
    _mm512_maskz_expand_epi64,
    _mm512_maskz_compress_epi64,
    _mm512_mask_test_epi64_mask,
    _mm512_maskz_mov_epi64
);

#[inline(always)]
const fn lane_base(k: u32) -> u32 {
    if k == 2 {
        0x55
    } else if k <= 4 {
        1 | (1 << k)
    } else {
        1
    }
}

#[inline(always)]
fn lane_spread(pm: u32, k: u32) -> __mmask8 {
    // SAFETY: called inside BMI2 target_feature.
    unsafe { (_pdep_u32(pm, lane_base(k)).wrapping_mul((1u32 << k) - 1)) as __mmask8 }
}

#[inline(always)]
fn lane_pages(lm: u32, k: u32) -> u32 {
    let mut t = 0u32;
    for i in 0..k {
        t |= lm >> i;
    }
    // SAFETY: called inside BMI2 target_feature.
    unsafe { _pext_u32(t, lane_base(k)) }
}

#[inline(always)]
unsafe fn expand_u64_mask(p: *const u8, lm: __mmask8) -> __m512i {
    // SAFETY: called inside AVX-512+BMI2 target_feature.
    unsafe {
        let k = bz64(u64::from(lm).count_ones()) as __mmask8;
        _mm512_maskz_expand_epi64(lm, _mm512_maskz_loadu_epi64(k, p.cast()))
    }
}

#[inline(always)]
unsafe fn wide_and2_k<const K: u32>(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    let step = 8 / K;
    let bytes = (K * 8) as usize;
    // SAFETY: called inside AVX-512+BMI2 target_feature.
    unsafe {
        let mw = load_mask4(m);
        let mut d = buf;
        let (gid, pages) =
            narrow_for_each_chunk(a, b, bytes, step, |j, h, ma, mb, pa, pb, out_p| {
                let mm = (ma & mb & (mw[j] >> h)) as u32;
                if mm != 0 {
                    let va = expand_u64_mask(pa, lane_spread(ma as u32, K));
                    let vb = expand_u64_mask(pb, lane_spread(mb as u32, K));
                    let v = _mm512_and_si512(va, vb);
                    let lm = _mm512_mask_test_epi64_mask(lane_spread(mm, K), v, v);
                    let keep = lane_pages(u32::from(lm), K);
                    let lk = lane_spread(keep, K);
                    _mm512_mask_storeu_epi64(
                        d.cast(),
                        bz64(u64::from(lk).count_ones()) as __mmask8,
                        _mm512_maskz_compress_epi64(lk, v),
                    );
                    d = d.add((keep.count_ones() as usize) * bytes);
                    out_p[j] |= u64::from(keep) << h;
                }
            });
        grp_set(o, gid, K * 8, pages, buf);
    }
}

#[inline(always)]
unsafe fn wide_and_count_k<const K: u32>(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    let step = 8 / K;
    let bytes = (K * 8) as usize;
    // SAFETY: called inside AVX-512+VPOPCNTDQ+BMI2 target_feature.
    unsafe {
        let mut acc = _mm512_setzero_si512();
        let _ = narrow_for_each_chunk(a, b, bytes, step, |_, _, ma, mb, pa, pb, _| {
            if (ma & mb) != 0 {
                let va = expand_u64_mask(pa, lane_spread(ma as u32, K));
                let vb = expand_u64_mask(pb, lane_spread(mb as u32, K));
                acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(_mm512_and_si512(va, vb)));
            }
        });
        hsum_u64x8(acc)
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_and2_avx512(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: AVX-512 full feature set enabled; caller guarantees valid groups and output buffer.
    unsafe {
        if (*a).w == (*b).w {
            match (*a).w {
                1 => return n8::and2(a, b, m, o, buf),
                2 => return n16::and2(a, b, m, o, buf),
                4 => return n32::and2(a, b, m, o, buf),
                8 => return n64::and2(a, b, m, o, buf),
                16 => return wide_and2_k::<2>(a, b, m, o, buf),
                24 => return wide_and2_k::<3>(a, b, m, o, buf),
                32 => return wide_and2_k::<4>(a, b, m, o, buf),
                40 => return wide_and2_k::<5>(a, b, m, o, buf),
                48 => return wide_and2_k::<6>(a, b, m, o, buf),
                56 => return wide_and2_k::<7>(a, b, m, o, buf),
                64 => return wide_and2_k::<8>(a, b, m, o, buf),
                _ => {}
            }
        }
        grp_and2_inline(a, b, m, o, buf, |d, x, y, w| {
            and_wide_inline_avx512(d, x, y, w)
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_or2_avx512(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: AVX-512 full feature set enabled; caller guarantees valid groups and output buffer.
    unsafe {
        if (*a).w == (*b).w {
            match (*a).w {
                1 => return n8::or2(a, b, o, buf),
                2 => return n16::or2(a, b, o, buf),
                4 => return n32::or2(a, b, o, buf),
                8 => return n64::or2(a, b, o, buf),
                _ => {}
            }
        }
        grp_or2_inline(a, b, o, buf, |d, x, wx, y, wy, w| {
            or_wide_inline_avx512(d, x, wx, y, wy, w);
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_andnot_avx512(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: AVX-512 full feature set enabled; caller guarantees valid groups and output buffer.
    unsafe {
        if (*a).w == (*b).w {
            match (*a).w {
                1 => return n8::andnot(a, b, o, buf),
                2 => return n16::andnot(a, b, o, buf),
                4 => return n32::andnot(a, b, o, buf),
                8 => return n64::andnot(a, b, o, buf),
                _ => {}
            }
        }
        grp_andnot_inline(a, b, o, buf, |d, x, y, wy, w| {
            andnot_wide_inline_avx512(d, x, y, wy, w)
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_and_count_avx512(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    // SAFETY: AVX-512 full feature set enabled; caller guarantees valid groups.
    unsafe {
        if (*a).w == (*b).w {
            match (*a).w {
                1 => return n8::and_count(a, b),
                2 => return n16::and_count(a, b),
                4 => return n32::and_count(a, b),
                8 => return n64::and_count(a, b),
                16 => return wide_and_count_k::<2>(a, b),
                24 => return wide_and_count_k::<3>(a, b),
                32 => return wide_and_count_k::<4>(a, b),
                40 => return wide_and_count_k::<5>(a, b),
                48 => return wide_and_count_k::<6>(a, b),
                56 => return wide_and_count_k::<7>(a, b),
                64 => return wide_and_count_k::<8>(a, b),
                _ => {}
            }
        }
        grp_and_count_inline(a, b)
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_count_mask_avx512(g: *const SiftGrp, m: *const u64) -> u64 {
    // SAFETY: AVX-512 full feature set enabled; caller guarantees valid `g` and optional `m`.
    unsafe {
        if m.is_null() {
            let p = (*g).pages;
            let np = (p[0].count_ones() + p[1].count_ones() + p[2].count_ones() + p[3].count_ones())
                as usize;
            return bm25_popcount_avx512((*g).off, np * ((*g).w as usize));
        }
        match (*g).w {
            1 => n8::count_mask(g, m),
            2 => n16::count_mask(g, m),
            4 => n32::count_mask(g, m),
            8 => n64::count_mask(g, m),
            _ => grp_count_mask_inline(g, m, |p, n| bm25_popcount_avx512(p, n)),
        }
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_tids_avx512(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    // SAFETY: AVX-512+POPCNT enabled; caller guarantees valid group and output buffer.
    unsafe { grp_tids_inline(g, m, out) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_ranks_avx512(
    src: *const SiftGrp,
    sub: *const SiftGrp,
    rank: *mut u32,
) -> u32 {
    // SAFETY: AVX-512+POPCNT enabled; caller guarantees valid groups and rank buffer.
    unsafe { grp_ranks_inline(src, sub, rank) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_vop_avx512(
    o: *mut u64,
    a: *const u64,
    b: *const u64,
    n: usize,
    op: c_int,
) {
    // SAFETY: AVX-512 enabled; raw pointers allow aliasing.
    unsafe {
        crate::bm25_vop_vec_body!(
            o,
            a,
            b,
            n,
            op,
            8,
            _mm512_loadu_si512,
            _mm512_storeu_si512,
            _mm512_and_si512,
            _mm512_or_si512,
            _mm512_andnot_si512
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_ef_rank_avx512(
    highs: *const u8,
    end: *const u8,
    h: u64,
    pos: *mut u64,
) -> u64 {
    // SAFETY: AVX-512+POPCNT enabled; caller guarantees `highs..end` and writable `pos`.
    unsafe { ef_rank_inline(highs, end, h, pos) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_tids_below_avx512(t: *const u64, n: u32, lim: u64) -> u32 {
    if n == 0 || t.is_null() {
        return 0;
    }
    // SAFETY: AVX-512 enabled; caller guarantees `t[..n]`.
    unsafe { sift_simd::bm25::tids_below_avx512(slice::from_raw_parts(t, n as usize), lim) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_max_off_avx512(t: *const u64, n: u32) -> u32 {
    // SAFETY: AVX-512 enabled; caller guarantees `t[..n]`.
    unsafe {
        let mask = _mm512_set1_epi64(0xFFFF);
        let mut vmax = _mm512_set1_epi32(1);
        let mut i = 0u32;
        while i + 8 <= n {
            vmax = _mm512_max_epu32(
                vmax,
                _mm512_and_si512(_mm512_loadu_si512(t.add(i as usize).cast()), mask),
            );
            i += 8;
        }
        max_off_tail(t, i, n, _mm512_reduce_max_epu32(vmax))
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_grp_scan_avx512(
    t: *const u64,
    n: u32,
    gid: u32,
    cnt: *mut u32,
    npages: *mut u32,
    maxoff: *mut u32,
) {
    // SAFETY: AVX-512 enabled; caller guarantees `t[..n]` and writable outputs.
    unsafe {
        let vgid = _mm512_set1_epi64(i64::from(gid));
        let m_off = _mm512_set1_epi64(0xFFFF);
        let m_pg = _mm512_set1_epi64((SIFT_GROUP_PAGES - 1) as i64);
        let mut vmax = _mm512_setzero_si512();
        let mut prev_pg = _mm512_set1_epi64(-1);
        let (mut j, mut np) = (0u32, 0u32);
        while j + 8 <= n {
            let v = _mm512_loadu_si512(t.add(j as usize).cast());
            if _mm512_cmpeq_epu64_mask(_mm512_srli_epi64(v, 16 + SIFT_GROUP_SHIFT), vgid) != 0xFF {
                break;
            }
            vmax = _mm512_max_epu32(vmax, _mm512_and_si512(v, m_off));
            let pg = _mm512_and_si512(_mm512_srli_epi64(v, 16), m_pg);
            let shifted = _mm512_alignr_epi64(pg, prev_pg, 7);
            np += u32::from(_mm512_cmpneq_epu64_mask(pg, shifted)).count_ones();
            prev_pg = pg;
            j += 8;
        }
        let mo = _mm512_reduce_max_epu32(vmax);
        let last = if j > 0 {
            ((*t.add((j - 1) as usize) >> 16) as u32) & (SIFT_GROUP_PAGES as u32 - 1)
        } else {
            u32::MAX
        };
        grp_scan_tail(
            t,
            j,
            n,
            gid,
            (np, mo, last),
            GrpScanOut::new(cnt, npages, maxoff),
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_ef_pack_avx512(
    t: *const u64,
    cnt: u32,
    ob: u32,
    x0: u64,
    l: u32,
    lows: *mut u8,
    highs: *mut u8,
) {
    let args = EfPackArgs::new(t, cnt, ob, x0, l, lows, highs);
    // SAFETY: AVX-512 enabled; caller guarantees `t[..cnt]`, `lows`, and `highs`.
    unsafe {
        let shifts = (_mm_cvtsi32_si128(ob as i32), _mm_cvtsi32_si128(l as i32));
        crate::bm25_ef_pack_vec_body!(
            args,
            8,
            (
                _mm512_loadu_si512,
                _mm512_storeu_si512,
                |v: u64| _mm512_set1_epi64(v as i64),
                _mm512_setr_epi64(0, 1, 2, 3, 4, 5, 6, 7)
            ),
            (
                _mm512_sll_epi64,
                _mm512_srl_epi64,
                |v| _mm512_srli_epi64(v, 16),
                _mm512_and_si512,
                _mm512_or_si512,
                _mm512_sub_epi64,
                _mm512_add_epi64
            ),
            (shifts.0, shifts.1)
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_om_scan_avx512(
    om: *const u64,
    nwords: u32,
    count: *mut u32,
    maxbit: *mut u32,
) {
    // SAFETY: AVX-512 VPOPCNTDQ enabled; caller guarantees `om[..nwords]` and writable outputs.
    unsafe {
        let mut acc = _mm512_setzero_si512();
        let (mut hi, mut k) = (1u32, 0u32);
        while k + 8 <= nwords {
            let v = _mm512_loadu_si512(om.add(k as usize).cast());
            let nz = u32::from(_mm512_test_epi64_mask(v, v));
            if nz != 0 {
                acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(v));
                let top_w = 31u32 - nz.leading_zeros();
                let top = top_w * 64 + nbits64(*om.add((k + top_w) as usize));
                if top > hi {
                    hi = top;
                }
            }
            k += 8;
        }
        om_scan_tail(om, k, nwords, (hsum_u64x8(acc) as u32, hi), count, maxbit);
    }
}

#[inline(always)]
fn hmax_u8_512(v: __m512i) -> u8 {
    // SAFETY: called inside AVX-512BW target_feature.
    unsafe {
        let m2 = _mm256_max_epu8(_mm512_castsi512_si256(v), _mm512_extracti64x4_epi64(v, 1));
        let m = _mm_max_epu8(_mm256_castsi256_si128(m2), _mm256_extracti128_si256(m2, 1));
        let m = _mm_max_epu8(m, _mm_srli_si128(m, 8));
        let m = _mm_max_epu8(m, _mm_srli_si128(m, 4));
        let m = _mm_max_epu8(m, _mm_srli_si128(m, 2));
        _mm_cvtsi128_si32(_mm_max_epu8(m, _mm_srli_si128(m, 1))) as u8
    }
}

#[inline(always)]
unsafe fn hmin_u16_512(v: __m512i) -> u16 {
    // SAFETY: called inside AVX-512BW target_feature.
    unsafe {
        let m2 = _mm256_min_epu16(_mm512_castsi512_si256(v), _mm512_extracti64x4_epi64(v, 1));
        let m = _mm_min_epu16(_mm256_castsi256_si128(m2), _mm256_extracti128_si256(m2, 1));
        let m = _mm_min_epu16(m, _mm_srli_si128(m, 8));
        let m = _mm_min_epu16(m, _mm_srli_si128(m, 4));
        _mm_cvtsi128_si32(_mm_min_epu16(m, _mm_srli_si128(m, 2))) as u16
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_postw_stats_avx512(
    bound: *const u8,
    tf: *const u8,
    n: u32,
    max_bound: *mut u8,
    nnib: *mut u32,
    nesc: *mut u32,
) {
    // SAFETY: AVX-512BW+POPCNT enabled; caller guarantees `bound[..n]`, `tf[..n]`, and writable outputs.
    unsafe {
        let v1 = _mm512_set1_epi8(1);
        let v17 = _mm512_set1_epi8(17);
        let mut vmax = _mm512_set1_epi8(*max_bound as i8);
        let (mut nb, mut ne, mut i) = (0u32, 0u32, 0u32);
        while i + 64 <= n {
            let vt = _mm512_loadu_si512(tf.add(i as usize).cast());
            vmax = _mm512_max_epu8(vmax, _mm512_loadu_si512(bound.add(i as usize).cast()));
            nb += _mm512_cmpgt_epu8_mask(vt, v1).count_ones();
            ne += _mm512_cmpge_epu8_mask(vt, v17).count_ones();
            i += 64;
        }
        finish_postw_stats(
            bound,
            tf,
            i,
            n,
            (hmax_u8_512(vmax), nb, ne),
            PostwOut {
                max_bound,
                nnib,
                nesc,
            },
        );
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_bmw_minmax_avx512(
    tf: *const u8,
    dl: *const u16,
    n: u32,
    dl_unknown: c_int,
    max_tf: *mut u8,
    min_dl: *mut u16,
) {
    // SAFETY: AVX-512BW enabled; caller guarantees `tf[..n]`, optional `dl[..n]`, and writable outputs.
    unsafe {
        crate::bm25_bmw_minmax_vec_body!(
            tf,
            dl,
            n,
            dl_unknown,
            max_tf,
            min_dl,
            64,
            32,
            _mm512_setzero_si512(),
            _mm512_loadu_si512,
            _mm512_max_epu8,
            hmax_u8_512,
            _mm512_set1_epi16(-1i16),
            _mm512_loadu_si512,
            _mm512_min_epu16,
            hmin_u16_512
        );
    }
}

pub const AVX512_TABLE: SiftKernels = SiftKernels {
    popcount: bm25_popcount_avx512,
    and2: bm25_and2_avx512,
    or2: bm25_or2_avx512,
    andnot: bm25_andnot_avx512,
    and_count: bm25_and_count_avx512,
    count_mask: bm25_count_mask_avx512,
    tids: bm25_tids_avx512,
    ranks: bm25_ranks_avx512,
    vop: bm25_vop_avx512,
    ef_rank: bm25_ef_rank_avx512,
    tids_below: bm25_tids_below_avx512,
    max_off: bm25_max_off_avx512,
    grp_scan: bm25_grp_scan_avx512,
    ef_pack: bm25_ef_pack_avx512,
    om_scan: bm25_om_scan_avx512,
    postw_stats: bm25_postw_stats_avx512,
    bmw_minmax: bm25_bmw_minmax_avx512,
};
