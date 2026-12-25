//! C-ABI FFI exports for Format 1 quantized global-order keys (`src/col/f1/gquant.h`),
//! replacing `src/col/f1/gquant.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_codec::kernels::bits_of;

use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_NEON};

use crate::am_table_ffi::host_helpers::si_append;

const SIFT_GQ_MB: usize = 32;
const GQ_MAXW: usize = 32;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
const GQ_WSIMD: usize = 14;

/// C-ABI function pointer matching `SiftGqDecode` in `src/col/f1/gquant.h`.
pub type SiftGqDecode = unsafe extern "C" fn(
    b: *const u8,
    len: u32,
    m: u32,
    first: i64,
    kmin: *mut i64,
    sh: *mut u32,
) -> bool;

/// Encodes ascending `keys` with shift `sh` directly into `out`.
pub(crate) fn encode_gq_sh_to_vec(out: &mut Vec<u8>, keys: &[i64], sh: u32) -> u32 {
    if keys.is_empty() {
        return 0;
    }
    let m_us = keys.len();
    let first = keys[0] as u64;
    let mut qprev = 0u64;
    let nmb = m_us.div_ceil(SIFT_GQ_MB);
    let start = out.len();
    out.push(sh as u8);

    for j in 0..nmb {
        let mut d = [0u32; SIFT_GQ_MB];
        let mut cnt = [0u32; GQ_MAXW + 2];
        let mut mx = 0u32;

        for (i, di) in d.iter_mut().enumerate() {
            let at = j * SIFT_GQ_MB + i;
            let qi = if at < m_us {
                (keys[at] as u64).wrapping_sub(first) >> sh
            } else {
                qprev
            };
            let diff = (qi.wrapping_sub(qprev)) as u32;
            *di = diff;
            qprev = qi;
            let bl = bits_of(u64::from(diff));
            cnt[bl as usize] += 1;
            if bl > mx {
                mx = bl;
            }
        }

        let mut w = 0u32;
        let mut best = u32::MAX;
        let mut over = SIFT_GQ_MB as u32;
        for c in 0..=mx {
            over -= cnt[c as usize];
            let cost = 8 * (4 * c)
                + if over > 0 {
                    8 * (2 + over) + over * (mx - c)
                } else {
                    0
                };
            if cost < best {
                best = cost;
                w = c;
            }
        }

        let mut pos = [0u8; SIFT_GQ_MB];
        let mut n = 0usize;
        for (i, &di) in d.iter().enumerate() {
            if bits_of(u64::from(di)) > w {
                pos[n] = i as u8;
                n += 1;
            }
        }
        let e = mx - w;
        out.push((w as u8) | if n > 0 { 0x80 } else { 0 });
        let w_us = w as usize;
        let base = out.len();
        out.resize(base + 4 * w_us, 0);
        for (i, &di) in d.iter().enumerate() {
            for b in 0..w_us {
                if ((di >> b) & 1) != 0 {
                    let bit_pos = i * w_us + b;
                    out[base + (bit_pos >> 3)] |= 1u8 << (bit_pos & 7);
                }
            }
        }
        if n > 0 {
            out.push(n as u8);
            out.push(e as u8);
            out.extend_from_slice(&pos[..n]);
            let e_us = e as usize;
            let pbase = out.len();
            out.resize(pbase + (n * e_us).div_ceil(8), 0);
            for (k, &pk) in pos.iter().take(n).enumerate() {
                let high = d[usize::from(pk)] >> w;
                for b in 0..e_us {
                    if ((high >> b) & 1) != 0 {
                        let bit_pos = k * e_us + b;
                        out[pbase + (bit_pos >> 3)] |= 1u8 << (bit_pos & 7);
                    }
                }
            }
        }
    }
    (out.len() - start) as u32
}

/// Appends the quantized-key blob for ascending `key[0..m)` with shift `sh` to `out`.
///
/// # Safety
/// `key` must be readable for `m` elements (`m >= 1`); `out` must be a valid `StringInfo`.
pub(crate) unsafe fn sift_gq_encode_sh(key: *const i64, m: u32, sh: u32, out: *mut c_void) -> u32 {
    if key.is_null() || m == 0 || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `key` has `m` readable i64 values.
    let keys = unsafe { core::slice::from_raw_parts(key, m as usize) };
    let mut buf = Vec::new();
    let len = encode_gq_sh_to_vec(&mut buf, keys, sh);
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
    len
}

/// Appends the quantized-key blob for ascending `key[0..m)` with `q` buckets per mean gap.
///
/// # Safety
/// `key` must be readable for `m` elements (`m >= 1`); `out` must be a valid `StringInfo`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gq_encode(key: *const i64, m: u32, q: u32, out: *mut c_void) -> u32 {
    if key.is_null() || m == 0 || q == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `key` has `m` readable i64 values.
    let keys = unsafe { core::slice::from_raw_parts(key, m as usize) };
    let tgt = if m > 1 {
        (keys[m as usize - 1] as u64).wrapping_sub(keys[0] as u64) / u64::from(m - 1) / u64::from(q)
    } else {
        0
    };
    let sh = if tgt >= 2 {
        63 - tgt.leading_zeros()
    } else {
        0
    };
    // SAFETY: same preconditions as caller.
    unsafe { sift_gq_encode_sh(key, m, sh, out) }
}

#[inline]
unsafe fn gq_bits(b: *const u8, pos: u32, w: u32) -> u32 {
    if w == 0 {
        return 0;
    }
    let mut x = 0u64;
    // SAFETY: blob has `SIFT_COL_PAD` (16) readable bytes past end per `gquant.h` contract.
    unsafe {
        ptr::copy_nonoverlapping(b.add((pos >> 3) as usize), (&raw mut x).cast::<u8>(), 8);
    }
    let mask = if w == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << w) - 1
    };
    ((x >> (pos & 7)) & mask) as u32
}

#[inline]
fn gq_mb(b: &[u8], p: usize) -> Option<(u32, usize)> {
    if p >= b.len() {
        return None;
    }
    let hdr = b[p];
    let w = u32::from(hdr & 0x7f);
    if (w as usize) > GQ_MAXW {
        return None;
    }
    let mut used = 1 + 4 * (w as usize);
    if (hdr & 0x80) != 0 {
        if used + 2 > b.len() - p {
            return None;
        }
        let n = usize::from(b[p + used]);
        let e = usize::from(b[p + used + 1]);
        if n == 0 || n > SIFT_GQ_MB || e > GQ_MAXW {
            return None;
        }
        used += 2 + n + (n * e).div_ceil(8);
    }
    if used <= b.len() - p {
        Some((w, used))
    } else {
        None
    }
}

#[inline]
unsafe fn gq_patch(b: *const u8, p: usize, w: u32, d: &mut [u32; SIFT_GQ_MB]) -> bool {
    // SAFETY: `gq_mb` verified the mini-block header and patch bytes lie within `b[..len]`.
    let s = unsafe { b.add(p + 1 + 4 * (w as usize)) };
    // SAFETY: 2 header bytes validated by `gq_mb`.
    let (n, e) = unsafe { (usize::from(*s), u32::from(*s.add(1))) };
    for k in 0..n {
        // SAFETY: `2 + k` within validated patch positions.
        let pos = usize::from(unsafe { *s.add(2 + k) });
        if pos >= SIFT_GQ_MB {
            return false;
        }
        if w < 32 {
            // SAFETY: patch bitstream + `SIFT_COL_PAD` readable.
            let patch = unsafe { gq_bits(s.add(2 + n), (k as u32) * e, e) };
            d[pos] |= patch << w;
        }
    }
    true
}

#[inline]
unsafe fn gq_unpack_scalar(pl: *const u8, w: u32, d: &mut [u32; SIFT_GQ_MB]) {
    for (i, di) in d.iter_mut().enumerate() {
        *di = if w == 0 {
            0
        } else {
            // SAFETY: `pl` has `4 * w` bytes + 16 pad bytes readable.
            unsafe { gq_bits(pl, (i as u32) * w, w) }
        };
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
    if b.is_null() || kmin.is_null() || sh_out.is_null() || len < 1 {
        return false;
    }
    // SAFETY: caller guarantees `b` is readable for `len` bytes (+ `SIFT_COL_PAD`).
    let bytes = unsafe { core::slice::from_raw_parts(b, len as usize) };
    let sh = u32::from(bytes[0]);
    if sh > 63 {
        return false;
    }
    let nmb = (m as usize).div_ceil(SIFT_GQ_MB);
    let mut p = 1usize;
    let mut q = 0u32;
    for j in 0..nmb {
        let Some((w, used)) = gq_mb(bytes, p) else {
            return false;
        };
        let mut d = [0u32; SIFT_GQ_MB];
        // SAFETY: `p + 1 + 4 * w <= len`.
        unsafe { gq_unpack_scalar(b.add(p + 1), w, &mut d) };
        if (bytes[p] & 0x80) != 0 {
            // SAFETY: mini-block bounds checked by `gq_mb`.
            if !unsafe { gq_patch(b, p, w, &mut d) } {
                return false;
            }
        }
        for (i, &di) in d.iter().enumerate() {
            q = q.wrapping_add(di);
            let val = (first as u64).wrapping_add(u64::from(q) << sh) as i64;
            // SAFETY: caller allocates `kmin` for `ceil(m / 32) * 32` entries per `gquant.h`.
            unsafe { *kmin.add(j * SIFT_GQ_MB + i) = val };
        }
        p += used;
    }
    // SAFETY: `sh_out` is valid writable.
    unsafe { *sh_out = sh };
    true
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
    while w <= GQ_WSIMD {
        let mut j = 0usize;
        while j < 8 {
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
    while w <= GQ_WSIMD {
        let mut j = 0usize;
        while j < 8 {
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
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_cvtsi32_si128, _mm_loadu_si128, _mm256_add_epi32, _mm256_add_epi64,
        _mm256_and_si256, _mm256_broadcastsi128_si256, _mm256_castsi256_si128,
        _mm256_cvtepu32_epi64, _mm256_extracti128_si256, _mm256_load_si256,
        _mm256_permute2x128_si256, _mm256_permutevar8x32_epi32, _mm256_set1_epi32,
        _mm256_set1_epi64x, _mm256_setzero_si256, _mm256_shuffle_epi8, _mm256_shuffle_epi32,
        _mm256_sll_epi64, _mm256_slli_si256, _mm256_srlv_epi32, _mm256_store_si256,
        _mm256_storeu_si256,
    };

    if b.is_null() || kmin.is_null() || sh_out.is_null() || len < 1 {
        return false;
    }
    // SAFETY: caller guarantees `b` is readable for `len` bytes (+ 16 bytes pad).
    let bytes = unsafe { core::slice::from_raw_parts(b, len as usize) };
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
        if w_us > GQ_WSIMD {
            // SAFETY: `p + 1 + 4 * w <= len`.
            unsafe { gq_unpack_scalar(b.add(p + 1), w, &mut d_buf.0) };
        } else if w == 0 {
            d_buf.0.fill(0);
        } else {
            let msk = _mm256_set1_epi32(((1u32 << w) - 1) as i32);
            // SAFETY: `GQ_IDX` and `GQ_SHIFT` are 32-byte aligned static arrays with `w <= 14`.
            let sf = unsafe { _mm256_load_si256(GQ_IDX.0[w_us].as_ptr().cast::<__m256i>()) };
            // SAFETY: `GQ_SHIFT` is 32-byte aligned.
            let sv = unsafe { _mm256_load_si256(GQ_SHIFT.0[w_us].as_ptr().cast::<__m256i>()) };
            for g in 0..4usize {
                // SAFETY: `b + p + 1 + g * w` has at least 16 readable bytes (blob + `SIFT_COL_PAD`).
                let raw = unsafe { _mm_loadu_si128(b.add(p + 1 + g * w_us).cast::<__m128i>()) };
                let x = _mm256_broadcastsi128_si256(raw);
                let x = _mm256_and_si256(_mm256_srlv_epi32(_mm256_shuffle_epi8(x, sf), sv), msk);
                // SAFETY: `d_buf` is 32-byte aligned with 32 u32s.
                unsafe { _mm256_store_si256(d_buf.0.as_mut_ptr().add(g * 8).cast::<__m256i>(), x) };
            }
        }
        if (bytes[p] & 0x80) != 0 {
            // SAFETY: mini-block bounds checked by `gq_mb`.
            if !unsafe { gq_patch(b, p, w, &mut d_buf.0) } {
                return false;
            }
        }
        for g in 0..4usize {
            // SAFETY: `d_buf` is 32-byte aligned.
            let mut x = unsafe { _mm256_load_si256(d_buf.0.as_ptr().add(g * 8).cast::<__m256i>()) };
            x = _mm256_add_epi32(x, _mm256_slli_si256::<4>(x));
            x = _mm256_add_epi32(x, _mm256_slli_si256::<8>(x));
            let t = _mm256_shuffle_epi32::<0xFF>(x);
            x = _mm256_add_epi32(x, _mm256_permute2x128_si256::<0x08>(t, t));
            x = _mm256_add_epi32(x, carry);
            carry = _mm256_permutevar8x32_epi32(x, last);
            let lo = _mm256_add_epi64(
                _mm256_sll_epi64(_mm256_cvtepu32_epi64(_mm256_castsi256_si128(x)), shc),
                vfirst,
            );
            let hi = _mm256_add_epi64(
                _mm256_sll_epi64(_mm256_cvtepu32_epi64(_mm256_extracti128_si256::<1>(x)), shc),
                vfirst,
            );
            // SAFETY: caller allocates `kmin` for `nmb * 32` entries.
            unsafe {
                _mm256_storeu_si256(kmin.add(j * SIFT_GQ_MB + g * 8).cast::<__m256i>(), lo);
                _mm256_storeu_si256(kmin.add(j * SIFT_GQ_MB + g * 8 + 4).cast::<__m256i>(), hi);
            }
        }
        p += used;
    }
    // SAFETY: `sh_out` is valid writable.
    unsafe { *sh_out = sh };
    true
}

/// Returns the quantized-key decoder for SIMD `level`, clamped to detected CPU features.
#[unsafe(no_mangle)]
pub extern "C" fn sift_gq_decode_for(level: c_int) -> SiftGqDecode {
    let detected = sift_simd::cpu_state().snapshot().detected;
    let eff = (level.max(0) as u32).min(detected);
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    if eff >= SIFT_SIMD_AVX2 {
        return gq_decode_avx2;
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    let _ = (eff, SIFT_SIMD_NEON);
    #[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
    let _ = (eff, SIFT_SIMD_AVX2, SIFT_SIMD_NEON);
    gq_decode_scalar
}

/// Decodes quantized keys using the currently active SIMD level.
///
/// # Safety
/// Same as `SiftGqDecode`.
pub unsafe fn sift_gq_decode(
    b: *const u8,
    len: u32,
    m: u32,
    first: i64,
    kmin: *mut i64,
    sh: *mut u32,
) -> bool {
    let active = sift_simd::cpu_state().active_level() as c_int;
    let dec = sift_gq_decode_for(active);
    // SAFETY: caller upholds `SiftGqDecode` preconditions.
    unsafe { dec(b, len, m, first, kmin, sh) }
}

/// Returns the largest key in the bucket starting at `kmin` (saturating at `i64::MAX`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_gq_kmax(kmin: i64, sh: u32) -> i64 {
    let w: u64 = if sh >= 63 {
        i64::MAX as u64
    } else {
        (1u64 << sh) - 1
    };
    let u = (kmin as u64).wrapping_add(1u64 << 63);
    let clamped = w.min(u64::MAX - u);
    u.wrapping_add(clamped).wrapping_sub(1u64 << 63) as i64
}
