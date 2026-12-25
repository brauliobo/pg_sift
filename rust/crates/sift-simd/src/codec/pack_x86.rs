//! x86_64 AVX2 and AVX-512 vertical bit-unpack and bit-pack kernels.

use core::arch::x86_64::{
    _mm_cvtsi32_si128, _mm256_add_epi32, _mm256_and_si256, _mm256_or_si256, _mm256_set1_epi32,
    _mm256_sll_epi32, _mm256_srl_epi32, _mm512_add_epi32, _mm512_and_si512, _mm512_or_si512,
    _mm512_set1_epi32, _mm512_sll_epi32, _mm512_srl_epi32,
};

use super::{for_packed_rows, packed_u32_len, width_mask};
use crate::vec_x86::{load256, load512, store256, store512};

macro_rules! unpack_kernel {
    ($name:ident, $features:literal, $lanes:literal, $load:ident, $store:ident, $set1:ident, $srl:ident, $sll:ident,
     $or:ident, $and:ident, $add:ident) => {
        /// # Safety
        /// The CPU must support the target features of this kernel.
        #[inline(never)]
        #[target_feature(enable = $features)]
        pub unsafe fn $name(src: &[u32], width: u32, rows: u32, base: u32, dst: &mut [u32]) {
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
            assert!(src.len() >= packed_u32_len(rows, width) && dst.len() >= rows as usize * 32);
            let (src, dst) = (src.as_ptr(), dst.as_mut_ptr());
            for_packed_rows(width, rows, |at, out, shift, cross| {
                let (vs, vrsh) = (
                    _mm_cvtsi32_si128(shift as i32),
                    _mm_cvtsi32_si128((32 - shift) as i32),
                );
                for q in (0..32).step_by($lanes) {
                    let group = |from: usize| {
                        // SAFETY: the assert covers every group the walker visits, the next one too when a row crosses.
                        unsafe { &*src.add(from + q).cast::<[u32; $lanes]>() }
                    };
                    let mut x = $srl($load(group(at)), vs);
                    if cross {
                        x = $or(x, $sll($load(group(at + 32)), vrsh));
                    }
                    // SAFETY: the assert covers the `rows * 32` unpacked lanes.
                    let lanes = unsafe { &mut *dst.add(out + q).cast::<[u32; $lanes]>() };
                    $store(lanes, $add($and(x, vmask), vbase));
                }
            });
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
        pub unsafe fn $name(src: &[u32], width: u32, rows: u32, dst: &mut [u32]) {
            if width == 0 || rows == 0 {
                return;
            }
            dst[..packed_u32_len(rows, width)].fill(0);
            assert!(src.len() >= rows as usize * 32);
            let vmask = $set1(width_mask(width) as i32);
            let (src, dst) = (src.as_ptr(), dst.as_mut_ptr());
            for_packed_rows(width, rows, |at, from, shift, cross| {
                let (vs, vrsh) = (
                    _mm_cvtsi32_si128(shift as i32),
                    _mm_cvtsi32_si128((32 - shift) as i32),
                );
                for q in (0..32).step_by($lanes) {
                    // SAFETY: the assert covers the `rows * 32` unpacked lanes.
                    let raw = unsafe { &*src.add(from + q).cast::<[u32; $lanes]>() };
                    let x = $and($load(raw), vmask);
                    let or_into = |group: usize, v| {
                        // SAFETY: the fill above covers every packed group the walker visits.
                        let lanes = unsafe { &mut *dst.add(group + q).cast::<[u32; $lanes]>() };
                        $store(lanes, $or($load(lanes), v));
                    };
                    or_into(at, $sll(x, vs));
                    if cross {
                        or_into(at + 32, $srl(x, vrsh));
                    }
                }
            });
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
