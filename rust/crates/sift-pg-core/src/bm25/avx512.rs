#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::bm25::simd::{
    GroupOp, SiftGrp, SiftKernels, combine, ef_rank_inline, grp_and_count_inline, grp_count_mask_inline,
    grp_ranks_inline, grp_tids_inline, load_mask4,
};
use core::arch::x86_64::*;

crate::bm25_ffi_slots! {
    #[target_feature(
        enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
    )]
    popcount = bm25_popcount_avx512 => sift_simd::bits::bits_count_bytes_avx512;
    vop = bm25_vop_avx512 => [
        sift_simd::bits::bits_and_avx512, sift_simd::bits::bits_or_avx512, sift_simd::bits::bits_andnot_avx512,
        sift_simd::bits::bits_and_assign_avx512, sift_simd::bits::bits_or_assign_avx512,
        sift_simd::bits::bits_andnot_assign_avx512
    ];
    tids_below = bm25_tids_below_avx512 => sift_simd::bm25::tids_below_avx512;
    om_scan = bm25_om_scan_avx512 => sift_simd::bm25::om_scan_avx512;
}
fn common_width(a: &SiftGrp, b: &SiftGrp) -> Option<u32> {
    (a.w == b.w).then_some(a.w)
}
macro_rules! narrow_binary {
    ($width:expr, $op:ident, $($arg:expr),+) => {
        match $width {
            1 => return n8::$op($($arg),+),
            2 => return n16::$op($($arg),+),
            4 => return n32::$op($($arg),+),
            8 => return n64::$op($($arg),+),
            _ => {}
        }
    };
}
#[inline(always)]
fn bz64(n: u32) -> u64 {
    unsafe { _bzhi_u64(u64::MAX, n) }
}
#[inline(always)]
fn hsum_u64x8(v: __m512i) -> u64 {
    unsafe {
        let s256 = _mm256_add_epi64(_mm512_castsi512_si256(v), _mm512_extracti64x4_epi64(v, 1));
        let s128 = _mm_add_epi64(_mm256_castsi256_si128(s256), _mm256_extracti128_si256(s256, 1));
        (_mm_cvtsi128_si64(s128) as u64).wrapping_add(_mm_extract_epi64(s128, 1) as u64)
    }
}
#[inline(always)]
unsafe fn ldb_512(s: &[u8]) -> __m512i {
    unsafe {
        if s.is_empty() {
            _mm512_setzero_si512()
        } else {
            _mm512_maskz_loadu_epi8(bz64(s.len() as u32), s.as_ptr().cast())
        }
    }
}
#[inline(always)]
unsafe fn and_wide_inline_avx512(d: &mut [u8], a: &[u8], b: &[u8]) -> bool {
    unsafe {
        let k = bz64((d.len() / 8) as u32) as __mmask8;
        let x = _mm512_and_si512(
            _mm512_maskz_loadu_epi64(k, a.as_ptr().cast()),
            _mm512_maskz_loadu_epi64(k, b.as_ptr().cast()),
        );
        _mm512_mask_storeu_epi64(d.as_mut_ptr().cast(), k, x);
        _mm512_test_epi64_mask(x, x) != 0
    }
}
#[inline(always)]
unsafe fn or_wide_inline_avx512(d: &mut [u8], a: &[u8], b: &[u8]) {
    unsafe {
        _mm512_mask_storeu_epi8(d.as_mut_ptr().cast(), bz64(d.len() as u32), _mm512_or_si512(ldb_512(a), ldb_512(b)));
    }
}
#[inline(always)]
unsafe fn andnot_wide_inline_avx512(d: &mut [u8], a: &[u8], b: &[u8]) -> bool {
    unsafe {
        let x = _mm512_andnot_si512(ldb_512(b), ldb_512(a));
        _mm512_mask_storeu_epi8(d.as_mut_ptr().cast(), bz64(d.len() as u32), x);
        _mm512_test_epi64_mask(x, x) != 0
    }
}
#[inline(always)]
unsafe fn narrow_for_each_chunk<F>(a: &SiftGrp, b: &SiftGrp, w: usize, ch: u32, mut f: F) -> (u32, [u64; 4])
where
    F: FnMut(usize, u32, u64, u64, *const u8, *const u8, &mut [u64; 4]),
{
    unsafe {
        let (gid, a_pages, b_pages, mut pa, mut pb) = (a.gid, a.pages, b.pages, a.off, b.off);
        let mask = if ch == 64 { u64::MAX } else { (1u64 << ch) - 1 };
        let mut pages = [0u64; 4];
        for j in 0..4usize {
            for h in (0..64u32).step_by(ch as usize) {
                let ma = (a_pages[j] >> h) & mask;
                let mb = (b_pages[j] >> h) & mask;
                f(j, h, ma, mb, pa, pb, &mut pages);
                pa = pa.add((ma.count_ones() as usize) * w);
                pb = pb.add((mb.count_ones() as usize) * w);
            }
        }
        (gid, pages)
    }
}
trait LaneMask {
    fn from_lanes(bits: u64) -> Self;
}
impl LaneMask for u64 {
    #[inline(always)]
    fn from_lanes(bits: u64) -> Self {
        bits
    }
}
macro_rules! narrow_lane_mask {
    ($($mask:ty),*) => {$(
        impl LaneMask for $mask {
            #[inline(always)]
            fn from_lanes(bits: u64) -> Self {
                bits as Self
            }
        }
    )*};
}
narrow_lane_mask!(u8, u16, u32);
macro_rules! narrow_avx512_kernels {
    ($mod_name:ident, $l:literal, $mt:ty, $ch:literal, $load:ident, $store:ident, $expand:ident, $compress:ident, $test:ident, $mov:ident) => {
        mod $mod_name {
            use super::*;
            const W: usize = $l / 8;
            #[inline(always)]
            unsafe fn expand_chunk(p: *const u8, m: $mt) -> __m512i {
                unsafe {
                    let k = <$mt as LaneMask>::from_lanes(bz64(u64::from(m).count_ones()));
                    $expand(m, $load(k, p.cast()))
                }
            }
            #[inline(always)]
            unsafe fn store_chunk(d: &mut *mut u8, keep: $mt, v: __m512i) {
                unsafe {
                    let k = <$mt as LaneMask>::from_lanes(bz64(u64::from(keep).count_ones()));
                    $store(d.cast(), k, $compress(keep, v));
                    *d = d.add((u64::from(keep).count_ones() as usize) * W);
                }
            }
            #[inline(always)]
            pub(crate) unsafe fn and2(
                a: &SiftGrp,
                b: &SiftGrp,
                m: *const u64,
                o: &mut core::mem::MaybeUninit<SiftGrp>,
                buf: *mut u8,
            ) {
                unsafe {
                    let mw = load_mask4(m);
                    let mut d = buf;
                    let (gid, pages) = narrow_for_each_chunk(a, b, W, $ch, |j, h, ma, mb, pa, pb, out_p| {
                        let mm = <$mt as LaneMask>::from_lanes(ma & mb & (mw[j] >> h));
                        if mm != 0 {
                            let v = _mm512_and_si512(
                                expand_chunk(pa, <$mt as LaneMask>::from_lanes(ma)),
                                expand_chunk(pb, <$mt as LaneMask>::from_lanes(mb)),
                            );
                            let keep = $test(mm, v, v);
                            store_chunk(&mut d, keep, v);
                            out_p[j] |= u64::from(keep) << h;
                        }
                    });
                    o.write(SiftGrp { gid, w: W as u32, base: 0, n: 0, pages, off: buf });
                }
            }
            #[inline(always)]
            pub(crate) unsafe fn or2(a: &SiftGrp, b: &SiftGrp, o: &mut core::mem::MaybeUninit<SiftGrp>, buf: *mut u8) {
                unsafe {
                    let mut d = buf;
                    let (gid, pages) = narrow_for_each_chunk(a, b, W, $ch, |j, h, ma, mb, pa, pb, out_p| {
                        let mu = <$mt as LaneMask>::from_lanes(ma | mb);
                        if mu != 0 {
                            let v = _mm512_or_si512(
                                expand_chunk(pa, <$mt as LaneMask>::from_lanes(ma)),
                                expand_chunk(pb, <$mt as LaneMask>::from_lanes(mb)),
                            );
                            store_chunk(&mut d, mu, v);
                            out_p[j] |= u64::from(mu) << h;
                        }
                    });
                    o.write(SiftGrp { gid, w: W as u32, base: 0, n: 0, pages, off: buf });
                }
            }
            #[inline(always)]
            pub(crate) unsafe fn andnot(
                a: &SiftGrp,
                b: &SiftGrp,
                o: &mut core::mem::MaybeUninit<SiftGrp>,
                buf: *mut u8,
            ) {
                unsafe {
                    let mut d = buf;
                    let (gid, pages) = narrow_for_each_chunk(a, b, W, $ch, |j, h, ma, mb, pa, pb, out_p| {
                        let ma_m = <$mt as LaneMask>::from_lanes(ma);
                        let mb_m = <$mt as LaneMask>::from_lanes(mb);
                        if ma_m != 0 {
                            let va = expand_chunk(pa, ma_m);
                            let v =
                                if (mb_m & ma_m) != 0 { _mm512_andnot_si512(expand_chunk(pb, mb_m), va) } else { va };
                            let keep = $test(ma_m, v, v);
                            store_chunk(&mut d, keep, v);
                            out_p[j] |= u64::from(keep) << h;
                        }
                    });
                    o.write(SiftGrp { gid, w: W as u32, base: 0, n: 0, pages, off: buf });
                }
            }
            #[inline(always)]
            pub(crate) unsafe fn and_count(a: &SiftGrp, b: &SiftGrp) -> u64 {
                unsafe {
                    let mut acc = _mm512_setzero_si512();
                    let _ = narrow_for_each_chunk(a, b, W, $ch, |_, _, ma, mb, pa, pb, _| {
                        if (ma & mb) != 0 {
                            let prod = _mm512_and_si512(
                                expand_chunk(pa, <$mt as LaneMask>::from_lanes(ma)),
                                expand_chunk(pb, <$mt as LaneMask>::from_lanes(mb)),
                            );
                            acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(prod));
                        }
                    });
                    hsum_u64x8(acc)
                }
            }
            #[inline(always)]
            pub(crate) unsafe fn count_mask(g: &SiftGrp, m: *const u64) -> u64 {
                unsafe {
                    let mut acc = _mm512_setzero_si512();
                    let group = g;
                    let (g_pages, mut p) = (group.pages, group.off);
                    for (j, &mj) in sift_pg_base::guard::opt_slice(m, 4usize).iter().enumerate() {
                        for h in (0..64u32).step_by($ch as usize) {
                            let mg = <$mt as LaneMask>::from_lanes(g_pages[j] >> h);
                            let mk = mg & <$mt as LaneMask>::from_lanes((mj >> h));
                            if mk != 0 {
                                let masked = $mov(mk, expand_chunk(p, mg));
                                acc = _mm512_add_epi64(acc, _mm512_popcnt_epi64(masked));
                            }
                            p = p.add((u64::from(mg).count_ones() as usize) * W);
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
    unsafe { (_pdep_u32(pm, lane_base(k)).wrapping_mul((1u32 << k) - 1)) as __mmask8 }
}
#[inline(always)]
fn lane_pages(lm: u32, k: u32) -> u32 {
    let mut t = 0u32;
    for i in 0..k {
        t |= lm >> i;
    }
    unsafe { _pext_u32(t, lane_base(k)) }
}
#[inline(always)]
unsafe fn expand_u64_mask(p: *const u8, lm: __mmask8) -> __m512i {
    unsafe {
        let k = bz64(u64::from(lm).count_ones()) as __mmask8;
        _mm512_maskz_expand_epi64(lm, _mm512_maskz_loadu_epi64(k, p.cast()))
    }
}
#[inline(always)]
unsafe fn wide_and2_k<const K: u32>(
    a: &SiftGrp,
    b: &SiftGrp,
    m: *const u64,
    o: &mut core::mem::MaybeUninit<SiftGrp>,
    buf: *mut u8,
) {
    let step = 8 / K;
    let bytes = (K * 8) as usize;
    unsafe {
        let mw = load_mask4(m);
        let mut d = buf;
        let (gid, pages) = narrow_for_each_chunk(a, b, bytes, step, |j, h, ma, mb, pa, pb, out_p| {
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
        o.write(SiftGrp { gid, w: K * 8, base: 0, n: 0, pages, off: buf });
    }
}
#[inline(always)]
unsafe fn wide_and_count_k<const K: u32>(a: &SiftGrp, b: &SiftGrp) -> u64 {
    let step = 8 / K;
    let bytes = (K * 8) as usize;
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
    unsafe {
        let (a, b) = (&*a, &*b);
        if let Some(width) = common_width(a, b) {
            let o = &mut *o.cast::<core::mem::MaybeUninit<SiftGrp>>();
            narrow_binary!(width, and2, a, b, m, o, buf);
            match width {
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
        o.write(combine(a, b, load_mask4(m), GroupOp::And, buf, |d, x, y| and_wide_inline_avx512(d, x, y)));
    }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_or2_avx512(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        let (a, b) = (&*a, &*b);
        if let Some(width) = common_width(a, b) {
            let o = &mut *o.cast::<core::mem::MaybeUninit<SiftGrp>>();
            narrow_binary!(width, or2, a, b, o, buf);
        }
        o.write(combine(a, b, [!0; 4], GroupOp::Or, buf, |d, x, y| {
            or_wide_inline_avx512(d, x, y);
            true
        }));
    }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_andnot_avx512(a: *const SiftGrp, b: *const SiftGrp, o: *mut SiftGrp, buf: *mut u8) {
    unsafe {
        let (a, b) = (&*a, &*b);
        if let Some(width) = common_width(a, b) {
            let o = &mut *o.cast::<core::mem::MaybeUninit<SiftGrp>>();
            narrow_binary!(width, andnot, a, b, o, buf);
        }
        o.write(combine(a, b, [!0; 4], GroupOp::AndNot, buf, |d, x, y| andnot_wide_inline_avx512(d, x, y)));
    }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_and_count_avx512(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    unsafe {
        let (a, b) = (&*a, &*b);
        if let Some(width) = common_width(a, b) {
            narrow_binary!(width, and_count, a, b);
            match width {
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
        grp_and_count_inline(a.view(), b.view())
    }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_count_mask_avx512(g: *const SiftGrp, m: *const u64) -> u64 {
    unsafe {
        let group = &*g;
        if m.is_null() {
            let p = group.pages;
            let np = (p[0].count_ones() + p[1].count_ones() + p[2].count_ones() + p[3].count_ones()) as usize;
            return bm25_popcount_avx512(group.off, np * (group.w as usize));
        }
        match group.w {
            1 => n8::count_mask(group, m),
            2 => n16::count_mask(group, m),
            4 => n32::count_mask(group, m),
            8 => n64::count_mask(group, m),
            _ => grp_count_mask_inline(group.view(), load_mask4(m), |s| sift_simd::bits::bits_count_bytes_avx512(s)),
        }
    }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_tids_avx512(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    unsafe { grp_tids_inline((*g).view(), load_mask4(m), |i, t| out.add(i as usize).write(t)) }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_ranks_avx512(src: *const SiftGrp, sub: *const SiftGrp, rank: *mut u32) -> u32 {
    unsafe { grp_ranks_inline((*src).view(), (*sub).view(), |i, r| rank.add(i as usize).write(r)) }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_ef_rank_avx512(highs: *const u8, end: *const u8, h: u64, pos: *mut u64) -> u64 {
    unsafe { ef_rank_inline(highs, end, h, pos) }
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
    om_scan: bm25_om_scan_avx512,
};
