#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use super::bm25_kern::{
    LUT_EXPAND, SIFT_KERN_SLOTS, SIFT_OFFMASK_WORDS, SiftBm25, SiftBm25Kernels, block_sel_slices, bm25_simd_io,
    max_merge_slices, prune_gt_slices, select_gt_slices, select_gt_tail, tf_decode_slot, ub_accum_slot,
};
use super::bm25_kern_avx2::{attr_mask_avx2, expand_pdep_avx2};
use crate::seg_abi::OffsetMask;
use core::arch::x86_64::*;
use core::ffi::c_int;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

tf_decode_slot!(
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi2,avx2,bmi1,bmi2,popcnt")]
    tf_decode_avx512 = sift_simd::bm25::tf_decode_avx512
);

bm25_simd_io! {
    load "sse2" load64_u8([u8; 8]) -> __m128i = _mm_loadl_epi64;
    load "avx512f" load512_u64([u64; 8]) -> __m512i = _mm512_loadu_si512;
    load "avx512f" load512_f32([f32; 16]) -> __m512 = _mm512_loadu_ps;
    store "avx" store256_u16([u16; 16], __m256i) = _mm256_storeu_si256;
    store "avx512f" store512_f32([f32; 16], __m512) = _mm512_storeu_ps;
    mstore "avx512f" mask_store512_f32([f32; 16], u16, __m512) = _mm512_mask_storeu_ps;
}
#[inline]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
fn chunks2_avx512(pages: &[OffsetMask], p: usize) -> u64 {
    let a = load512_u64(&pages[p]);
    let nz = u64::from(_mm512_test_epi16_mask(a, a));
    if p + 1 == pages.len() {
        return nz;
    }
    let b = load512_u64(&pages[p + 1]);
    nz | (u64::from(_mm512_test_epi16_mask(b, b)) << 32)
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
    let np = npages.max(0) as usize;
    let (sc_pages, kn_pages, m_pages, c_pages) = unsafe {
        block_sel_slices(
            opt_slice_mut(scores, np * SIFT_KERN_SLOTS),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
            opt_slice(cand, np * SIFT_OFFMASK_WORDS),
            opt_slice(knorm, np * SIFT_KERN_SLOTS),
        )
    };
    let (vw, one) = (_mm512_set1_ps(w), _mm512_set1_ps(1.0));
    let mut r = 0usize;
    for p0 in (0..m_pages.len()).step_by(2) {
        let mut nz = chunks2_avx512(m_pages, p0);
        while nz != 0 {
            let bit = nz.trailing_zeros() as usize;
            let (p, ch) = (p0 + (bit >> 5), bit & 31);
            let k = (m_pages[p][ch >> 2] >> ((ch & 3) * 16)) as u16;
            let active = k & ((c_pages[p][ch >> 2] >> ((ch & 3) * 16)) as u16);
            if active != 0 {
                let sc_b = &mut sc_pages[p].as_chunks_mut::<16>().0[ch];
                let kn_b = &kn_pages[p].as_chunks::<16>().0[ch];
                let tf_vec = if tf.is_null() {
                    one
                } else {
                    let lo = load64_u8(&LUT_EXPAND[(k & 0xFF) as usize]);
                    let hi = load64_u8(&LUT_EXPAND[(k >> 8) as usize]);
                    let ctl = _mm_unpacklo_epi64(lo, _mm_add_epi8(hi, _mm_set1_epi8((k & 0xFF).count_ones() as i8)));
                    let raw = unsafe { _mm_loadu_si128(tf.add(r).cast()) };
                    _mm512_cvtepi32_ps(_mm512_cvtepu8_epi32(_mm_shuffle_epi8(raw, ctl)))
                };
                let denom = _mm512_maskz_add_ps(active, tf_vec, load512_f32(kn_b));
                let contrib = _mm512_mul_ps(vw, _mm512_maskz_div_ps(active, tf_vec, denom));
                let cur = load512_f32(sc_b);
                mask_store512_f32(sc_b, active, _mm512_maskz_add_ps(active, cur, contrib));
            }
            r += k.count_ones() as usize;
            nz &= nz - 1;
        }
    }
    r as i32
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn prune_gt_avx512(cand: *mut u64, scores: *const f32, npages: c_int, thr: f32) -> c_int {
    let np = npages.max(0) as usize;
    let (c_pages, sc_pages) = unsafe {
        prune_gt_slices(opt_slice_mut(cand, np * SIFT_OFFMASK_WORDS), opt_slice(scores, np * SIFT_KERN_SLOTS))
    };
    let th = _mm512_set1_ps(thr);
    let mut n = 0i32;
    for p0 in (0..c_pages.len()).step_by(2) {
        let mut nz = chunks2_avx512(c_pages, p0);
        while nz != 0 {
            let bit = nz.trailing_zeros() as usize;
            let (p, ch) = (p0 + (bit >> 5), bit & 31);
            let k = (c_pages[p][ch >> 2] >> ((ch & 3) * 16)) as u16;
            let g = _mm512_mask_cmp_ps_mask::<_CMP_GT_OQ>(k, load512_f32(&sc_pages[p].as_chunks::<16>().0[ch]), th);
            c_pages[p][ch >> 2] ^= u64::from(k ^ g) << ((ch & 3) * 16);
            n += g.count_ones() as i32;
            nz &= nz - 1;
        }
    }
    n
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
    let np = npages.max(0) as usize;
    let (c0, c1, kn_pages, m_pages, dl_ptrs) = unsafe {
        (
            _mm512_set1_ps((*bm).c0),
            _mm512_set1_ps((*bm).c1),
            opt_slice_mut(knorm, np * SIFT_KERN_SLOTS).as_chunks_mut::<SIFT_KERN_SLOTS>().0,
            opt_slice(mask, np * SIFT_OFFMASK_WORDS).as_chunks::<SIFT_OFFMASK_WORDS>().0,
            opt_slice(dl, np),
        )
    };
    for p0 in (0..m_pages.len()).step_by(2) {
        let mut nz = chunks2_avx512(m_pages, p0);
        while nz != 0 {
            let bit = nz.trailing_zeros() as usize;
            let (p, ch) = (p0 + (bit >> 5), bit & 31);
            let k = (m_pages[p][ch >> 2] >> ((ch & 3) * 16)) as u16;
            let d = unsafe { _mm256_maskz_loadu_epi16(k, dl_ptrs[p].add(ch * 16).cast()) };
            let f = _mm512_cvtepi32_ps(_mm512_cvtepu16_epi32(d));
            mask_store512_f32(&mut kn_pages[p].as_chunks_mut::<16>().0[ch], k, _mm512_add_ps(c0, _mm512_mul_ps(c1, f)));
            nz &= nz - 1;
        }
    }
}
#[inline(never)]
#[target_feature(
    enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
)]
unsafe extern "C" fn max_merge_avx512(scores: *mut f32, other: *const f32, mask: *const u64, npages: c_int) {
    let np = npages.max(0) as usize;
    let (sc_pages, oth_pages, m_pages) = unsafe {
        max_merge_slices(
            opt_slice_mut(scores, np * SIFT_KERN_SLOTS),
            opt_slice(other, np * SIFT_KERN_SLOTS),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
        )
    };
    for p0 in (0..m_pages.len()).step_by(2) {
        let mut nz = chunks2_avx512(m_pages, p0);
        while nz != 0 {
            let bit = nz.trailing_zeros() as usize;
            let (p, ch) = (p0 + (bit >> 5), bit & 31);
            let k = (m_pages[p][ch >> 2] >> ((ch & 3) * 16)) as u16;
            let sc_b = &mut sc_pages[p].as_chunks_mut::<16>().0[ch];
            let cur = load512_f32(sc_b);
            mask_store512_f32(sc_b, k, _mm512_max_ps(cur, load512_f32(&oth_pages[p].as_chunks::<16>().0[ch])));
            nz &= nz - 1;
        }
    }
}
ub_accum_slot!(
    #[target_feature(
        enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx512vbmi,avx512vbmi2,avx512vpopcntdq,avx2,bmi1,bmi2,popcnt"
    )]
    ub_accum_avx512 = sift_simd::bm25::ub_accum_avx512
);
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
    let np = npages.max(0) as usize;
    let slots = np * SIFT_KERN_SLOTS;
    let (slot, vals, sc_pages, m_pages) = unsafe {
        select_gt_slices(
            opt_slice_mut(slot, slots),
            opt_slice_mut(vals, slots),
            opt_slice(scores, slots),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
        )
    };
    let th = _mm512_set1_ps(theta);
    let iota = _mm256_setr_epi16(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
    let mut n = 0usize;
    for p0 in (0..m_pages.len()).step_by(2) {
        let mut nz = chunks2_avx512(m_pages, p0);
        while nz != 0 {
            let bit = nz.trailing_zeros() as usize;
            let (p, ch) = (p0 + (bit >> 5), bit & 31);
            let k = (m_pages[p][ch >> 2] >> ((ch & 3) * 16)) as u16;
            let sc_b = &sc_pages[p].as_chunks::<16>().0[ch];
            let v = load512_f32(sc_b);
            let g = _mm512_mask_cmp_ps_mask::<_CMP_GT_OQ>(k, v, th);
            if g != 0 {
                let s = p * SIFT_KERN_SLOTS + ch * 16;
                if let (Some(vo), Some(so)) = (vals[n..].first_chunk_mut::<16>(), slot[n..].first_chunk_mut::<16>()) {
                    store512_f32(vo, _mm512_maskz_compress_ps(g, v));
                    store256_u16(
                        so,
                        _mm256_maskz_compress_epi16(g, _mm256_add_epi16(iota, _mm256_set1_epi16(s as i16))),
                    );
                    n += g.count_ones() as usize;
                } else {
                    select_gt_tail(slot, vals, &mut n, s, sc_b, u32::from(g));
                }
            }
            nz &= nz - 1;
        }
    }
    n as i32
}
pub(crate) const BM25_TABLE_AVX512: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_pdep_avx2,
    tf_decode: tf_decode_avx512,
    knorm: knorm_avx512,
    bm25_sel: bm25_sel_avx512,
    prune_gt: prune_gt_avx512,
    max_merge: max_merge_avx512,
    ub_accum: ub_accum_avx512,
    select_gt: select_gt_avx512,
    attr_mask: attr_mask_avx2,
};
