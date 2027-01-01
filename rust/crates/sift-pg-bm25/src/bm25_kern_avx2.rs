#![cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use super::bm25_kern::{
    LUT_COMPRESS, LUT_EXPAND, LUT_SHIFT16, SIFT_KERN_SLOTS, SIFT_OFFMASK_WORDS, SiftAttrCodes, SiftBm25, SiftBm25Kernels,
    attr_mask_scalar_rs, block_sel_slices, bm25_simd_io, call_expand, expand_scalar_rs, for_each_knorm_byte,
    max_merge_slices, prune_gt_slices, select_gt_slices, select_gt_tail, tf_decode_slot, ub_accum_slot,
};
use crate::seg_abi::OffsetMask;
use core::arch::x86_64::*;
use core::ffi::c_int;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

tf_decode_slot!(
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    tf_decode_avx2 = sift_simd::bm25::tf_decode_avx2
);

bm25_simd_io! {
    load "sse2" load64_u8([u8; 8]) -> __m128i = _mm_loadl_epi64;
    load "sse2" load128_u8([u8; 16]) -> __m128i = _mm_loadu_si128;
    load "sse2" load128_u16([u16; 8]) -> __m128i = _mm_loadu_si128;
    load "avx" load256_u64([u64; 4]) -> __m256i = _mm256_loadu_si256;
    load "avx" load256_f32([f32; 8]) -> __m256 = _mm256_loadu_ps;
    store "sse2" store128_u16([u16; 8], __m128i) = _mm_storeu_si128;
    store "avx" store256_f32([f32; 8], __m256) = _mm256_storeu_ps;
}
#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
fn bytes_nz_avx2(pm: &OffsetMask) -> u64 {
    let z = _mm256_setzero_si256();
    let q = pm.as_chunks::<4>().0;
    let lo = _mm256_movemask_epi8(_mm256_cmpeq_epi8(load256_u64(&q[0]), z)) as u32;
    let hi = _mm256_movemask_epi8(_mm256_cmpeq_epi8(load256_u64(&q[1]), z)) as u32;
    !((u64::from(hi) << 32) | u64::from(lo))
}
#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
fn lanes_avx2(k: u32) -> __m256 {
    let bit = _mm256_setr_epi32(1, 2, 4, 8, 16, 32, 64, 128);
    _mm256_castsi256_ps(_mm256_cmpeq_epi32(_mm256_and_si256(_mm256_set1_epi32(k as i32), bit), bit))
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
    let np = npages.max(0) as usize;
    let (sc_pages, kn_pages, m_pages, c_pages) = unsafe {
        block_sel_slices(
            opt_slice_mut(scores, np * SIFT_KERN_SLOTS),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
            opt_slice(cand, np * SIFT_OFFMASK_WORDS),
            opt_slice(knorm, np * SIFT_KERN_SLOTS),
        )
    };
    let (vw, one) = (_mm256_set1_ps(w), _mm256_set1_ps(1.0));
    let mut r = 0usize;
    for (((sc_pg, kn_pg), m_pg), c_pg) in sc_pages.iter_mut().zip(kn_pages).zip(m_pages).zip(c_pages) {
        let (sc_b, kn_b) = (sc_pg.as_chunks_mut::<8>().0, kn_pg.as_chunks::<8>().0);
        let mut nz = bytes_nz_avx2(m_pg);
        while nz != 0 {
            let b = (nz.trailing_zeros() as usize) & 63;
            let sh = (b * 8) & 63;
            let k = ((m_pg[b >> 3] >> sh) & 0xFF) as u32;
            let kc = k & ((c_pg[b >> 3] >> sh) as u32);
            if kc != 0 {
                let (lm, lc) = (lanes_avx2(k), lanes_avx2(kc));
                let t = if tf.is_null() {
                    one
                } else {
                    let sh = _mm_shuffle_epi8(
                        unsafe { _mm_loadl_epi64(tf.add(r).cast()) },
                        load64_u8(&LUT_EXPAND[k as usize]),
                    );
                    _mm256_or_ps(_mm256_andnot_ps(lm, one), _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(sh)))
                };
                let denom = _mm256_add_ps(t, _mm256_and_ps(lc, load256_f32(&kn_b[b])));
                let sc = load256_f32(&sc_b[b]);
                let updated = _mm256_add_ps(sc, _mm256_mul_ps(vw, _mm256_div_ps(t, denom)));
                store256_f32(&mut sc_b[b], _mm256_blendv_ps(sc, updated, lc));
            }
            r += k.count_ones() as usize;
            nz &= nz - 1;
        }
    }
    r as i32
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn prune_gt_avx2(cand: *mut u64, scores: *const f32, npages: c_int, thr: f32) -> c_int {
    let np = npages.max(0) as usize;
    let (c_pages, sc_pages) = unsafe {
        prune_gt_slices(
            opt_slice_mut(cand, np * SIFT_OFFMASK_WORDS),
            opt_slice(scores, np * SIFT_KERN_SLOTS),
        )
    };
    let th = _mm256_set1_ps(thr);
    let mut n = 0i32;
    for (c_pg, sc_pg) in c_pages.iter_mut().zip(sc_pages) {
        let sc_b = sc_pg.as_chunks::<8>().0;
        let mut nz = bytes_nz_avx2(c_pg);
        while nz != 0 {
            let b = (nz.trailing_zeros() as usize) & 63;
            let sh = (b * 8) & 63;
            let word = &mut c_pg[b >> 3];
            let k = ((*word >> sh) & 0xFF) as u32;
            let g = (_mm256_movemask_ps(_mm256_cmp_ps::<_CMP_GT_OQ>(load256_f32(&sc_b[b]), th)) as u32) & k;
            *word ^= u64::from(k ^ g) << sh;
            n += g.count_ones() as i32;
            nz &= nz - 1;
        }
    }
    n
}
#[inline]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
fn dl8_avx2(row: &[u16], b: usize, mut k: u32) -> __m128i {
    if let Some(chunk) = row.get(b..b + 8).and_then(|s| s.first_chunk::<8>()) {
        return load128_u16(chunk);
    }
    if let Some(tail) = row.last_chunk::<8>() {
        return _mm_shuffle_epi8(load128_u16(tail), load128_u8(&LUT_SHIFT16[(b + 8) - row.len()]));
    }
    let mut tmp = [0u16; 8];
    while k != 0 {
        let bit = k.trailing_zeros() as usize;
        tmp[bit] = row[b + bit];
        k &= k - 1;
    }
    load128_u16(&tmp)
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
    unsafe {
        let np = npages.max(0) as usize;
        let rows = opt_slice(dl, np);
        for_each_knorm_byte(
            opt_slice_mut(knorm, np * SIFT_KERN_SLOTS),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
            &*bm,
            |page, len| opt_slice(rows[page], len),
            |pm| bytes_nz_avx2(pm),
            |kp, row, s, k, c0, c1| {
                let f = _mm256_cvtepi32_ps(_mm256_cvtepu16_epi32(dl8_avx2(row, s, k)));
                let val = _mm256_add_ps(_mm256_set1_ps(c0), _mm256_mul_ps(_mm256_set1_ps(c1), f));
                let cur = load256_f32(kp);
                store256_f32(kp, _mm256_blendv_ps(cur, val, lanes_avx2(k)));
            },
        );
    }
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
unsafe extern "C" fn max_merge_avx2(scores: *mut f32, other: *const f32, mask: *const u64, npages: c_int) {
    let np = npages.max(0) as usize;
    let (sc_pages, oth_pages, m_pages) = unsafe {
        max_merge_slices(
            opt_slice_mut(scores, np * SIFT_KERN_SLOTS),
            opt_slice(other, np * SIFT_KERN_SLOTS),
            opt_slice(mask, np * SIFT_OFFMASK_WORDS),
        )
    };
    for ((sc_pg, oth_pg), m_pg) in sc_pages.iter_mut().zip(oth_pages).zip(m_pages) {
        let (sc_b, oth_b) = (sc_pg.as_chunks_mut::<8>().0, oth_pg.as_chunks::<8>().0);
        let mut nz = bytes_nz_avx2(m_pg);
        while nz != 0 {
            let b = (nz.trailing_zeros() as usize) & 63;
            let k = ((m_pg[b >> 3] >> ((b * 8) & 63)) & 0xFF) as u32;
            let sc = load256_f32(&sc_b[b]);
            store256_f32(&mut sc_b[b], _mm256_blendv_ps(sc, _mm256_max_ps(sc, load256_f32(&oth_b[b])), lanes_avx2(k)));
            nz &= nz - 1;
        }
    }
}
ub_accum_slot!(
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    ub_accum_avx2 = sift_simd::bm25::ub_accum_avx2
);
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
    let th = _mm256_set1_ps(theta);
    let mut n = 0usize;
    for (p, (sc_pg, m_pg)) in sc_pages.iter().zip(m_pages).enumerate() {
        let sc_b = sc_pg.as_chunks::<8>().0;
        let mut nz = bytes_nz_avx2(m_pg);
        while nz != 0 {
            let b = (nz.trailing_zeros() as usize) & 63;
            let k = ((m_pg[b >> 3] >> ((b * 8) & 63)) & 0xFF) as u32;
            let v = load256_f32(&sc_b[b]);
            let g = (_mm256_movemask_ps(_mm256_cmp_ps::<_CMP_GT_OQ>(v, th)) as u32) & k;
            if g != 0 {
                let s = p * SIFT_KERN_SLOTS + b * 8;
                if let (Some(vo), Some(so)) = (vals[n..].first_chunk_mut::<8>(), slot[n..].first_chunk_mut::<8>()) {
                    let ci = load64_u8(&LUT_COMPRESS[g as usize]);
                    store256_f32(vo, _mm256_permutevar8x32_ps(v, _mm256_cvtepu8_epi32(ci)));
                    store128_u16(so, _mm_add_epi16(_mm_cvtepu8_epi16(ci), _mm_set1_epi16(s as i16)));
                    n += g.count_ones() as usize;
                } else {
                    select_gt_tail(slot, vals, &mut n, s, &sc_b[b], g);
                }
            }
            nz &= nz - 1;
        }
    }
    n as i32
}
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub(crate) unsafe extern "C" fn expand_pdep_avx2(
    out: *mut u64,
    mask: *const u64,
    base: *const u64,
    rankbits: *const u64,
    pos: u32,
    nwords: c_int,
) -> c_int {
    let nw = nwords.max(0) as usize;
    let total: u32 = unsafe { opt_slice(base, nw) }.iter().map(|b| b.count_ones()).sum();
    let rb = if total == 0 { 0 } else { (pos as usize + total as usize).div_ceil(64) };
    unsafe {
        call_expand(
            opt_slice_mut(out, nw),
            opt_slice(mask, nw),
            opt_slice(base, nw),
            opt_slice(rankbits, rb),
            pos,
            |o, inp| sift_simd::bm25::expand_pdep_avx2(o, inp),
        )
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
    unsafe {
        if width > 25 {
            attr_mask_scalar_rs(mask, row, width, nslots, c);
            return;
        }
        if width <= 0 || nslots <= 0 || mask.is_null() || row.is_null() || c.is_null() {
            return;
        }
        let ngroups = (nslots + 7) / 8;
        let (codes, mask_s) = (&*c, opt_slice_mut(mask, ((nslots.max(0) + 63) / 64) as usize));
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
        let (lim, unk) = (_mm256_set1_epi32((1i32 << width) - 1), _mm256_set1_epi32(codes.unk as i32));
        let (lo1, len1) =
            (_mm256_set1_epi32(codes.lo1 as i32), _mm256_set1_epi32(codes.hi1.wrapping_sub(codes.lo1) as i32));
        let (lo2, len2) =
            (_mm256_set1_epi32(codes.lo2 as i32), _mm256_set1_epi32(codes.hi2.wrapping_sub(codes.lo2) as i32));
        for (w, m_word) in mask_s.iter_mut().enumerate() {
            let mut pass = !0u64;
            for gi in 0..8.min(ngroups - (w as i32) * 8) {
                let g = (w as i32) * 8 + gi;
                let raw = _mm256_i32gather_epi32::<1>(row.add((g as usize) * (width as usize)).cast(), off);
                let code = _mm256_and_si256(_mm256_srlv_epi32(raw, sh), lim);
                let hit = if !codes.table.is_null() {
                    let tv = _mm256_i32gather_epi32::<1>(codes.table.cast(), _mm256_min_epu32(code, unk));
                    _mm256_xor_si256(
                        _mm256_cmpeq_epi32(_mm256_and_si256(tv, _mm256_set1_epi32(0xFF)), _mm256_setzero_si256()),
                        _mm256_set1_epi32(-1),
                    )
                } else {
                    let (d1, d2) = (_mm256_sub_epi32(code, lo1), _mm256_sub_epi32(code, lo2));
                    _mm256_or_si256(
                        _mm256_cmpeq_epi32(_mm256_min_epu32(d1, len1), d1),
                        _mm256_cmpeq_epi32(_mm256_min_epu32(d2, len2), d2),
                    )
                };
                let ok = _mm256_or_si256(hit, _mm256_cmpeq_epi32(code, unk));
                let mut m = _mm256_movemask_ps(_mm256_castsi256_ps(ok)) as u32;
                if g == ngroups - 1 && (nslots & 7) != 0 {
                    m |= (!((1u32 << (nslots & 7)) - 1)) & 0xFF;
                }
                let shift = (8 * gi) as u32;
                pass &= !(0xFFu64 << shift) | (u64::from(m) << shift);
            }
            *m_word &= pass;
        }
    }
}
pub(crate) const BM25_TABLE_AVX2: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_pdep_avx2,
    tf_decode: tf_decode_avx2,
    knorm: knorm_avx2,
    bm25_sel: bm25_sel_avx2,
    prune_gt: prune_gt_avx2,
    max_merge: max_merge_avx2,
    ub_accum: ub_accum_avx2,
    select_gt: select_gt_avx2,
    attr_mask: attr_mask_avx2,
};
pub(crate) const BM25_TABLE_AVX2_NOPDEP: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_scalar_rs,
    tf_decode: tf_decode_avx2,
    knorm: knorm_avx2,
    bm25_sel: bm25_sel_avx2,
    prune_gt: prune_gt_avx2,
    max_merge: max_merge_avx2,
    ub_accum: ub_accum_avx2,
    select_gt: select_gt_avx2,
    attr_mask: attr_mask_avx2,
};
