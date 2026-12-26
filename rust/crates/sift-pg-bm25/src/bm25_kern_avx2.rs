//! x86-64 AVX2 BM25 scoring kernels replacing `src/bm25/kernels/avx2.c`.

#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]

use core::arch::x86_64::*;
use core::ffi::c_int;
use core::ptr;

use super::bm25_kern::{
    LUT_COMPRESS, LUT_EXPAND, LUT_SHIFT16, SIFT_KERN_SLOTS, SIFT_OFFMASK_WORDS,
    SIFT_PAGEMASK_WORDS, SiftAttrCodes, SiftBm25, SiftBm25Kernels, SiftTfPos, attr_mask_scalar_rs,
    bits64, bm25_for_each_knorm_byte, bm25_ub_accum_loop, esc_tf, expand_scalar_rs, ld64,
    rank_bits, ub_accum_scalar_rs, vm_scalar_rs,
};

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe fn bytes_nz_avx2(pm: *const u64) -> u64 {
    // SAFETY: called within `#[target_feature(enable = "avx2,...")]`; `pm` holds 8 u64s (64 bytes).
    unsafe {
        let z = _mm256_setzero_si256();
        let lo = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_loadu_si256(pm.cast()), z)) as u32;
        let hi =
            _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_loadu_si256(pm.add(4).cast()), z)) as u32;
        !((u64::from(hi) << 32) | u64::from(lo))
    }
}

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe fn lanes_avx2(k: u32) -> __m256 {
    let bit = _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128);
    _mm256_castsi256_ps(_mm256_cmpeq_epi32(
        _mm256_and_si256(_mm256_set1_epi32(k as i32), bit),
        bit,
    ))
}

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe fn load_lut8_avx2(t: &[[u8; 8]; 256], k: u32) -> __m128i {
    // SAFETY: `k < 256` and table row has 8 bytes.
    unsafe { _mm_loadl_epi64(t[k as usize].as_ptr().cast()) }
}

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe fn byte_tf_avx2(tf: *const u8, k: u32) -> __m256 {
    // SAFETY: caller guarantees `tf` has 8 readable bytes (via `SIFT_KERN_PAD`).
    unsafe {
        let t = _mm_shuffle_epi8(_mm_loadl_epi64(tf.cast()), load_lut8_avx2(&LUT_EXPAND, k));
        _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(t))
    }
}

// Macro instead of closure so the body inherits the enclosing `#[target_feature]`
// and LLVM inlines every AVX2 intrinsic directly into the loop.
macro_rules! for_each_byte_avx2 {
    ($mask:expr, $npages:expr, |$s:ident, $k:ident| $body:block) => {
        for _p in 0..($npages.max(0) as usize) {
            let mut _nz = bytes_nz_avx2($mask.add(_p * SIFT_OFFMASK_WORDS));
            while _nz != 0 {
                let $s = _p * SIFT_KERN_SLOTS + (_nz.trailing_zeros() as usize) * 8;
                let $k = ((*$mask.add($s >> 6) >> ($s & 63)) & 0xFF) as u32;
                $body
                _nz &= _nz - 1;
            }
        }
    };
}

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe fn bm25_accum_inner_avx2(
    scores: *mut f32,
    mask: *const u64,
    cand: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    // SAFETY: called inside AVX2 target feature with valid aligned `scores` and `knorm`.
    unsafe {
        let vw = _mm256_set1_ps(w);
        let one = _mm256_set1_ps(1.0);
        let mut r = 0usize;
        for_each_byte_avx2!(mask, npages, |s, k| {
            let kc = if cand.is_null() {
                k
            } else {
                k & ((*cand.add(s >> 6) >> (s & 63)) as u32)
            };
            if kc != 0 {
                let lm = lanes_avx2(k);
                let lc = if cand.is_null() { lm } else { lanes_avx2(kc) };
                let t = if tf.is_null() {
                    one
                } else {
                    _mm256_or_ps(_mm256_andnot_ps(lm, one), byte_tf_avx2(tf.add(r), k))
                };
                let denom = _mm256_add_ps(t, _mm256_and_ps(lc, _mm256_load_ps(knorm.add(s))));
                let sc = _mm256_load_ps(scores.add(s));
                let updated = _mm256_add_ps(sc, _mm256_mul_ps(vw, _mm256_div_ps(t, denom)));
                _mm256_store_ps(scores.add(s), _mm256_blendv_ps(sc, updated, lc));
            }
            r += k.count_ones() as usize;
        });
        r as c_int
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_accum_avx2(
    scores: *mut f32,
    mask: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    // SAFETY: AVX2 enabled; forwards validated pointers.
    unsafe { bm25_accum_inner_avx2(scores, mask, ptr::null(), npages, tf, knorm, w) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn bm25_sel_avx2(
    scores: *mut f32,
    mask: *const u64,
    cand: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    // SAFETY: AVX2 enabled; forwards validated pointers.
    unsafe { bm25_accum_inner_avx2(scores, mask, cand, npages, tf, knorm, w) }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn prune_gt_avx2(
    cand: *mut u64,
    scores: *const f32,
    npages: c_int,
    thr: f32,
) -> c_int {
    // SAFETY: AVX2 enabled; caller guarantees valid `cand` and aligned `scores`.
    unsafe {
        let th = _mm256_set1_ps(thr);
        let mut n = 0i32;
        for_each_byte_avx2!(cand, npages, |s, k| {
            let g =
                (_mm256_movemask_ps(_mm256_cmp_ps(_mm256_load_ps(scores.add(s)), th, _CMP_GT_OQ))
                    as u32)
                    & k;
            *cand.add(s >> 6) ^= u64::from(k ^ g) << (s & 63);
            n += g.count_ones() as i32;
        });
        n
    }
}

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe fn dl8_avx2(row: *const u16, b: usize, mut k: u32, last: usize) -> __m128i {
    // SAFETY: called inside AVX2 target feature; `row[..=last]` is readable.
    unsafe {
        if b + 7 <= last {
            return _mm_loadu_si128(row.add(b).cast());
        }
        if last >= 7 {
            return _mm_shuffle_epi8(
                _mm_loadu_si128(row.add(last - 7).cast()),
                _mm_loadu_si128(LUT_SHIFT16[b + 7 - last].as_ptr().cast()),
            );
        }
        let mut tmp = [0u16; 8];
        while k != 0 {
            let bit = k.trailing_zeros() as usize;
            tmp[bit] = *row.add(b + bit);
            k &= k - 1;
        }
        _mm_loadu_si128(tmp.as_ptr().cast())
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn knorm_avx2(
    knorm: *mut f32,
    dl: *const *const u16,
    mask: *const u64,
    npages: c_int,
    bm: *const SiftBm25,
) {
    // SAFETY: AVX2 enabled; caller guarantees valid `bm`, `dl`, `mask`, and aligned `knorm`.
    unsafe {
        let (c0, c1) = (_mm256_set1_ps((*bm).c0), _mm256_set1_ps((*bm).c1));
        bm25_for_each_knorm_byte!(
            knorm,
            dl,
            mask,
            npages,
            bytes_nz_avx2,
            |kp, row, s, k, last| {
                let f = _mm256_cvtepi32_ps(_mm256_cvtepu16_epi32(dl8_avx2(row, s, k, last)));
                let val = _mm256_add_ps(c0, _mm256_mul_ps(c1, f));
                _mm256_store_ps(
                    kp.add(s),
                    _mm256_blendv_ps(_mm256_load_ps(kp.add(s)), val, lanes_avx2(k)),
                );
            }
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn max_merge_avx2(
    scores: *mut f32,
    other: *const f32,
    mask: *const u64,
    npages: c_int,
) {
    // SAFETY: AVX2 enabled; caller guarantees aligned `scores` and `other`.
    unsafe {
        for_each_byte_avx2!(mask, npages, |s, k| {
            let sc = _mm256_load_ps(scores.add(s));
            _mm256_store_ps(
                scores.add(s),
                _mm256_blendv_ps(
                    sc,
                    _mm256_max_ps(sc, _mm256_load_ps(other.add(s))),
                    lanes_avx2(k),
                ),
            );
        });
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn ub_accum_avx2(ub: *mut f32, bounds: *const u8, w: f32, n: c_int) {
    // SAFETY: AVX2 enabled; `ub` and `bounds` cover `n` elements.
    unsafe {
        let vw = _mm256_set1_ps(w);
        bm25_ub_accum_loop!(ub, bounds, w, n, 8, |u: *mut f32, bp: *const u8| {
            let b = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(_mm_loadl_epi64(bp.cast())));
            _mm256_storeu_ps(u, _mm256_add_ps(_mm256_loadu_ps(u), _mm256_mul_ps(vw, b)));
        });
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn select_gt_avx2(
    slot: *mut u16,
    vals: *mut f32,
    scores: *const f32,
    mask: *const u64,
    npages: c_int,
    theta: f32,
) -> c_int {
    // SAFETY: AVX2 enabled; caller guarantees `slot`/`vals` have `npages * SIFT_KERN_SLOTS` capacity.
    unsafe {
        let th = _mm256_set1_ps(theta);
        let mut n = 0usize;
        for_each_byte_avx2!(mask, npages, |s, k| {
            let v = _mm256_load_ps(scores.add(s));
            let g = (_mm256_movemask_ps(_mm256_cmp_ps(v, th, _CMP_GT_OQ)) as u32) & k;
            if g != 0 {
                let ci = load_lut8_avx2(&LUT_COMPRESS, g);
                _mm256_storeu_ps(
                    vals.add(n),
                    _mm256_permutevar8x32_ps(v, _mm256_cvtepu8_epi32(ci)),
                );
                _mm_storeu_si128(
                    slot.add(n).cast(),
                    _mm_add_epi16(_mm_cvtepu8_epi16(ci), _mm_set1_epi16(s as i16)),
                );
                n += g.count_ones() as usize;
            }
        });
        n as c_int
    }
}

#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe fn nibbles64_avx2(out: *mut u8, nib: *const u8, nb: u32) {
    // SAFETY: called inside AVX2 target feature; `nib` has `SIFT_KERN_PAD` trailing bytes.
    unsafe {
        let p = nib.add((nb >> 1) as usize);
        let lo = _mm256_set1_epi16(0x0F0F);
        let two = _mm256_set1_epi8(2);
        let mut x = _mm256_loadu_si256(p.cast());
        if (nb & 1) != 0 {
            x = _mm256_or_si256(
                _mm256_srli_epi64::<4>(x),
                _mm256_slli_epi64::<60>(_mm256_loadu_si256(p.add(8).cast())),
            );
        }
        let w0 = _mm256_cvtepu8_epi16(_mm256_castsi256_si128(x));
        let w1 = _mm256_cvtepu8_epi16(_mm256_extracti128_si256::<1>(x));
        _mm256_storeu_si256(
            out.cast(),
            _mm256_add_epi8(
                _mm256_and_si256(_mm256_or_si256(w0, _mm256_slli_epi16::<4>(w0)), lo),
                two,
            ),
        );
        _mm256_storeu_si256(
            out.add(32).cast(),
            _mm256_add_epi8(
                _mm256_and_si256(_mm256_or_si256(w1, _mm256_slli_epi16::<4>(w1)), lo),
                two,
            ),
        );
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn tf_decode_avx2(
    tf: *mut u8,
    l1: *const u8,
    nib: *const u8,
    esc: *const u8,
    pos: *mut SiftTfPos,
    count: u32,
) {
    // SAFETY: AVX2+BMI2+POPCNT enabled; buffers have `SIFT_KERN_PAD` slack.
    unsafe {
        let one = _mm_set1_epi8(1);
        let x17 = _mm_set1_epi8(17);
        let p = &mut *pos;
        let mut nibs = [0u8; 64 + 16];
        let mut i = 0u32;
        while i < count {
            let bits = _bzhi_u64(
                bits64(l1, u64::from(p.rank) + u64::from(i)),
                (count - i).min(64),
            );
            if bits == 0 {
                let v1 = _mm256_set1_epi8(1);
                _mm256_storeu_si256(tf.add(i as usize).cast(), v1);
                _mm256_storeu_si256(tf.add(i as usize + 32).cast(), v1);
                i += 64;
                continue;
            }
            nibbles64_avx2(nibs.as_mut_ptr(), nib, p.nib);
            p.nib += _popcnt64(bits as i64) as u32;
            let mut k = 0usize;
            for j in (0..64).step_by(8) {
                let b = ((bits >> j) & 0xFF) as u32;
                let v = _mm_max_epu8(
                    _mm_shuffle_epi8(
                        _mm_loadu_si128(nibs.as_ptr().add(k).cast()),
                        load_lut8_avx2(&LUT_EXPAND, b),
                    ),
                    one,
                );
                _mm_storel_epi64(tf.add(i as usize + j).cast(), v);
                k += b.count_ones() as usize;
                let mut em = (_mm_movemask_epi8(_mm_cmpeq_epi8(v, x17)) as u32) & b;
                while em != 0 {
                    let eidx = p.esc as usize;
                    p.esc += 1;
                    *tf.add(i as usize + j + em.trailing_zeros() as usize) = esc_tf(*esc.add(eidx));
                    em &= em - 1;
                }
            }
            i += 64;
        }
        p.rank += count;
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn expand_pdep_avx2(
    out: *mut u64,
    mask: *const u64,
    base: *const u64,
    rankbits: *const u64,
    mut pos: u32,
    nwords: c_int,
) -> c_int {
    // SAFETY: BMI2+POPCNT enabled; caller guarantees `nwords` u64s.
    unsafe {
        let mut left = 0i32;
        for i in 0..(nwords.max(0) as usize) {
            let b = *base.add(i);
            let n = _popcnt64(b as i64) as u32;
            let v = *mask.add(i) & _pdep_u64(rank_bits(rankbits, pos, n), b);
            *out.add(i) = v;
            left += _popcnt64(v as i64);
            pos += n;
        }
        left
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn vm_pext_avx2(pagemask: *mut u64, vmbytes: *const u8) {
    const EVEN: u64 = 0x5555_5555_5555_5555;
    // SAFETY: BMI2 enabled; `vmbytes` holds `16 * SIFT_PAGEMASK_WORDS` bytes.
    unsafe {
        for i in 0..SIFT_PAGEMASK_WORDS {
            let lo = _pext_u64(ld64(vmbytes.add(16 * i)), EVEN);
            let hi = _pext_u64(ld64(vmbytes.add(16 * i + 8)), EVEN);
            *pagemask.add(i) = lo | (hi << 32);
        }
    }
}

#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn attr_mask_avx2(
    mask: *mut u64,
    row: *const u8,
    width: c_int,
    nslots: c_int,
    c: *const SiftAttrCodes,
) {
    if width > 25 {
        // SAFETY: forwards validated arguments to scalar fallback.
        unsafe { attr_mask_scalar_rs(mask, row, width, nslots, c) };
        return;
    }
    if width <= 0 || nslots <= 0 || mask.is_null() || row.is_null() || c.is_null() {
        return;
    }
    let ngroups = (nslots + 7) / 8;
    // SAFETY: AVX2 enabled; `row` and `c->table` carry `SIFT_KERN_PAD` trailing bytes.
    unsafe {
        let codes = &*c;
        let off = _mm256_setr_epi32(
            0,
            width >> 3,
            (2 * width) >> 3,
            (3 * width) >> 3,
            (4 * width) >> 3,
            (5 * width) >> 3,
            (6 * width) >> 3,
            (7 * width) >> 3,
        );
        let sh = _mm256_setr_epi32(
            0,
            width & 7,
            (2 * width) & 7,
            (3 * width) & 7,
            (4 * width) & 7,
            (5 * width) & 7,
            (6 * width) & 7,
            (7 * width) & 7,
        );
        let lim = _mm256_set1_epi32((1i32 << width) - 1);
        let lo1 = _mm256_set1_epi32(codes.lo1 as i32);
        let len1 = _mm256_set1_epi32(codes.hi1.wrapping_sub(codes.lo1) as i32);
        let lo2 = _mm256_set1_epi32(codes.lo2 as i32);
        let len2 = _mm256_set1_epi32(codes.hi2.wrapping_sub(codes.lo2) as i32);
        let unk = _mm256_set1_epi32(codes.unk as i32);
        let mut w = 0i32;
        while w * 64 < nslots {
            let mut pass = !0u64;
            let mut gi = 0i32;
            while gi < 8 && w * 8 + gi < ngroups {
                let g = w * 8 + gi;
                let base_ptr = row.add((g as usize) * (width as usize)).cast::<i32>();
                let raw = _mm256_i32gather_epi32::<1>(base_ptr, off);
                let code = _mm256_and_si256(_mm256_srlv_epi32(raw, sh), lim);
                let mut ok = if !codes.table.is_null() {
                    let idx = _mm256_min_epu32(code, unk);
                    let tv = _mm256_i32gather_epi32::<1>(codes.table.cast::<i32>(), idx);
                    _mm256_xor_si256(
                        _mm256_cmpeq_epi32(
                            _mm256_and_si256(tv, _mm256_set1_epi32(0xFF)),
                            _mm256_setzero_si256(),
                        ),
                        _mm256_set1_epi32(-1),
                    )
                } else {
                    let d1 = _mm256_sub_epi32(code, lo1);
                    let d2 = _mm256_sub_epi32(code, lo2);
                    _mm256_or_si256(
                        _mm256_cmpeq_epi32(_mm256_min_epu32(d1, len1), d1),
                        _mm256_cmpeq_epi32(_mm256_min_epu32(d2, len2), d2),
                    )
                };
                ok = _mm256_or_si256(ok, _mm256_cmpeq_epi32(code, unk));
                let mut m = _mm256_movemask_ps(_mm256_castsi256_ps(ok)) as u32;
                if g == ngroups - 1 && (nslots & 7) != 0 {
                    m |= (!((1u32 << (nslots & 7)) - 1)) & 0xFF;
                }
                let shift = (8 * gi) as u32;
                pass &= !(0xFFu64 << shift) | (u64::from(m) << shift);
                gi += 1;
            }
            *mask.add(w as usize) &= pass;
            w += 1;
        }
    }
    let _ = ptr::null::<u8>();
}

pub(crate) const BM25_TABLE_AVX2: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_pdep_avx2,
    tf_decode: tf_decode_avx2,
    knorm: knorm_avx2,
    bm25_accum: bm25_accum_avx2,
    bm25_sel: bm25_sel_avx2,
    prune_gt: prune_gt_avx2,
    max_merge: max_merge_avx2,
    ub_accum: ub_accum_avx2,
    select_gt: select_gt_avx2,
    vm_allvisible: vm_pext_avx2,
    attr_mask: attr_mask_avx2,
};

pub(crate) const BM25_TABLE_AVX2_NOPDEP: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_scalar_rs,
    tf_decode: tf_decode_avx2,
    knorm: knorm_avx2,
    bm25_accum: bm25_accum_avx2,
    bm25_sel: bm25_sel_avx2,
    prune_gt: prune_gt_avx2,
    max_merge: max_merge_avx2,
    ub_accum: ub_accum_avx2,
    select_gt: select_gt_avx2,
    vm_allvisible: vm_scalar_rs,
    attr_mask: attr_mask_avx2,
};
