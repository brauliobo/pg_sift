//! Bitset, flag-conversion, selection-vector, and BMI2 bit-scatter kernels.

use crate::popcount_u64;

#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
macro_rules! bit_op_kernels {
    (
        $features:literal, $lanes:literal, $load:ident, $store:ident;
        $($name:ident, $assign:ident, $op:expr, $scalar:ident, $assign_scalar:ident;)+
    ) => {
        $(
            /// # Safety
            /// The CPU must support the target features of this kernel.
            #[inline(never)]
            #[target_feature(enable = $features)]
            pub fn $name(dst: &mut [u64], a: &[u64], b: &[u64]) {
                let block = |d: &mut [u64; $lanes], a: &[u64; $lanes], b: &[u64; $lanes]| {
                    $store(d, $op($load(a), $load(b)))
                };
                zip_chunks(dst, a, b, block, $scalar);
            }

            /// # Safety
            /// The CPU must support the target features of this kernel.
            #[inline(never)]
            #[target_feature(enable = $features)]
            pub fn $assign(dst: &mut [u64], src: &[u64]) {
                let block = |s: &[u64; $lanes], d: &mut [u64; $lanes]| $store(d, $op($load(d), $load(s)));
                map_chunks(src, dst, block, |s, d| $assign_scalar(d, s));
            }
        )+
    };
}

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod neon;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
pub use neon::{
    bits_and_assign_neon, bits_and_count_neon, bits_and_neon, bits_andnot_assign_neon, bits_andnot_neon,
    bits_count_bytes_neon, bits_count_neon, bits_or_assign_neon, bits_or_neon, bits_to_flags_neon, bits_to_idx_neon,
    bytes_to_bits_neon, count_nonzero_u8_neon, mask_to_sel16_neon,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use x86::{
    bits_and_assign_avx2, bits_and_assign_avx512, bits_and_avx2, bits_and_avx512, bits_and_count_avx2,
    bits_and_count_avx512, bits_andnot_assign_avx2, bits_andnot_assign_avx512, bits_andnot_avx2, bits_andnot_avx512,
    bits_count_avx2, bits_count_avx512, bits_count_bytes_avx2, bits_count_bytes_avx512, bits_or_assign_avx2,
    bits_or_assign_avx512, bits_or_avx2, bits_or_avx512, bits_to_flags_avx2, bits_to_flags_avx512, bits_to_idx_avx2,
    bits_to_idx_avx512, bitscatter_valid_avx2, bytes_to_bits_avx2, bytes_to_bits_avx512, count_nonzero_u8_avx2,
    count_nonzero_u8_avx512, mask_to_sel16_avx2, mask_to_sel16_avx512,
};

/// For each byte `m in 0..256`, `LUT_POS[m][j]` is the bit index of the `j`-th
/// set bit of `m` (0 for `j >= popcount(m)`).
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(super) const LUT_POS: [[u8; 8]; 256] = {
    let mut table = [[0u8; 8]; 256];
    let mut m = 0usize;
    while m != 256 {
        let mut slot = 0usize;
        let mut bit = 0u8;
        while bit != 8 {
            if ((m >> bit) & 1) != 0 {
                table[m][slot] = bit;
                slot += 1;
            }
            bit += 1;
        }
        m += 1;
    }
    table
};

#[inline(always)]
pub(super) fn tail_mask(n: usize) -> u64 {
    let rem = n & 63;
    if rem == 0 { u64::MAX } else { (1u64 << rem) - 1 }
}

#[inline(always)]
pub(crate) fn bits_from_slice(dense: &[u64], k: u32) -> u64 {
    let wi = (k >> 6) as usize;
    let sh = k & 63;
    let lo = dense.get(wi).copied().unwrap_or(0) >> sh;
    if sh == 0 { lo } else { lo | (dense.get(wi + 1).copied().unwrap_or(0) << (64 - sh)) }
}

/// The words of `mask` that cover `n` rows, the bits past the last row cleared.
#[cfg(not(feature = "simd-none"))]
#[inline(always)]
fn masked_words(mask: &[u64], n: usize) -> impl Iterator<Item = u64> + '_ {
    let words = n.div_ceil(64).min(mask.len());
    mask[..words].iter().enumerate().map(move |(w, &word)| if w + 1 == words { word & tail_mask(n) } else { word })
}

/// Appends `at(bit)` for each set bit of `m` while `out` has room.
#[inline(always)]
fn push_bits<T>(out: &mut [T], n: &mut usize, mut m: u64, at: impl Fn(u32) -> T) {
    while m != 0 && *n < out.len() {
        out[*n] = at(m.trailing_zeros());
        *n += 1;
        m &= m - 1;
    }
}

/// Writes the positions `pos(first, bit)` of the set bits of `words` into `out` and returns their count, `first` being
/// `first_of(word index)`. While 64 slots
/// remain, a word with over `sparse` bits goes through `lane`, which stores the positions of one of its bytes into 8
/// slots at a time; an all-ones word goes through it 8 times over.
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
fn select_bits<T, B: Copy>(
    words: impl Iterator<Item = u64>,
    out: &mut [T],
    sparse: u32,
    first_of: impl Fn(usize) -> B,
    pos: impl Fn(B, u32) -> T,
    mut lane: impl FnMut(&mut [T; 8], B, u32, &[u8; 8]),
) -> usize {
    let mut n = 0usize;
    for (w, word) in words.enumerate() {
        if word == 0 {
            continue;
        }
        let first = first_of(w);
        if word == u64::MAX
            && let Some(slots) = out[n..].first_chunk_mut::<64>()
        {
            for (j, eight) in (0u32..).zip(slots.as_chunks_mut::<8>().0) {
                lane(eight, first, j * 8, &LUT_POS[0xFF]);
            }
            n += 64;
            continue;
        }
        let Some(dst) = (word.count_ones() > sparse).then(|| out[n..].first_chunk_mut::<64>()).flatten() else {
            push_bits(out, &mut n, word, |bit| pos(first, bit));
            continue;
        };
        let mut written = 0usize;
        for (j, b) in word.to_le_bytes().into_iter().enumerate() {
            let Some(slots) = dst[written.min(56)..].first_chunk_mut::<8>() else {
                break;
            };
            lane(slots, first, (j as u32) * 8, &LUT_POS[usize::from(b)]);
            written += b.count_ones() as usize;
        }
        n += written;
    }
    n
}

/// Expands the low bits of each `L`-bit group of `bits` into one `0`/`1` flag per row.
#[inline(always)]
fn flags_by<const L: usize>(bits: &[u64], n: usize, flags: &mut [u8], mut block: impl FnMut(u64, &mut [u8; L])) {
    let n = n.min(flags.len());
    let (blocks, rest) = flags[..n].as_chunks_mut::<L>();
    let done = blocks.len() * L;
    for (k, out) in blocks.iter_mut().enumerate() {
        let i = k * L;
        block(bits[i >> 6] >> (i & 63), out);
    }
    for (i, f) in (done..).zip(rest) {
        *f = ((bits[i >> 6] >> (i & 63)) & 1) as u8;
    }
}

/// Packs each `L`-byte group of `flags` into `B = L / 8` output bytes.
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
fn bytes_to_bits_by<const L: usize, const B: usize>(
    flags: &[u8],
    invert: bool,
    out: &mut [u8],
    mut block: impl FnMut(&[u8; L]) -> [u8; B],
) {
    const { assert!(B * 8 == L) };
    let n = flags.len().min(out.len().saturating_mul(8));
    let (blocks, rest) = flags[..n].as_chunks::<L>();
    for (f, o) in blocks.iter().zip(out.as_chunks_mut::<B>().0) {
        *o = block(f);
    }
    if !rest.is_empty() {
        bytes_to_bits_scalar(rest, invert, &mut out[blocks.len() * B..]);
    }
}

// ---------------------------------------------------------------------------
// Scalar reference kernels
// ---------------------------------------------------------------------------

macro_rules! def_bit_ops {
    ($(
        $sc:ident, $asc:ident, $pub:ident, $apub:ident =>
            [$avx2:ident, $aavx2:ident, $avx512:ident, $aavx512:ident, $neon:ident, $aneon:ident] $op:expr;
    )+) => {
        $(
            pub fn $sc(dst: &mut [u64], a: &[u64], b: &[u64]) {
                for ((d, &a), &b) in dst.iter_mut().zip(a).zip(b) { *d = $op(a, b); }
            }
            pub fn $asc(dst: &mut [u64], src: &[u64]) {
                for (d, &s) in dst.iter_mut().zip(src) { *d = $op(*d, s); }
            }
            pub fn $pub(dst: &mut [u64], a: &[u64], b: &[u64]) {
                dispatch!($sc(dst, a, b), x86 use_avx512 => $avx512, x86 use_avx2 => $avx2, neon use_neon => $neon)
            }
            pub fn $apub(dst: &mut [u64], src: &[u64]) {
                dispatch!($asc(dst, src), x86 use_avx512 => $aavx512, x86 use_avx2 => $aavx2, neon use_neon => $aneon)
            }
        )+
    };
}

def_bit_ops! {
    bits_and_scalar, bits_and_assign_scalar, bits_and, bits_and_assign =>
        [bits_and_avx2, bits_and_assign_avx2, bits_and_avx512, bits_and_assign_avx512, bits_and_neon, bits_and_assign_neon]
        |a: u64, b: u64| a & b;
    bits_or_scalar, bits_or_assign_scalar, bits_or, bits_or_assign =>
        [bits_or_avx2, bits_or_assign_avx2, bits_or_avx512, bits_or_assign_avx512, bits_or_neon, bits_or_assign_neon]
        |a: u64, b: u64| a | b;
    bits_andnot_scalar, bits_andnot_assign_scalar, bits_andnot, bits_andnot_assign =>
        [bits_andnot_avx2, bits_andnot_assign_avx2, bits_andnot_avx512, bits_andnot_assign_avx512, bits_andnot_neon, bits_andnot_assign_neon]
        |a: u64, b: u64| a & !b;
}

pub fn bits_and_count_scalar(a: &[u64], b: &[u64]) -> u64 {
    let n = a.len().min(b.len());
    let mut c = 0u64;
    for i in 0..n {
        c += popcount_u64(a[i] & b[i]) as u64;
    }
    c
}

pub fn bits_count_scalar(words: &[u64]) -> u64 {
    let mut c = 0u64;
    for &w in words {
        c += popcount_u64(w) as u64;
    }
    c
}

pub fn bits_count_bytes_scalar(bytes: &[u8]) -> u64 {
    let (words, rest) = bytes.as_chunks::<8>();
    let mut c = 0u64;
    for w in words {
        c += popcount_u64(u64::from_le_bytes(*w)) as u64;
    }
    for &b in rest {
        c += u64::from(b.count_ones());
    }
    c
}

pub fn bits_to_idx_scalar(bits: &[u64], base: u32, out: &mut [u32]) -> usize {
    let mut n = 0usize;
    for (w, &word) in bits.iter().enumerate() {
        let wbase = base.wrapping_add((w as u32).wrapping_mul(64));
        push_bits(out, &mut n, word, |bit| wbase.wrapping_add(bit));
    }
    n
}

pub fn bits_to_flags_scalar(bits: &[u64], n: usize, flags: &mut [u8]) {
    flags_by(bits, n, flags, |word, out: &mut [u8; 8]| {
        let mut x = (word & 0xFF).wrapping_mul(0x0101_0101_0101_0101) & 0x8040_2010_0804_0201;
        x = (x.wrapping_add(0x7F7F_7F7F_7F7F_7F7F) >> 7) & 0x0101_0101_0101_0101;
        *out = x.to_le_bytes();
    });
}

pub fn bytes_to_bits_scalar(flags: &[u8], invert: bool, out: &mut [u8]) {
    let n = flags.len();
    let nbytes = n.div_ceil(8).min(out.len());
    for b in &mut out[..nbytes] {
        *b = 0;
    }
    let lim = n.min(nbytes * 8);
    for (i, &f) in flags[..lim].iter().enumerate() {
        if (f != 0) != invert {
            out[i >> 3] |= 1u8 << (i & 7);
        }
    }
}

pub fn count_nonzero_u8_scalar(a: &[u8]) -> u32 {
    let mut c = 0u32;
    for &b in a {
        c += u32::from(b != 0);
    }
    c
}

#[inline(always)]
fn emit_word_sel16(sel: &mut [u16], k: &mut usize, mut word: u64, wbase: u16) {
    if word == 0 {
        return;
    }
    let cur = *k;
    if let Some(dst) = sel.get_mut(cur..cur + 64) {
        if word == u64::MAX {
            for (j, slot) in dst.iter_mut().enumerate() {
                *slot = wbase + j as u16;
            }
            *k = cur + 64;
            return;
        }
        let mut n = cur;
        for slot in dst {
            if word == 0 {
                break;
            }
            *slot = wbase + word.trailing_zeros() as u16;
            word &= word - 1;
            n += 1;
        }
        *k = n;
        return;
    }
    push_bits(sel, k, word, |bit| wbase + bit as u16);
}

pub fn mask_to_sel16_scalar(sel: &mut [u16], mask: &[u64], n: u16) -> u16 {
    let n_us = usize::from(n);
    let words = n_us.div_ceil(64).min(mask.len());
    if words == 0 {
        return 0;
    }
    let full = words - usize::from((n_us & 63) != 0);
    let mut k = 0usize;
    for (w, &word) in mask[..full].iter().enumerate() {
        emit_word_sel16(sel, &mut k, word, (w * 64) as u16);
    }
    if full < words {
        let last = mask[full] & tail_mask(n_us);
        emit_word_sel16(sel, &mut k, last, (full * 64) as u16);
    }
    k as u16
}

pub fn bitscatter_valid_scalar(row_bits: &mut [u64], dense_bits: &[u64], valid_bits: &[u64], nrows: u32) {
    let nwords = (nrows as usize).div_ceil(64).min(row_bits.len()).min(valid_bits.len());
    let last = tail_mask(nrows as usize);
    let mut k = 0u32;
    for w in 0..nwords {
        let mut v = valid_bits[w] & if w + 1 == nwords { last } else { u64::MAX };
        let row = if v == u64::MAX {
            let r = bits_from_slice(dense_bits, k);
            k = k.wrapping_add(64);
            r
        } else {
            let mut r = 0u64;
            while v != 0 {
                let dbit = (dense_bits.get((k >> 6) as usize).copied().unwrap_or(0) >> (k & 63)) & 1;
                r |= dbit << v.trailing_zeros();
                k = k.wrapping_add(1);
                v &= v - 1;
            }
            r
        };
        row_bits[w] = row;
    }
}

// ---------------------------------------------------------------------------
// Public dispatched wrappers
// ---------------------------------------------------------------------------

pub fn bits_count(words: &[u64]) -> u64 {
    dispatch!(
        bits_count_scalar(words),
        x86 use_avx512_vpopcnt => bits_count_avx512,
        x86 use_avx2 => bits_count_avx2,
        neon use_neon => bits_count_neon
    )
}

pub fn bits_count_bytes(bytes: &[u8]) -> u64 {
    dispatch!(
        bits_count_bytes_scalar(bytes),
        x86 use_avx512_vpopcnt => bits_count_bytes_avx512,
        x86 use_avx2 => bits_count_bytes_avx2,
        neon use_neon => bits_count_bytes_neon
    )
}

pub fn bits_and_count(a: &[u64], b: &[u64]) -> u64 {
    dispatch!(
        bits_and_count_scalar(a, b),
        x86 use_avx512_vpopcnt => bits_and_count_avx512,
        x86 use_avx2 => bits_and_count_avx2,
        neon use_neon => bits_and_count_neon
    )
}

pub fn bits_to_idx(bits: &[u64], base: u32, out: &mut [u32]) -> usize {
    dispatch!(
        bits_to_idx_scalar(bits, base, out),
        x86 use_avx512 => bits_to_idx_avx512,
        x86 use_avx2 => bits_to_idx_avx2,
        neon use_neon => bits_to_idx_neon
    )
}

pub fn bits_to_flags(bits: &[u64], n: usize, flags: &mut [u8]) {
    dispatch!(
        bits_to_flags_scalar(bits, n, flags),
        x86 use_avx512 => bits_to_flags_avx512,
        x86 use_avx2 => bits_to_flags_avx2,
        neon use_neon => bits_to_flags_neon
    )
}

pub fn bytes_to_bits(flags: &[u8], invert: bool, out: &mut [u8]) {
    dispatch!(
        bytes_to_bits_scalar(flags, invert, out),
        x86 use_avx512 => bytes_to_bits_avx512,
        x86 use_avx2 => bytes_to_bits_avx2,
        neon use_neon => bytes_to_bits_neon
    )
}

pub fn count_nonzero_u8(a: &[u8]) -> u32 {
    dispatch!(
        count_nonzero_u8_scalar(a),
        x86 use_avx512 => count_nonzero_u8_avx512,
        x86 use_avx2 => count_nonzero_u8_avx2,
        neon use_neon => count_nonzero_u8_neon
    )
}

pub fn mask_to_sel16(sel: &mut [u16], mask: &[u64], n: u16) -> u16 {
    dispatch!(
        mask_to_sel16_scalar(sel, mask, n),
        x86 use_avx512_vbmi2 => mask_to_sel16_avx512,
        x86 use_avx2 => mask_to_sel16_avx2,
        neon use_neon => mask_to_sel16_neon
    )
}

/// Scatters dense match bits into row positions indicated by `valid_bits`.
///
/// Uses BMI2 `_pdep_u64` only when `active >= SIFT_SIMD_AVX2` AND
/// `SIFT_CPU_BMI2_FAST` is set (avoiding microcoded PDEP on AMD Zen 1/2).
pub fn bitscatter_valid(row_bits: &mut [u64], dense_bits: &[u64], valid_bits: &[u64], nrows: u32) {
    dispatch!(
        bitscatter_valid_scalar(row_bits, dense_bits, valid_bits, nrows),
        x86 use_avx2_bmi2_fast => bitscatter_valid_avx2
    )
}

/// Keeps the bits of `dst` that `src` has too among the first `rows`, clears the rest of that range, and counts them.
pub fn mask_and(dst: &mut [u64], src: &[u64], rows: usize) -> u64 {
    let words = rows.div_ceil(64);
    let dst = &mut dst[..words];
    for (d, s) in dst.iter_mut().zip(&src[..words]) {
        *d &= s;
    }
    if let Some(last) = dst.last_mut() {
        *last &= tail_mask(rows);
    }
    bits_count(dst)
}
