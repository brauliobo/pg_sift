//! x86_64 AVX2 and AVX-512 vertical bit-unpack and bit-pack kernels.

use core::arch::x86_64::{
    _mm_cvtsi32_si128, _mm256_add_epi32, _mm256_and_si256, _mm256_or_si256, _mm256_set1_epi32, _mm256_sll_epi32,
    _mm256_srl_epi32, _mm512_add_epi32, _mm512_and_si512, _mm512_or_si512, _mm512_set1_epi32, _mm512_sll_epi32,
    _mm512_srl_epi32,
};

use super::{pack_stride, packed_u32_len, width_mask};
use crate::vec_x86::{load256, load512, store256, store512};

macro_rules! unpack_kernel {
    ($name:ident, $features:literal, $lanes:literal, $load:ident, $store:ident, $set1:ident, $srl:ident, $sll:ident,
     $or:ident, $and:ident, $add:ident) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = $features)]
        pub fn $name(src: &[u32], width: u32, rows: u32, base: u32, dst: &mut [u32]) {
            if rows == 0 {
                return;
            }
            if width == 0 {
                let total = (rows as usize * 32).min(dst.len());
                dst[..total].fill(base);
                return;
            }
            let vmask = $set1(width_mask(width) as i32);
            let vbase = $set1(base as i32);
            let mut src_g = src[..packed_u32_len(rows, width)].as_chunks::<32>().0;
            let dst_g = dst[..rows as usize * 32].as_chunks_mut::<32>().0;
            for dst_blk in dst_g.chunks_mut(32) {
                let stride = pack_stride(dst_blk.len() as u32, width) / 32;
                let (sb, next_src) = src_g.split_at(stride);
                src_g = next_src;
                let Some((mut s_cur, mut s_rem)) = sb.split_first() else { break };
                let mut shift = 0u32;
                for d_row in dst_blk {
                    let vs = _mm_cvtsi32_si128(shift as i32);
                    let g0 = s_cur.as_chunks::<$lanes>().0;
                    let dg = d_row.as_chunks_mut::<$lanes>().0;
                    let end = shift + width;
                    if end > 32 {
                        let Some((s_next, rest)) = s_rem.split_first() else { break };
                        let vrsh = _mm_cvtsi32_si128((32 - shift) as i32);
                        let g1 = s_next.as_chunks::<$lanes>().0;
                        for ((d, a), b) in dg.iter_mut().zip(g0).zip(g1) {
                            let x = $or($srl($load(a), vs), $sll($load(b), vrsh));
                            $store(d, $add($and(x, vmask), vbase));
                        }
                        s_cur = s_next;
                        s_rem = rest;
                        shift = end - 32;
                    } else {
                        for (d, a) in dg.iter_mut().zip(g0) {
                            $store(d, $add($and($srl($load(a), vs), vmask), vbase));
                        }
                        if end == 32 {
                            shift = 0;
                            if let Some((s_next, rest)) = s_rem.split_first() {
                                s_cur = s_next;
                                s_rem = rest;
                            }
                        } else {
                            shift = end;
                        }
                    }
                }
            }
        }
    };
}

macro_rules! pack_kernel {
    ($name:ident, $features:literal, $lanes:literal, $load:ident, $store:ident, $set1:ident, $srl:ident, $sll:ident,
     $or:ident, $and:ident) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = $features)]
        pub fn $name(src: &[u32], width: u32, rows: u32, dst: &mut [u32]) {
            if width == 0 || rows == 0 {
                return;
            }
            let plen = packed_u32_len(rows, width);
            dst[..plen].fill(0);
            let vmask = $set1(width_mask(width) as i32);
            let src_g = src[..rows as usize * 32].as_chunks::<32>().0;
            let mut dst_g = dst[..plen].as_chunks_mut::<32>().0;
            for src_blk in src_g.chunks(32) {
                let stride = pack_stride(src_blk.len() as u32, width) / 32;
                let (db, next_dst) = dst_g.split_at_mut(stride);
                dst_g = next_dst;
                let Some((mut d_cur, mut d_rem)) = db.split_first_mut() else { break };
                let mut shift = 0u32;
                for s_row in src_blk {
                    let vs = _mm_cvtsi32_si128(shift as i32);
                    let sg = s_row.as_chunks::<$lanes>().0;
                    let end = shift + width;
                    if end > 32 {
                        let Some((d_next, rest)) = core::mem::take(&mut d_rem).split_first_mut() else { break };
                        let vrsh = _mm_cvtsi32_si128((32 - shift) as i32);
                        let d0 = d_cur.as_chunks_mut::<$lanes>().0;
                        let d1 = d_next.as_chunks_mut::<$lanes>().0;
                        for ((s, a), b) in sg.iter().zip(d0).zip(d1) {
                            let x = $and($load(s), vmask);
                            $store(a, $or($load(a), $sll(x, vs)));
                            $store(b, $or($load(b), $srl(x, vrsh)));
                        }
                        d_cur = d_next;
                        d_rem = rest;
                        shift = end - 32;
                    } else {
                        for (s, a) in sg.iter().zip(d_cur.as_chunks_mut::<$lanes>().0) {
                            let x = $and($load(s), vmask);
                            $store(a, $or($load(a), $sll(x, vs)));
                        }
                        if end == 32 {
                            shift = 0;
                            if let Some((d_next, rest)) = core::mem::take(&mut d_rem).split_first_mut() {
                                d_cur = d_next;
                                d_rem = rest;
                            }
                        } else {
                            shift = end;
                        }
                    }
                }
            }
        }
    };
}

unpack_kernel!(
    unpack32_avx2,
    "avx2,bmi1,bmi2,popcnt",
    8,
    load256,
    store256,
    _mm256_set1_epi32,
    _mm256_srl_epi32,
    _mm256_sll_epi32,
    _mm256_or_si256,
    _mm256_and_si256,
    _mm256_add_epi32
);
unpack_kernel!(
    unpack32_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    16,
    load512,
    store512,
    _mm512_set1_epi32,
    _mm512_srl_epi32,
    _mm512_sll_epi32,
    _mm512_or_si512,
    _mm512_and_si512,
    _mm512_add_epi32
);
pack_kernel!(
    pack32_avx2,
    "avx2,bmi1,bmi2,popcnt",
    8,
    load256,
    store256,
    _mm256_set1_epi32,
    _mm256_srl_epi32,
    _mm256_sll_epi32,
    _mm256_or_si256,
    _mm256_and_si256
);
pack_kernel!(
    pack32_avx512,
    "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt",
    16,
    load512,
    store512,
    _mm512_set1_epi32,
    _mm512_srl_epi32,
    _mm512_sll_epi32,
    _mm512_or_si512,
    _mm512_and_si512
);
