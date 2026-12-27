//! AArch64 NEON BM25 bitmap kernels backing `sift_kern_neon`,
//! replacing `src/bm25/bitmap/neon.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]

use core::arch::aarch64::*;
use core::ffi::c_int;

use crate::bm25::simd::EfPackArgs;
use crate::bm25::simd::GrpScanOut;
use crate::bm25::simd::PostwOut;
use crate::bm25::simd::SIFT_GROUP_PAGES;
use crate::bm25::simd::SIFT_GROUP_SHIFT;
use crate::bm25::simd::SiftGrp;
use crate::bm25::simd::SiftKernels;
use crate::bm25::simd::and_wide_gen;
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
use crate::bm25::simd::max_off_tail;
use crate::bm25::simd::om_scan_tail;
use crate::bm25::simd::or_wide_gen;
use crate::bm25::simd::popcount_words_inline;

#[inline(never)]
unsafe extern "C" fn bm25_popcount_neon(p: *const u8, n: usize) -> u64 {
    if n < 64 {
        // SAFETY: caller guarantees `p[..n]`.
        return unsafe { popcount_words_inline(p, n) };
    }
    // SAFETY: AArch64 NEON baseline; `i + 64 <= n`.
    unsafe {
        let mut acc = vdupq_n_u64(0);
        let mut i = 0usize;
        while i + 64 <= n {
            let mut a16 = vdupq_n_u16(0);
            let lim = (i + 64 * 1000).min(n);
            while i + 64 <= lim {
                let c = vaddq_u8(
                    vaddq_u8(
                        vcntq_u8(vld1q_u8(p.add(i))),
                        vcntq_u8(vld1q_u8(p.add(i + 16))),
                    ),
                    vaddq_u8(
                        vcntq_u8(vld1q_u8(p.add(i + 32))),
                        vcntq_u8(vld1q_u8(p.add(i + 48))),
                    ),
                );
                a16 = vpadalq_u8(a16, c);
                i += 64;
            }
            acc = vpadalq_u32(acc, vpaddlq_u16(a16));
        }
        vaddvq_u64(acc) + popcount_words_inline(p.add(i), n - i)
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_and2_neon(
    a: *const SiftGrp,
    b: *const SiftGrp,
    m: *const u64,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: caller guarantees valid groups and output buffer.
    unsafe { grp_and2_inline(a, b, m, o, buf, |d, x, y, w| and_wide_gen(d, x, y, w)) };
}

#[inline(never)]
unsafe extern "C" fn bm25_or2_neon(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: caller guarantees valid groups and output buffer.
    unsafe {
        grp_or2_inline(a, b, o, buf, |d, x, wx, y, wy, w| {
            or_wide_gen(d, x, wx, y, wy, w);
        });
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_andnot_neon(
    a: *const SiftGrp,
    b: *const SiftGrp,
    o: *mut SiftGrp,
    buf: *mut u8,
) {
    // SAFETY: caller guarantees valid groups and output buffer.
    unsafe {
        grp_andnot_inline(a, b, o, buf, |d, x, y, wy, w| {
            andnot_wide_gen(d, x, y, wy, w)
        });
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_and_count_neon(a: *const SiftGrp, b: *const SiftGrp) -> u64 {
    // SAFETY: caller guarantees valid groups.
    unsafe { grp_and_count_inline(a, b) }
}

#[inline(never)]
unsafe extern "C" fn bm25_count_mask_neon(g: *const SiftGrp, m: *const u64) -> u64 {
    // SAFETY: caller guarantees valid group and optional mask.
    unsafe { grp_count_mask_inline(g, m, |p, n| bm25_popcount_neon(p, n)) }
}

#[inline(never)]
unsafe extern "C" fn bm25_tids_neon(g: *const SiftGrp, m: *const u64, out: *mut u64) -> u32 {
    // SAFETY: caller guarantees valid group and output buffer.
    unsafe { grp_tids_inline(g, m, out) }
}

#[inline(never)]
unsafe extern "C" fn bm25_ranks_neon(
    src: *const SiftGrp,
    sub: *const SiftGrp,
    rank: *mut u32,
) -> u32 {
    // SAFETY: caller guarantees valid groups and rank buffer.
    unsafe { grp_ranks_inline(src, sub, rank) }
}

#[inline(never)]
unsafe extern "C" fn bm25_vop_neon(o: *mut u64, a: *const u64, b: *const u64, n: usize, op: c_int) {
    // SAFETY: AArch64 NEON baseline; raw pointers allow aliasing.
    unsafe {
        crate::bm25_vop_vec_body!(
            o,
            a,
            b,
            n,
            op,
            2,
            vld1q_u64,
            vst1q_u64,
            vandq_u64,
            vorrq_u64,
            |vb, va| vbicq_u64(va, vb)
        );
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_ef_rank_neon(
    highs: *const u8,
    end: *const u8,
    h: u64,
    pos: *mut u64,
) -> u64 {
    // SAFETY: caller guarantees `highs..end` and writable `pos`.
    unsafe { ef_rank_inline(highs, end, h, pos) }
}

#[inline(never)]
unsafe extern "C" fn bm25_tids_below_neon(t: *const u64, n: u32, lim: u64) -> u32 {
    // SAFETY: AArch64 NEON baseline; caller guarantees `t[..n]`.
    unsafe {
        let vlim = vdupq_n_u64(lim);
        let mut acc = vdupq_n_u64(0);
        let mut j = 0u32;
        while j + 2 <= n {
            acc = vsubq_u64(acc, vcltq_u64(vld1q_u64(t.add(j as usize)), vlim));
            j += 2;
        }
        let mut c = vaddvq_u64(acc) as u32;
        while j < n {
            c += u32::from(*t.add(j as usize) < lim);
            j += 1;
        }
        c
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_max_off_neon(t: *const u64, n: u32) -> u32 {
    // SAFETY: AArch64 NEON baseline; caller guarantees `t[..n]`.
    unsafe {
        let mask = vdupq_n_u64(0xFFFF);
        let mut vmax = vdupq_n_u32(1);
        let mut i = 0u32;
        while i + 2 <= n {
            vmax = vmaxq_u32(
                vmax,
                vreinterpretq_u32_u64(vandq_u64(vld1q_u64(t.add(i as usize)), mask)),
            );
            i += 2;
        }
        max_off_tail(t, i, n, vmaxvq_u32(vmax))
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_grp_scan_neon(
    t: *const u64,
    n: u32,
    gid: u32,
    cnt: *mut u32,
    npages: *mut u32,
    maxoff: *mut u32,
) {
    // SAFETY: AArch64 NEON baseline; caller guarantees `t[..n]` and writable outputs.
    unsafe {
        let vgid = vdupq_n_u64(u64::from(gid));
        let m_off = vdupq_n_u64(0xFFFF);
        let m_pg = vdupq_n_u64(SIFT_GROUP_PAGES - 1);
        let mut vmax = vdupq_n_u32(0);
        let mut prev_pg = vdupq_n_u64(u64::MAX);
        let (mut j, mut np) = (0u32, 0u32);
        while j + 2 <= n {
            let v = vld1q_u64(t.add(j as usize));
            let eqg = vceqq_u64(vshrq_n_u64(v, 16 + SIFT_GROUP_SHIFT as i32), vgid);
            if vminvq_u32(vreinterpretq_u32_u64(eqg)) == 0 {
                break;
            }
            vmax = vmaxq_u32(vmax, vreinterpretq_u32_u64(vandq_u64(v, m_off)));
            let pg = vandq_u64(vshrq_n_u64(v, 16), m_pg);
            let shifted = vextq_u64(prev_pg, pg, 1);
            let eqp = vceqq_u64(pg, shifted);
            np += (2u64.wrapping_sub(0u64.wrapping_sub(vaddvq_u64(eqp)))) as u32;
            prev_pg = pg;
            j += 2;
        }
        let mo = vmaxvq_u32(vmax);
        let last = if j > 0 {
            vgetq_lane_u64(prev_pg, 1) as u32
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
unsafe extern "C" fn bm25_ef_pack_neon(
    t: *const u64,
    cnt: u32,
    ob: u32,
    x0: u64,
    l: u32,
    lows: *mut u8,
    highs: *mut u8,
) {
    let args = EfPackArgs::new(t, cnt, ob, x0, l, lows, highs);
    // SAFETY: AArch64 NEON baseline; caller guarantees `t[..cnt]`, `lows`, and `highs`.
    unsafe {
        let shifts = (vdupq_n_s64(i64::from(ob)), vdupq_n_s64(-i64::from(l)));
        let k01: [u64; 2] = [0, 1];
        crate::bm25_ef_pack_vec_body!(
            args,
            2,
            (vld1q_u64, vst1q_u64, vdupq_n_u64, vld1q_u64(k01.as_ptr())),
            (
                vshlq_u64,
                vshlq_u64,
                |v| vshrq_n_u64(v, 16),
                vandq_u64,
                vorrq_u64,
                vsubq_u64,
                vaddq_u64
            ),
            (shifts.0, shifts.1)
        );
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_om_scan_neon(
    om: *const u64,
    nwords: u32,
    count: *mut u32,
    maxbit: *mut u32,
) {
    // SAFETY: caller guarantees `om[..nwords]` and writable outputs.
    unsafe { om_scan_tail(om, 0, nwords, (0, 1), count, maxbit) };
}

#[inline(never)]
unsafe extern "C" fn bm25_postw_stats_neon(
    bound: *const u8,
    tf: *const u8,
    n: u32,
    max_bound: *mut u8,
    nnib: *mut u32,
    nesc: *mut u32,
) {
    // SAFETY: AArch64 NEON baseline; caller guarantees `bound[..n]`, `tf[..n]`, and writable outputs.
    unsafe {
        let v1 = vdupq_n_u8(1);
        let v17 = vdupq_n_u8(17);
        let mut vmax = vdupq_n_u8(*max_bound);
        let (mut nb, mut ne, mut i) = (0u32, 0u32, 0u32);
        while i + 16 <= n {
            let vt = vld1q_u8(tf.add(i as usize));
            vmax = vmaxq_u8(vmax, vld1q_u8(bound.add(i as usize)));
            nb += u32::from(vaddvq_u8(vshrq_n_u8(vcgtq_u8(vt, v1), 7)));
            ne += u32::from(vaddvq_u8(vshrq_n_u8(vcgeq_u8(vt, v17), 7)));
            i += 16;
        }
        finish_postw_stats(
            bound,
            tf,
            i,
            n,
            (vmaxvq_u8(vmax), nb, ne),
            PostwOut {
                max_bound,
                nnib,
                nesc,
            },
        );
    }
}

#[inline(never)]
unsafe extern "C" fn bm25_bmw_minmax_neon(
    tf: *const u8,
    dl: *const u16,
    n: u32,
    dl_unknown: c_int,
    max_tf: *mut u8,
    min_dl: *mut u16,
) {
    // SAFETY: AArch64 NEON baseline; caller guarantees `tf[..n]`, optional `dl[..n]`, and writable outputs.
    unsafe {
        crate::bm25_bmw_minmax_vec_body!(
            tf,
            dl,
            n,
            dl_unknown,
            max_tf,
            min_dl,
            16,
            8,
            vdupq_n_u8(0),
            vld1q_u8,
            vmaxq_u8,
            vmaxvq_u8,
            vdupq_n_u16(u16::MAX),
            vld1q_u16,
            vminq_u16,
            vminvq_u16
        );
    }
}

pub const NEON_TABLE: SiftKernels = SiftKernels {
    popcount: bm25_popcount_neon,
    and2: bm25_and2_neon,
    or2: bm25_or2_neon,
    andnot: bm25_andnot_neon,
    and_count: bm25_and_count_neon,
    count_mask: bm25_count_mask_neon,
    tids: bm25_tids_neon,
    ranks: bm25_ranks_neon,
    vop: bm25_vop_neon,
    ef_rank: bm25_ef_rank_neon,
    tids_below: bm25_tids_below_neon,
    max_off: bm25_max_off_neon,
    grp_scan: bm25_grp_scan_neon,
    ef_pack: bm25_ef_pack_neon,
    om_scan: bm25_om_scan_neon,
    postw_stats: bm25_postw_stats_neon,
    bmw_minmax: bm25_bmw_minmax_neon,
};
