use crate::host_helpers::si_append;
use core::ffi::c_int;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use sift_abi::SIFT_SIMD_AVX2;
use sift_abi::{SiftErrBuf, SiftStatus};
pub use sift_col_am::gquant_enc::encode_gq_sh_to_vec;
use sift_col_am::gquant_enc::{SIFT_GQ_MB, gq_mb};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
const GQ_WSIMD: usize = 14;
pub type SiftGqDecode =
    unsafe extern "C" fn(b: *const u8, len: u32, m: u32, first: i64, kmin: *mut i64, sh: *mut u32) -> bool;
pub unsafe extern "C" fn sift_rs_gq_encode(
    key: *const i64,
    m: u32,
    q: u32,
    out: *mut sift_abi::ffi::CStringInfoData,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let mut buf = Vec::new();
            let written = sift_gq_encode(sift_pg_base::guard::opt_slice(key, m as usize), q, &mut buf);
            si_append(out.cast(), &buf)?;
            sift_pg_base::guard::write_opt(len, written);
            Ok(())
        })
    }
}
pub fn sift_gq_encode(keys: &[i64], q: u32, buf: &mut Vec<u8>) -> u32 {
    let ([first, .., last], true) = (keys, q != 0) else {
        return if keys.is_empty() || q == 0 { 0 } else { encode_gq_sh_to_vec(buf, keys, 0) };
    };
    let tgt = (*last as u64).wrapping_sub(*first as u64) / (keys.len() as u64 - 1) / u64::from(q);
    encode_gq_sh_to_vec(buf, keys, if tgt >= 2 { 63 - tgt.leading_zeros() } else { 0 })
}
#[inline]
fn gq_bits(b: &[u8], pos: u32, w: u32) -> u32 {
    let mut word = [0u8; 8];
    let tail = &b[(pos >> 3) as usize..];
    let n = tail.len().min(8);
    word[..n].copy_from_slice(&tail[..n]);
    ((u64::from_le_bytes(word) >> (pos & 7)) & ((1u64 << w) - 1)) as u32
}
fn gq_patch(b: &[u8], p: usize, w: u32, d: &mut [u32; SIFT_GQ_MB]) -> bool {
    let s = &b[p + 1 + 4 * w as usize..];
    let (n, e) = (usize::from(s[0]), u32::from(s[1]));
    for (k, &pos) in s[2..2 + n].iter().enumerate() {
        let Some(slot) = d.get_mut(usize::from(pos)) else { return false };
        if w < 32 {
            *slot |= gq_bits(&s[2 + n..], k as u32 * e, e) << w;
        }
    }
    true
}
fn gq_unpack_scalar(pl: &[u8], w: u32, d: &mut [u32; SIFT_GQ_MB]) {
    for (i, di) in d.iter_mut().enumerate() {
        *di = gq_bits(pl, i as u32 * w, w);
    }
}
#[inline(never)]
unsafe extern "C" fn gq_decode_scalar(
    b: *const u8,
    len: u32,
    m: u32,
    first: i64,
    kmin: *mut i64,
    sh_out: *mut u32,
) -> bool {
    unsafe {
        if b.is_null() || kmin.is_null() || sh_out.is_null() || len < 1 {
            return false;
        }
        let bytes = sift_pg_base::guard::opt_slice(b, len as usize);
        let sh = u32::from(bytes[0]);
        if sh > 63 {
            return false;
        }
        let nmb = (m as usize).div_ceil(SIFT_GQ_MB);
        let kmin_s = sift_pg_base::guard::opt_slice_mut(kmin, m as usize);
        let (mut p, mut q) = (1usize, 0u32);
        for j in 0..nmb {
            let Some((w, used)) = gq_mb(bytes, p) else {
                return false;
            };
            let mut d = [0u32; SIFT_GQ_MB];
            gq_unpack_scalar(&bytes[p + 1..], w, &mut d);
            if (bytes[p] & 0x80) != 0 {
                if !(gq_patch(bytes, p, w, &mut d)) {
                    return false;
                }
            }
            for (i, &di) in d.iter().take(m as usize - j * SIFT_GQ_MB).enumerate() {
                q = q.wrapping_add(di);
                kmin_s[j * SIFT_GQ_MB + i] = (first as u64).wrapping_add(u64::from(q) << sh) as i64;
            }
            p += used;
        }
        *sh_out = sh;
        true
    }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[repr(C, align(32))]
struct AlignedIdx([[u8; 32]; GQ_WSIMD + 1]);
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[repr(C, align(32))]
struct AlignedShift([[u32; 8]; GQ_WSIMD + 1]);
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
const fn make_gq_idx() -> AlignedIdx {
    let mut tbl = [[0u8; 32]; GQ_WSIMD + 1];
    let mut w = 0usize;
    loop {
        if w > GQ_WSIMD {
            break;
        }
        let mut j = 0usize;
        loop {
            if j >= 8 {
                break;
            }
            let base = ((j * w) >> 3) as u8;
            tbl[w][4 * j] = base;
            tbl[w][4 * j + 1] = base + 1;
            tbl[w][4 * j + 2] = base + 2;
            tbl[w][4 * j + 3] = base + 3;
            j += 1;
        }
        w += 1;
    }
    AlignedIdx(tbl)
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
const fn make_gq_shift() -> AlignedShift {
    let mut tbl = [[0u32; 8]; GQ_WSIMD + 1];
    let mut w = 0usize;
    loop {
        if w > GQ_WSIMD {
            break;
        }
        let mut j = 0usize;
        loop {
            if j >= 8 {
                break;
            }
            tbl[w][j] = ((j * w) & 7) as u32;
            j += 1;
        }
        w += 1;
    }
    AlignedShift(tbl)
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
static GQ_IDX: AlignedIdx = make_gq_idx();
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
static GQ_SHIFT: AlignedShift = make_gq_shift();
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline(never)]
unsafe extern "C" fn gq_decode_avx2(
    b: *const u8,
    len: u32,
    m: u32,
    first: i64,
    kmin: *mut i64,
    sh_out: *mut u32,
) -> bool {
    unsafe {
        use core::arch::x86_64::{
            __m128i, __m256i, _mm_cvtsi32_si128, _mm_loadu_si128, _mm256_add_epi32, _mm256_add_epi64, _mm256_and_si256,
            _mm256_broadcastsi128_si256, _mm256_castsi256_si128, _mm256_cvtepu32_epi64, _mm256_extracti128_si256,
            _mm256_load_si256, _mm256_permute2x128_si256, _mm256_permutevar8x32_epi32, _mm256_set1_epi32,
            _mm256_set1_epi64x, _mm256_setzero_si256, _mm256_shuffle_epi8, _mm256_shuffle_epi32, _mm256_sll_epi64,
            _mm256_slli_si256, _mm256_srlv_epi32, _mm256_store_si256, _mm256_storeu_si256,
        };
        if b.is_null() || kmin.is_null() || sh_out.is_null() || len < 1 {
            return false;
        }
        let bytes = sift_pg_base::guard::opt_slice(b, len as usize);
        let sh = u32::from(bytes[0]);
        if sh > 63 {
            return false;
        }
        let nmb = (m as usize).div_ceil(SIFT_GQ_MB);
        let mut p = 1usize;
        let vfirst = _mm256_set1_epi64x(first);
        let mut carry = _mm256_setzero_si256();
        let last = _mm256_set1_epi32(7);
        let shc = _mm_cvtsi32_si128(sh as i32);
        #[repr(C, align(32))]
        struct AlignedD([u32; SIFT_GQ_MB]);
        let mut d_buf = AlignedD([0u32; SIFT_GQ_MB]);
        for j in 0..nmb {
            let Some((w, used)) = gq_mb(bytes, p) else {
                return false;
            };
            let w_us = w as usize;
            if w_us > GQ_WSIMD || p + 1 + 3 * w_us + 16 > bytes.len() {
                gq_unpack_scalar(&bytes[p + 1..], w, &mut d_buf.0);
            } else if w == 0 {
                d_buf.0.fill(0);
            } else {
                let msk = _mm256_set1_epi32(((1u32 << w) - 1) as i32);
                let sf = _mm256_load_si256(GQ_IDX.0[w_us].as_ptr().cast::<__m256i>());
                let sv = _mm256_load_si256(GQ_SHIFT.0[w_us].as_ptr().cast::<__m256i>());
                for g in 0..4usize {
                    let raw = _mm_loadu_si128(bytes[p + 1 + g * w_us..].as_ptr().cast::<__m128i>());
                    let x = _mm256_broadcastsi128_si256(raw);
                    let x = _mm256_and_si256(_mm256_srlv_epi32(_mm256_shuffle_epi8(x, sf), sv), msk);
                    _mm256_store_si256(d_buf.0[g * 8..].as_mut_ptr().cast::<__m256i>(), x);
                }
            }
            if (bytes[p] & 0x80) != 0 {
                if !(gq_patch(bytes, p, w, &mut d_buf.0)) {
                    return false;
                }
            }
            let kmin_s = sift_pg_base::guard::opt_slice_mut(kmin, m as usize);
            for g in 0..4usize {
                let mut x = _mm256_load_si256(d_buf.0[g * 8..].as_ptr().cast::<__m256i>());
                x = _mm256_add_epi32(x, _mm256_slli_si256::<4>(x));
                x = _mm256_add_epi32(x, _mm256_slli_si256::<8>(x));
                let t = _mm256_shuffle_epi32::<0xFF>(x);
                x = _mm256_add_epi32(x, _mm256_permute2x128_si256::<0x08>(t, t));
                x = _mm256_add_epi32(x, carry);
                carry = _mm256_permutevar8x32_epi32(x, last);
                let lo =
                    _mm256_add_epi64(_mm256_sll_epi64(_mm256_cvtepu32_epi64(_mm256_castsi256_si128(x)), shc), vfirst);
                let hi = _mm256_add_epi64(
                    _mm256_sll_epi64(_mm256_cvtepu32_epi64(_mm256_extracti128_si256::<1>(x)), shc),
                    vfirst,
                );
                let idx = j * SIFT_GQ_MB + g * 8;
                if idx + 8 <= m as usize {
                    _mm256_storeu_si256(kmin_s[idx..].as_mut_ptr().cast(), lo);
                    _mm256_storeu_si256(kmin_s[idx + 4..].as_mut_ptr().cast(), hi);
                } else if idx < m as usize {
                    let mut tail = [0i64; 8];
                    _mm256_storeu_si256(tail.as_mut_ptr().cast(), lo);
                    _mm256_storeu_si256(tail[4..].as_mut_ptr().cast(), hi);
                    let rem = m as usize - idx;
                    kmin_s[idx..idx + rem].copy_from_slice(&tail[..rem]);
                }
            }
            p += used;
        }
        *sh_out = sh;
        true
    }
}
pub extern "C" fn sift_gq_decode_for(level: c_int) -> SiftGqDecode {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        let detected = sift_simd::cpu_state().snapshot().detected;
        let eff = (level.max(0) as u32).min(detected);
        if eff >= SIFT_SIMD_AVX2 {
            return gq_decode_avx2;
        }
    }
    #[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
    let _ = level;
    gq_decode_scalar
}
pub fn sift_gq_decode_for_level(level: c_int, bytes: &[u8], first: i64, kmin: &mut [i64]) -> Option<u32> {
    let dec = sift_gq_decode_for(level);
    let mut shift = 0;
    // SAFETY: `dec` only reads `bytes[..len]` and writes up to `kmin.len()` elements of `kmin`.
    unsafe {
        dec(
            bytes.as_ptr(),
            bytes.len().try_into().ok()?,
            kmin.len().try_into().ok()?,
            first,
            kmin.as_mut_ptr(),
            &mut shift,
        )
    }
    .then_some(shift)
}
pub fn sift_gq_decode(bytes: &[u8], first: i64, kmin: &mut [i64]) -> Option<u32> {
    sift_gq_decode_for_level(sift_simd::cpu_state().active_level() as i32, bytes, first, kmin)
}
pub extern "C" fn sift_gq_kmax(kmin: i64, sh: u32) -> i64 {
    let w: u64 = if sh >= 63 { i64::MAX as u64 } else { (1u64 << sh) - 1 };
    let u = (kmin as u64).wrapping_add(1u64 << 63);
    let clamped = w.min(u64::MAX - u);
    u.wrapping_add(clamped).wrapping_sub(1u64 << 63) as i64
}
