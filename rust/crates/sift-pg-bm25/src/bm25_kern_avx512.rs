//! x86-64 AVX-512 BM25 scoring kernels replacing `src/bm25/kernels/avx512.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::ffi::c_int;

use super::bm25_kern::{
    LUT_EXPAND, SIFT_KERN_SLOTS, SIFT_OFFMASK_WORDS, SiftBm25, SiftBm25Kernels, SiftTfPos, bits64,
    bm25_ub_accum_loop, ub_accum_scalar_rs,
};
use super::bm25_kern_avx2::{attr_mask_avx2, expand_pdep_avx2, vm_pext_avx2};

#[inline]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe fn chunks2_avx512(mask: *const u64, p: usize, npages: usize) -> u64 {
    // SAFETY: called inside AVX-512 target feature; `mask` holds `npages * SIFT_OFFMASK_WORDS` u64s.
    unsafe {
        let a = _mm512_loadu_si512(mask.add(p * SIFT_OFFMASK_WORDS).cast());
        let nz = u64::from(_mm512_test_epi16_mask(a, a));
        if p + 1 == npages {
            return nz;
        }
        let b = _mm512_loadu_si512(mask.add((p + 1) * SIFT_OFFMASK_WORDS).cast());
        nz | (u64::from(_mm512_test_epi16_mask(b, b)) << 32)
    }
}

// Macro instead of closure so the body inherits the enclosing `#[target_feature]`.
macro_rules! for_each_chunk_avx512 {
    ($mask:expr, $npages:expr, |$s:ident, $k:ident| $body:block) => {
        let _np = $npages.max(0) as usize;
        let mut _p = 0usize;
        while _p < _np {
            let mut _nz = chunks2_avx512($mask, _p, _np);
            while _nz != 0 {
                let $s = _p * SIFT_KERN_SLOTS + (_nz.trailing_zeros() as usize) * 16;
                let $k = (*$mask.add($s >> 6) >> ($s & 63)) as u16;
                $body
                _nz &= _nz - 1;
            }
            _p += 2;
        }
    };
}

#[inline]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe fn chunk_tf_avx512(tf: *const u8, k: u16) -> __m512 {
    // SAFETY: called inside AVX-512 target feature; `tf` has `SIFT_KERN_PAD` slack.
    unsafe {
        let lo = _mm_loadl_epi64(LUT_EXPAND[(k & 0xFF) as usize].as_ptr().cast());
        let hi = _mm_loadl_epi64(LUT_EXPAND[(k >> 8) as usize].as_ptr().cast());
        let ctl = _mm_unpacklo_epi64(
            lo,
            _mm_add_epi8(hi, _mm_set1_epi8((k & 0xFF).count_ones() as i8)),
        );
        _mm512_cvtepi32_ps(_mm512_cvtepu8_epi32(_mm_shuffle_epi8(
            _mm_loadu_si128(tf.cast()),
            ctl,
        )))
    }
}

#[inline]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe fn bm25_accum_inner_avx512(
    scores: *mut f32,
    mask: *const u64,
    cand: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    // SAFETY: called inside AVX-512 target feature; aligned `scores`/`knorm`.
    unsafe {
        let vw = _mm512_set1_ps(w);
        let one = _mm512_set1_ps(1.0);
        let mut r = 0usize;
        for_each_chunk_avx512!(mask, npages, |s, k| {
            let active = if !cand.is_null() {
                k & ((*cand.add(s >> 6) >> (s & 63)) as u16)
            } else {
                k
            };
            if active != 0 {
                let tf_vec = if tf.is_null() {
                    one
                } else {
                    chunk_tf_avx512(tf.add(r), k)
                };
                let denom = _mm512_maskz_add_ps(active, tf_vec, _mm512_load_ps(knorm.add(s)));
                let contrib = _mm512_mul_ps(vw, _mm512_maskz_div_ps(active, tf_vec, denom));
                _mm512_mask_store_ps(
                    scores.add(s),
                    active,
                    _mm512_maskz_add_ps(active, _mm512_load_ps(scores.add(s)), contrib),
                );
            }
            r += k.count_ones() as usize;
        });
        r as c_int
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_accum_avx512(
    scores: *mut f32,
    mask: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    // SAFETY: AVX-512 enabled; forwards validated pointers.
    unsafe { bm25_accum_inner_avx512(scores, mask, core::ptr::null(), npages, tf, knorm, w) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn bm25_sel_avx512(
    scores: *mut f32,
    mask: *const u64,
    cand: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    // SAFETY: AVX-512 enabled; forwards validated pointers.
    unsafe { bm25_accum_inner_avx512(scores, mask, cand, npages, tf, knorm, w) }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn prune_gt_avx512(
    cand: *mut u64,
    scores: *const f32,
    npages: c_int,
    thr: f32,
) -> c_int {
    // SAFETY: AVX-512 enabled; aligned `scores`.
    unsafe {
        let th = _mm512_set1_ps(thr);
        let mut n = 0i32;
        for_each_chunk_avx512!(cand, npages, |s, k| {
            let g = _mm512_mask_cmp_ps_mask::<_CMP_GT_OQ>(k, _mm512_load_ps(scores.add(s)), th);
            *cand.add(s >> 6) ^= u64::from(k ^ g) << (s & 63);
            n += g.count_ones() as i32;
        });
        n
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn knorm_avx512(
    knorm: *mut f32,
    dl: *const *const u16,
    mask: *const u64,
    npages: c_int,
    bm: *const SiftBm25,
) {
    // SAFETY: AVX-512 enabled; caller guarantees valid `bm`, `dl`, `mask`, and aligned `knorm`.
    unsafe {
        let b = &*bm;
        let c0 = _mm512_set1_ps(b.c0);
        let c1 = _mm512_set1_ps(b.c1);
        for_each_chunk_avx512!(mask, npages, |s, k| {
            let row = (*dl.add(s / SIFT_KERN_SLOTS)).add(s % SIFT_KERN_SLOTS);
            let d = _mm256_maskz_loadu_epi16(k, row.cast());
            let f = _mm512_cvtepi32_ps(_mm512_cvtepu16_epi32(d));
            _mm512_mask_store_ps(knorm.add(s), k, _mm512_add_ps(c0, _mm512_mul_ps(c1, f)));
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn max_merge_avx512(
    scores: *mut f32,
    other: *const f32,
    mask: *const u64,
    npages: c_int,
) {
    // SAFETY: AVX-512 enabled; aligned `scores` and `other`.
    unsafe {
        for_each_chunk_avx512!(mask, npages, |s, k| {
            _mm512_mask_store_ps(
                scores.add(s),
                k,
                _mm512_max_ps(_mm512_load_ps(scores.add(s)), _mm512_load_ps(other.add(s))),
            );
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn ub_accum_avx512(ub: *mut f32, bounds: *const u8, w: f32, n: c_int) {
    // SAFETY: AVX-512 enabled; `ub` and `bounds` cover `n` elements.
    unsafe {
        let vw = _mm512_set1_ps(w);
        bm25_ub_accum_loop!(ub, bounds, w, n, 16, |u: *mut f32, bp: *const u8| {
            let b = _mm512_cvtepi32_ps(_mm512_cvtepu8_epi32(_mm_loadu_si128(bp.cast())));
            _mm512_storeu_ps(u, _mm512_add_ps(_mm512_loadu_ps(u), _mm512_mul_ps(vw, b)));
        });
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn select_gt_avx512(
    slot: *mut u16,
    vals: *mut f32,
    scores: *const f32,
    mask: *const u64,
    npages: c_int,
    theta: f32,
) -> c_int {
    // SAFETY: AVX-512 VBMI2 enabled; `slot`/`vals` have `npages * SIFT_KERN_SLOTS` entries.
    unsafe {
        let th = _mm512_set1_ps(theta);
        let iota = _mm256_setr_epi16(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
        let mut n = 0usize;
        for_each_chunk_avx512!(mask, npages, |s, k| {
            let v = _mm512_load_ps(scores.add(s));
            let g = _mm512_mask_cmp_ps_mask::<_CMP_GT_OQ>(k, v, th);
            if g != 0 {
                _mm512_storeu_ps(vals.add(n), _mm512_maskz_compress_ps(g, v));
                _mm256_storeu_si256(
                    slot.add(n).cast(),
                    _mm256_maskz_compress_epi16(
                        g,
                        _mm256_add_epi16(iota, _mm256_set1_epi16(s as i16)),
                    ),
                );
                n += g.count_ones() as usize;
            }
        });
        n as c_int
    }
}

#[inline]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe fn nibbles64_avx512(nib: *const u8, nb: u32) -> __m512i {
    // SAFETY: called inside AVX-512 VBMI2 target feature; `nib` has `SIFT_KERN_PAD` slack.
    unsafe {
        let q = _mm512_loadu_si512(nib.add((nb >> 1) as usize).cast());
        let x = _mm512_shrdv_epi64(
            q,
            _mm512_alignr_epi64::<1>(q, q),
            _mm512_set1_epi64(i64::from((nb & 1) * 4)),
        );
        let w = _mm512_cvtepu8_epi16(_mm512_castsi512_si256(x));
        _mm512_and_si512(
            _mm512_or_si512(w, _mm512_slli_epi16::<4>(w)),
            _mm512_set1_epi16(0x0F0F),
        )
    }
}

#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn tf_decode_avx512(
    tf: *mut u8,
    l1: *const u8,
    nib: *const u8,
    esc: *const u8,
    pos: *mut SiftTfPos,
    count: u32,
) {
    // SAFETY: AVX-512 VBMI2 enabled; buffers carry `SIFT_KERN_PAD` slack.
    unsafe {
        let one = _mm512_set1_epi8(1);
        let two = _mm512_set1_epi8(2);
        let x17 = _mm512_set1_epi8(17);
        let p = &mut *pos;
        let mut nb = p.nib;
        let mut e = p.esc;
        let mut i = 0u32;
        while i < count {
            let bits = _bzhi_u64(
                bits64(l1, u64::from(p.rank) + u64::from(i)),
                (count - i).min(64),
            );
            let mut v = one;
            if bits != 0 {
                v = _mm512_mask_expand_epi8(
                    one,
                    bits,
                    _mm512_add_epi8(nibbles64_avx512(nib, nb), two),
                );
                nb += _popcnt64(bits as i64) as u32;
                let em = _mm512_mask_cmpeq_epi8_mask(bits, v, x17);
                if em != 0 {
                    v = _mm512_mask_expand_epi8(
                        v,
                        em,
                        _mm512_adds_epu8(_mm512_loadu_si512(esc.add(e as usize).cast()), x17),
                    );
                    e += _popcnt64(em as i64) as u32;
                }
            }
            _mm512_storeu_si512(tf.add(i as usize).cast(), v);
            i += 64;
        }
        p.rank += count;
        p.nib = nb;
        p.esc = e;
    }
}

pub(crate) const BM25_TABLE_AVX512: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_pdep_avx2,
    tf_decode: tf_decode_avx512,
    knorm: knorm_avx512,
    bm25_accum: bm25_accum_avx512,
    bm25_sel: bm25_sel_avx512,
    prune_gt: prune_gt_avx512,
    max_merge: max_merge_avx512,
    ub_accum: ub_accum_avx512,
    select_gt: select_gt_avx512,
    vm_allvisible: vm_pext_avx2,
    attr_mask: attr_mask_avx2,
};
