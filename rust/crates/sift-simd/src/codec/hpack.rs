//! x86_64 AVX2 horizontally bit-packed (`hpack`) filter kernels.

use core::arch::x86_64::{
    __m128i, __m256i, _mm_setzero_si128, _mm256_and_si256, _mm256_blend_epi32, _mm256_castsi128_si256,
    _mm256_castsi256_ps, _mm256_cmpeq_epi32, _mm256_inserti128_si256, _mm256_min_epu32, _mm256_movemask_ps,
    _mm256_or_si256, _mm256_permutevar8x32_epi32, _mm256_set1_epi32, _mm256_set1_epi64x, _mm256_setr_epi32,
    _mm256_setzero_si256, _mm256_shuffle_epi8, _mm256_srlv_epi32, _mm256_srlv_epi64, _mm256_sub_epi32,
};

use crate::vec_x86::{gather_bitmap32_avx2, load128, load256};

#[inline]
#[target_feature(enable = "sse2")]
fn load128_at(p: &[u8], off: usize) -> __m128i {
    p.get(off..).and_then(<[u8]>::first_chunk::<16>).map_or_else(|| _mm_setzero_si128(), |c| load128(c))
}

#[inline(always)]
fn hpack_words<const G: usize>(
    packed: &[u8],
    dst: &mut [u64],
    bits: usize,
    mut group: impl FnMut(&[u8; G]) -> __m256i,
    mut eval8: impl FnMut(__m256i) -> u32,
) -> u32 {
    let (stride, guard) = (bits * 8, 7 * bits + G);
    let (mut off, mut done) = (0usize, 0usize);
    for slot in dst {
        let Some(ws) = packed.get(off..off + guard) else {
            break;
        };
        let mut m = 0u64;
        for g in 0..8usize {
            if let Some(p) = ws.get(g * bits..).and_then(<[u8]>::first_chunk::<G>) {
                m |= u64::from(eval8(group(p))) << (g * 8);
            }
        }
        *slot = m;
        off += stride;
        done += 1;
    }
    (done * 64) as u32
}

struct HpackLoad {
    sh0: __m256i,
    vsh0: __m256i,
    sh1: __m256i,
    vsh1: __m256i,
    vmask: __m256i,
    bits: u32,
    b2: usize,
    b4: usize,
    b6: usize,
}

impl HpackLoad {
    #[inline]
    #[target_feature(enable = "avx2")]
    fn init(bits: u32) -> Self {
        let z = _mm256_setzero_si256();
        let mut l = Self { sh0: z, vsh0: z, sh1: z, vsh1: z, vmask: z, bits, b2: 0, b4: 0, b6: 0 };
        if bits <= 25 {
            let b4 = (4 * bits) >> 3;
            let (mut s, mut sh) = ([0u8; 32], [0u32; 8]);
            for k in 0..8u32 {
                let bp = k * bits;
                let bo = (bp >> 3) - if k >= 4 { b4 } else { 0 };
                sh[k as usize] = bp & 7;
                for j in 0..4u32 {
                    s[(k * 4 + j) as usize] = (bo + j) as u8;
                }
            }
            l.sh0 = load256(&s);
            l.vsh0 = load256(&sh);
            l.vmask = _mm256_set1_epi32(((1u64 << bits) - 1) as i32);
            l.b4 = b4 as usize;
        } else if bits != 32 {
            let (b2, b4, b6) = ((2 * bits) >> 3, (4 * bits) >> 3, (6 * bits) >> 3);
            let (mut s0, mut s1, mut sh0, mut sh1) = ([0u8; 32], [0u8; 32], [0u64; 4], [0u64; 4]);
            for k in 0..4u32 {
                let (bp0, bp1) = (k * bits, (k + 4) * bits);
                let bo0 = (bp0 >> 3) - if k >= 2 { b2 } else { 0 };
                let bo1 = (bp1 >> 3) - if k >= 2 { b6 } else { b4 };
                sh0[k as usize] = u64::from(bp0 & 7);
                sh1[k as usize] = u64::from(bp1 & 7);
                for j in 0..8u32 {
                    s0[(k * 8 + j) as usize] = (bo0 + j) as u8;
                    s1[(k * 8 + j) as usize] = (bo1 + j) as u8;
                }
            }
            l.sh0 = load256(&s0);
            l.vsh0 = load256(&sh0);
            l.sh1 = load256(&s1);
            l.vsh1 = load256(&sh1);
            l.vmask = _mm256_set1_epi64x(((1u64 << bits) - 1) as i64);
            l.b2 = b2 as usize;
            l.b4 = b4 as usize;
            l.b6 = b6 as usize;
        }
        l
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    fn for_each_word(&self, packed: &[u8], n: u32, dst: &mut [u64], mut eval8: impl FnMut(__m256i) -> u32) -> u32 {
        let max_w = ((n / 64) as usize).min(dst.len());
        if self.bits == 32 {
            let (words, _) = packed.as_chunks::<256>();
            let cnt = words.len().min(max_w);
            for (ws, slot) in words[..cnt].iter().zip(&mut dst[..cnt]) {
                let mut m = 0u64;
                for (g, grp) in ws.as_chunks::<32>().0.iter().enumerate() {
                    m |= u64::from(eval8(load256(grp))) << (g * 8);
                }
                *slot = m;
            }
            return (cnt * 64) as u32;
        }
        let bits = self.bits as usize;
        if self.bits <= 25 {
            let b4 = self.b4.min(12);
            hpack_words::<28>(
                packed,
                &mut dst[..max_w],
                bits,
                |p| {
                    let v = _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(load128_at(p, 0)), load128_at(p, b4));
                    _mm256_and_si256(_mm256_srlv_epi32(_mm256_shuffle_epi8(v, self.sh0), self.vsh0), self.vmask)
                },
                eval8,
            )
        } else {
            let (b2, b4, b6) = (self.b2.min(24), self.b4.min(24), self.b6.min(24));
            let perm = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
            hpack_words::<40>(
                packed,
                &mut dst[..max_w],
                bits,
                |p| {
                    let va = _mm256_and_si256(
                        _mm256_srlv_epi64(
                            _mm256_shuffle_epi8(
                                _mm256_inserti128_si256::<1>(
                                    _mm256_castsi128_si256(load128_at(p, 0)),
                                    load128_at(p, b2),
                                ),
                                self.sh0,
                            ),
                            self.vsh0,
                        ),
                        self.vmask,
                    );
                    let vc = _mm256_and_si256(
                        _mm256_srlv_epi64(
                            _mm256_shuffle_epi8(
                                _mm256_inserti128_si256::<1>(
                                    _mm256_castsi128_si256(load128_at(p, b4)),
                                    load128_at(p, b6),
                                ),
                                self.sh1,
                            ),
                            self.vsh1,
                        ),
                        self.vmask,
                    );
                    _mm256_blend_epi32::<0xF0>(
                        _mm256_permutevar8x32_epi32(va, perm),
                        _mm256_permutevar8x32_epi32(vc, perm),
                    )
                },
                eval8,
            )
        }
    }
}

/// Filters horizontally bit-packed `bits`-wide unsigned integers for `u.wrapping_sub(a) <= span`.
/// Returns the number of full 64-row words (`done = words * 64`) processed.
///
/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn hpack_range_avx2(packed: &[u8], bits: u32, n: u32, a: u32, span: u32, dst: &mut [u64]) -> u32 {
    if !(1..=32).contains(&bits) {
        return 0;
    }
    let l = HpackLoad::init(bits);
    let (va, vs) = (_mm256_set1_epi32(a as i32), _mm256_set1_epi32(span as i32));
    l.for_each_word(packed, n, dst, |u| {
        let d = _mm256_sub_epi32(u, va);
        let cmp = _mm256_cmpeq_epi32(_mm256_min_epu32(d, vs), d);
        _mm256_movemask_ps(_mm256_castsi256_ps(cmp)) as u32
    })
}

/// Filters horizontally bit-packed `bits`-wide unsigned integers against bitmap `bm` (valid up to `lim`).
/// Returns the number of rows (`words * 64`) processed.
///
/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn hpack_bitmap_avx2(packed: &[u8], bits: u32, n: u32, bm: &[u64], lim: u64, dst: &mut [u64]) -> u32 {
    if !(1..=32).contains(&bits) {
        return 0;
    }
    let lim32 = lim.min(u64::from(u32::MAX)) as u32;
    let l = HpackLoad::init(bits);
    let (v31, v1) = (_mm256_set1_epi32(31), _mm256_set1_epi32(1));
    l.for_each_word(packed, n, dst, |u| {
        let (in_rng, words) = gather_bitmap32_avx2(bm, u, lim32);
        let bit = _mm256_and_si256(_mm256_srlv_epi32(words, _mm256_and_si256(u, v31)), v1);
        let hit = _mm256_and_si256(in_rng, _mm256_cmpeq_epi32(bit, v1));
        _mm256_movemask_ps(_mm256_castsi256_ps(hit)) as u32
    })
}

/// Filters horizontally bit-packed `bits`-wide unsigned integers for membership in `vals` (up to 16 keys).
/// Returns the number of rows (`words * 64`) processed.
///
/// # Safety
/// Caller must ensure AVX2, BMI1, BMI2, and POPCNT are supported on the current CPU.
#[inline(never)]
#[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
pub fn hpack_set_avx2(packed: &[u8], bits: u32, n: u32, vals: &[u32], dst: &mut [u64]) -> u32 {
    if !(1..=32).contains(&bits) || vals.is_empty() || vals.len() > 16 {
        return 0;
    }
    let mut vkeys = [_mm256_setzero_si256(); 16];
    for (slot, &val) in vkeys.iter_mut().zip(vals) {
        *slot = _mm256_set1_epi32(val as i32);
    }
    let keys = &vkeys[..vals.len()];
    let l = HpackLoad::init(bits);
    l.for_each_word(packed, n, dst, |u| {
        let mut acc = _mm256_cmpeq_epi32(u, keys[0]);
        for &vk in &keys[1..] {
            acc = _mm256_or_si256(acc, _mm256_cmpeq_epi32(u, vk));
        }
        _mm256_movemask_ps(_mm256_castsi256_ps(acc)) as u32
    })
}
