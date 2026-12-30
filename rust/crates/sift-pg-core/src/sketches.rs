use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_NEON};
use sift_sketches::bitscatter::{count_valid, scatter_valid};
#[cfg(not(feature = "simd-none"))]
use sift_sketches::sbbf::SBBF_SALT;
use sift_sketches::sbbf::{
    SBBF_BLOCK_BYTES, bit_mask, block_of, blocks_for, fpr, hash_bytes, hash_i64, nblocks,
};
pub unsafe extern "C" fn sift_bits_scatter_valid(
    row_bits: *mut u64,
    dense_bits: *const u64,
    valid_bits: *const u64,
    nrows: u32,
) {
    unsafe {
        if nrows == 0 || row_bits.is_null() || valid_bits.is_null() {
            return;
        }
        let nwords = (nrows as usize).div_ceil(64);
        let row_slice = sift_pg_base::guard::opt_slice_mut(row_bits, nwords);
        let valid_slice = sift_pg_base::guard::opt_slice(valid_bits, nwords);
        let Ok(total_valid) = count_valid(valid_slice, nrows as usize) else {
            return;
        };
        let dense_words = total_valid.div_ceil(64);
        let dense_slice = if dense_words == 0 {
            &[][..]
        } else if dense_bits.is_null() {
            return;
        } else {
            sift_pg_base::guard::opt_slice(dense_bits, dense_words)
        };
        if sift_simd::cpu_state().use_avx2_bmi2_fast() {
            sift_simd::bits::bitscatter_valid(row_slice, dense_slice, valid_slice, nrows);
        } else {
            let _ = scatter_valid(row_slice, dense_slice, valid_slice, nrows as usize);
        }
    }
}
/// C-ABI dispatch table matching `SiftSbbfOps` in `src/core/sbbf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftSbbfOps {
    pub insert: unsafe extern "C" fn(blocks: *mut c_void, nblocks: u32, hash: u64),
    pub probe_word: unsafe extern "C" fn(
        blocks: *const c_void,
        nblocks: u32,
        hashes: *const u64,
        mask: u64,
    ) -> u64,
}
#[inline(always)]
unsafe fn sbbf_block_ptr(blocks: *mut u8, hash: u64, nb: u32) -> *mut u8 {
    let off = (block_of(hash, nb) as usize) * SBBF_BLOCK_BYTES;
    unsafe { blocks.add(off) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sbbf_hash_i64(v: i64) -> u64 {
    hash_i64(v)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sbbf_hash_bytes(p: *const c_void, len: u32) -> u64 {
    if len == 0 || p.is_null() {
        return hash_bytes(&[]);
    }
    let bytes = unsafe { sift_pg_base::guard::opt_slice(p.cast::<u8>(), len as usize) };
    hash_bytes(bytes)
}
pub unsafe extern "C" fn sift_sbbf_insert_scalar(blocks: *mut c_void, nblocks: u32, hash: u64) {
    unsafe {
        if blocks.is_null() || nblocks == 0 {
            return;
        }
        let b = sbbf_block_ptr(blocks.cast(), hash, nblocks);
        for j in 0..8usize {
            let p = b.add(4 * j).cast::<u32>();
            let w = ptr::read_unaligned(p) | bit_mask(hash, j);
            ptr::write_unaligned(p, w);
        }
    }
}
pub unsafe extern "C" fn sift_sbbf_probe_scalar(
    blocks: *const c_void,
    nblocks: u32,
    hash: u64,
) -> bool {
    unsafe {
        if blocks.is_null() || nblocks == 0 {
            return false;
        }
        let b = sbbf_block_ptr(blocks.cast_mut().cast(), hash, nblocks);
        for j in 0..8usize {
            let w = ptr::read_unaligned(b.add(4 * j).cast::<u32>());
            if (w & bit_mask(hash, j)) == 0 {
                return false;
            }
        }
        true
    }
}
unsafe extern "C" fn sbbf_probe_word_scalar(
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    mask: u64,
) -> u64 {
    unsafe {
        if blocks.is_null() || hashes.is_null() || nblocks == 0 {
            return 0;
        }
        let (mut hit, mut m) = (0u64, mask);
        let hashes_s = sift_pg_base::guard::opt_slice(hashes, 64 - mask.leading_zeros() as usize);
        while m != 0 {
            let i = m.trailing_zeros();
            let h = hashes_s[i as usize];
            if sift_sbbf_probe_scalar(blocks, nblocks, h) {
                hit |= 1u64 << i;
            }
            m &= m - 1;
        }
        hit
    }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2")]
unsafe extern "C" fn sbbf_insert_avx2(blocks: *mut c_void, nblocks: u32, hash: u64) {
    use core::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_mullo_epi32, _mm256_or_si256, _mm256_set1_epi32,
        _mm256_sllv_epi32, _mm256_srli_epi32, _mm256_storeu_si256,
    };
    if blocks.is_null() || nblocks == 0 {
        return;
    }
    unsafe {
        let salt = _mm256_loadu_si256(SBBF_SALT.as_ptr().cast::<__m256i>());
        let sh = _mm256_srli_epi32(_mm256_mullo_epi32(_mm256_set1_epi32(hash as i32), salt), 27);
        let mask = _mm256_sllv_epi32(_mm256_set1_epi32(1), sh);
        let b = sbbf_block_ptr(blocks.cast(), hash, nblocks).cast::<__m256i>();
        _mm256_storeu_si256(b, _mm256_or_si256(_mm256_loadu_si256(b), mask));
    }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx2")]
unsafe extern "C" fn sbbf_probe_word_avx2(
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    mask: u64,
) -> u64 {
    use core::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_mullo_epi32, _mm256_set1_epi32, _mm256_sllv_epi32,
        _mm256_srli_epi32, _mm256_testc_si256,
    };
    if blocks.is_null() || hashes.is_null() || nblocks == 0 {
        return 0;
    }
    let (mut hit, mut m) = (0u64, mask);
    unsafe {
        let salt = _mm256_loadu_si256(SBBF_SALT.as_ptr().cast::<__m256i>());
        let one = _mm256_set1_epi32(1);
        let hashes_s = sift_pg_base::guard::opt_slice(hashes, 64 - mask.leading_zeros() as usize);
        while m != 0 {
            let i = m.trailing_zeros();
            let h = hashes_s[i as usize];
            let sh = _mm256_srli_epi32(_mm256_mullo_epi32(_mm256_set1_epi32(h as i32), salt), 27);
            let hmask = _mm256_sllv_epi32(one, sh);
            let b = sbbf_block_ptr(blocks.cast_mut().cast(), h, nblocks).cast::<__m256i>();
            let blk = _mm256_loadu_si256(b);
            hit |= u64::from(_mm256_testc_si256(blk, hmask) != 0) << i;
            m &= m - 1;
        }
    }
    hit
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx512f,avx512dq,avx512vl,avx2")]
unsafe extern "C" fn sbbf_insert_avx512(blocks: *mut c_void, nblocks: u32, hash: u64) {
    unsafe { sbbf_insert_avx2(blocks, nblocks, hash) };
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(never)]
#[target_feature(enable = "avx512f,avx512dq,avx512vl,avx2")]
unsafe extern "C" fn sbbf_probe_word_avx512(
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    mask: u64,
) -> u64 {
    use core::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_set1_epi32, _mm256_testc_si256, _mm512_andnot_si512,
        _mm512_broadcast_i32x8, _mm512_castsi256_si512, _mm512_castsi512_si256, _mm512_inserti64x4,
        _mm512_mullo_epi32, _mm512_set1_epi32, _mm512_sllv_epi32, _mm512_srli_epi32,
        _mm512_test_epi32_mask,
    };
    if blocks.is_null() || hashes.is_null() || nblocks == 0 {
        return 0;
    }
    let (mut hit, mut m) = (0u64, mask);
    unsafe {
        let salt256 = _mm256_loadu_si256(SBBF_SALT.as_ptr().cast::<__m256i>());
        let salt512 = _mm512_broadcast_i32x8(salt256);
        let one512 = _mm512_set1_epi32(1);
        let hashes_s = sift_pg_base::guard::opt_slice(hashes, 64 - mask.leading_zeros() as usize);
        while m != 0 {
            let i = m.trailing_zeros();
            let h0 = hashes_s[i as usize];
            let rest = m & (m - 1);
            if rest != 0 {
                let j = rest.trailing_zeros();
                let h1 = hashes_s[j as usize];
                let hv = _mm512_inserti64x4(
                    _mm512_castsi256_si512(_mm256_set1_epi32(h0 as i32)),
                    _mm256_set1_epi32(h1 as i32),
                    1,
                );
                let mask2 = _mm512_sllv_epi32(
                    one512,
                    _mm512_srli_epi32(_mm512_mullo_epi32(hv, salt512), 27),
                );
                let b0 = _mm256_loadu_si256(
                    sbbf_block_ptr(blocks.cast_mut().cast(), h0, nblocks).cast::<__m256i>(),
                );
                let b1 = _mm256_loadu_si256(
                    sbbf_block_ptr(blocks.cast_mut().cast(), h1, nblocks).cast::<__m256i>(),
                );
                let blk = _mm512_inserti64x4(_mm512_castsi256_si512(b0), b1, 1);
                let missing = _mm512_andnot_si512(blk, mask2);
                let lanes = u32::from(_mm512_test_epi32_mask(missing, missing));
                hit |= u64::from((lanes & 0xFF) == 0) << i;
                hit |= u64::from((lanes >> 8) == 0) << j;
                m = rest & (rest - 1);
            } else {
                let hv = _mm512_set1_epi32(h0 as i32);
                let mask2 = _mm512_sllv_epi32(
                    one512,
                    _mm512_srli_epi32(_mm512_mullo_epi32(hv, salt512), 27),
                );
                let blk = _mm256_loadu_si256(
                    sbbf_block_ptr(blocks.cast_mut().cast(), h0, nblocks).cast::<__m256i>(),
                );
                hit |= u64::from(_mm256_testc_si256(blk, _mm512_castsi512_si256(mask2)) != 0) << i;
                m = rest;
            }
        }
    }
    hit
}
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
unsafe extern "C" fn sbbf_insert_neon(blocks: *mut c_void, nblocks: u32, hash: u64) {
    use core::arch::aarch64::{
        vdupq_n_u32, vld1q_u8, vld1q_u32, vmulq_u32, vorrq_u32, vreinterpretq_s32_u32,
        vreinterpretq_u8_u32, vreinterpretq_u32_u8, vshlq_u32, vshrq_n_u32, vst1q_u8,
    };
    if blocks.is_null() || nblocks == 0 {
        return;
    }
    unsafe {
        let hv = vdupq_n_u32(hash as u32);
        let one = vdupq_n_u32(1);
        let lo = vshlq_u32(
            one,
            vreinterpretq_s32_u32(vshrq_n_u32(
                vmulq_u32(hv, vld1q_u32(SBBF_SALT.as_ptr())),
                27,
            )),
        );
        let hi = vshlq_u32(
            one,
            vreinterpretq_s32_u32(vshrq_n_u32(
                vmulq_u32(hv, vld1q_u32(SBBF_SALT.as_ptr().add(4))),
                27,
            )),
        );
        let b = sbbf_block_ptr(blocks.cast(), hash, nblocks);
        vst1q_u8(
            b,
            vreinterpretq_u8_u32(vorrq_u32(vreinterpretq_u32_u8(vld1q_u8(b)), lo)),
        );
        vst1q_u8(
            b.add(16),
            vreinterpretq_u8_u32(vorrq_u32(vreinterpretq_u32_u8(vld1q_u8(b.add(16))), hi)),
        );
    }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[inline(never)]
unsafe extern "C" fn sbbf_probe_word_neon(
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    mask: u64,
) -> u64 {
    use core::arch::aarch64::{
        vbicq_u32, vdupq_n_u32, vld1q_u8, vld1q_u32, vmaxvq_u32, vmulq_u32, vorrq_u32,
        vreinterpretq_s32_u32, vreinterpretq_u32_u8, vshlq_u32, vshrq_n_u32,
    };
    if blocks.is_null() || hashes.is_null() || nblocks == 0 {
        return 0;
    }
    let (mut hit, mut m) = (0u64, mask);
    unsafe {
        let s0 = vld1q_u32(SBBF_SALT.as_ptr());
        let s1 = vld1q_u32(SBBF_SALT.as_ptr().add(4));
        let one = vdupq_n_u32(1);
        let hashes_s = sift_pg_base::guard::opt_slice(hashes, 64 - mask.leading_zeros() as usize);
        while m != 0 {
            let i = m.trailing_zeros();
            let h = hashes_s[i as usize];
            let hv = vdupq_n_u32(h as u32);
            let lo = vshlq_u32(
                one,
                vreinterpretq_s32_u32(vshrq_n_u32(vmulq_u32(hv, s0), 27)),
            );
            let hi = vshlq_u32(
                one,
                vreinterpretq_s32_u32(vshrq_n_u32(vmulq_u32(hv, s1), 27)),
            );
            let b = sbbf_block_ptr(blocks.cast_mut().cast(), h, nblocks);
            let miss = vorrq_u32(
                vbicq_u32(lo, vreinterpretq_u32_u8(vld1q_u8(b))),
                vbicq_u32(hi, vreinterpretq_u32_u8(vld1q_u8(b.add(16)))),
            );
            hit |= u64::from(vmaxvq_u32(miss) == 0) << i;
            m &= m - 1;
        }
    }
    hit
}
#[unsafe(no_mangle)]
pub static sift_sbbf_ops_scalar: SiftSbbfOps = SiftSbbfOps {
    insert: sift_sbbf_insert_scalar,
    probe_word: sbbf_probe_word_scalar,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_sbbf_ops_avx2: SiftSbbfOps = SiftSbbfOps {
    insert: sbbf_insert_avx2,
    probe_word: sbbf_probe_word_avx2,
};
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_sbbf_ops_avx2: SiftSbbfOps = SiftSbbfOps {
    insert: sift_sbbf_insert_scalar,
    probe_word: sbbf_probe_word_scalar,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_sbbf_ops_avx512: SiftSbbfOps = SiftSbbfOps {
    insert: sbbf_insert_avx512,
    probe_word: sbbf_probe_word_avx512,
};
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_sbbf_ops_avx512: SiftSbbfOps = SiftSbbfOps {
    insert: sift_sbbf_insert_scalar,
    probe_word: sbbf_probe_word_scalar,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_sbbf_ops_neon: SiftSbbfOps = SiftSbbfOps {
    insert: sbbf_insert_neon,
    probe_word: sbbf_probe_word_neon,
};
#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_sbbf_ops_neon: SiftSbbfOps = SiftSbbfOps {
    insert: sift_sbbf_insert_scalar,
    probe_word: sbbf_probe_word_scalar,
};
pub extern "C" fn sift_sbbf_ops_for(level: u32) -> *const SiftSbbfOps {
    let snap = sift_simd::cpu_state().snapshot();
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    if level >= SIFT_SIMD_NEON && snap.detected >= SIFT_SIMD_NEON {
        return &sift_sbbf_ops_neon;
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if level >= SIFT_SIMD_AVX512 && snap.detected >= SIFT_SIMD_AVX512 {
            return &sift_sbbf_ops_avx512;
        }
        if level >= SIFT_SIMD_AVX2 && snap.detected >= SIFT_SIMD_AVX2 {
            return &sift_sbbf_ops_avx2;
        }
    }
    let _ = (
        level,
        snap,
        SIFT_SIMD_AVX2,
        SIFT_SIMD_AVX512,
        SIFT_SIMD_NEON,
    );
    &sift_sbbf_ops_scalar
}
#[inline]
fn sbbf_active_ops() -> &'static SiftSbbfOps {
    let level = sift_simd::cpu_state().active_level();
    let ptr = sift_sbbf_ops_for(level);
    unsafe { &*ptr }
}
pub fn sift_sbbf_init() {}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_sbbf_insert(blocks: *mut c_void, nblocks: u32, hash: u64) {
    unsafe { (sbbf_active_ops().insert)(blocks, nblocks, hash) };
}
pub unsafe extern "C" fn sift_sbbf_insert_atomic(blocks: *mut c_void, nblocks: u32, hash: u64) {
    unsafe {
        if blocks.is_null() || nblocks == 0 {
            return;
        }
        let base = sbbf_block_ptr(blocks.cast(), hash, nblocks).cast::<u32>();
        for j in 0..8usize {
            let bit = bit_mask(hash, j);
            let atom = AtomicU32::from_ptr(base.add(j));
            if (atom.load(Ordering::Relaxed) & bit) != bit {
                atom.fetch_or(bit, Ordering::Relaxed);
            }
        }
    }
}
pub unsafe extern "C" fn sift_sbbf_probe(blocks: *const c_void, nblocks: u32, hash: u64) -> bool {
    unsafe { (sbbf_active_ops().probe_word)(blocks, nblocks, &hash, 1) != 0 }
}
pub unsafe extern "C" fn sift_sbbf_probe_batch_at(
    ops: *const SiftSbbfOps,
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    io_mask: *mut u64,
    n: u16,
) -> u16 {
    unsafe {
        if ops.is_null() || io_mask.is_null() || n == 0 {
            return 0;
        }
        let probe_word = (&*ops).probe_word;
        let nw = usize::from(n).div_ceil(64);
        let (rem, mut left) = (usize::from(n) & 63, 0u32);
        let io_s = sift_pg_base::guard::opt_slice_mut(io_mask, nw);
        for (w, mask_slot) in io_s.iter_mut().enumerate() {
            let live = if w + 1 == nw && rem != 0 {
                *mask_slot & ((1u64 << rem) - 1)
            } else {
                *mask_slot
            };
            let out = if live != 0 {
                probe_word(blocks, nblocks, hashes.add(w * 64), live)
            } else {
                0
            };
            *mask_slot = out;
            left += sift_simd::popcount_u64(out);
        }
        left as u16
    }
}
unsafe fn sbbf_probe_groups(
    ops: &SiftSbbfOps,
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    nhashes: u32,
    all: bool,
) -> bool {
    let total = nhashes as usize;
    for from in (0..total).step_by(64) {
        let len = (total - from).min(64);
        let full = if len == 64 {
            u64::MAX
        } else {
            (1u64 << len) - 1
        };
        let hit = unsafe { (ops.probe_word)(blocks, nblocks, hashes.add(from), full) };
        if if all { hit != full } else { hit != 0 } {
            return !all;
        }
    }
    all
}
pub unsafe fn sift_sbbf_probe_any_at(
    ops: *const SiftSbbfOps,
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    nhashes: u32,
) -> bool {
    if ops.is_null() {
        return false;
    }
    unsafe { sbbf_probe_groups(&*ops, blocks, nblocks, hashes, nhashes, false) }
}
pub unsafe fn sift_sbbf_probe_all_at(
    ops: *const SiftSbbfOps,
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    nhashes: u32,
) -> bool {
    if ops.is_null() {
        return nhashes == 0;
    }
    unsafe { sbbf_probe_groups(&*ops, blocks, nblocks, hashes, nhashes, true) }
}
pub unsafe extern "C" fn sift_sbbf_probe_any(
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    n: u32,
) -> bool {
    unsafe { sbbf_probe_groups(sbbf_active_ops(), blocks, nblocks, hashes, n, false) }
}
pub unsafe extern "C" fn sift_sbbf_probe_all(
    blocks: *const c_void,
    nblocks: u32,
    hashes: *const u64,
    n: u32,
) -> bool {
    unsafe { sbbf_probe_groups(sbbf_active_ops(), blocks, nblocks, hashes, n, true) }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_sbbf_nblocks(ndistinct: u32, bits_per_key: u32) -> u32 {
    nblocks(ndistinct, bits_per_key)
}
pub extern "C" fn sift_sbbf_blocks_for(n_keys: u64, bits_per_key: u32) -> u32 {
    blocks_for(n_keys, bits_per_key)
}
pub extern "C" fn sift_sbbf_fpr(n_keys: u64, nblocks: u32) -> f64 {
    fpr(n_keys, nblocks)
}
