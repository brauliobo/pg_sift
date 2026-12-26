//! C-ABI FFI exports for `col/like` substring SIMD search (`src/col/like/simd.h`),
//! replacing `src/col/like/{simd.c,x86.c,neon.c}` together with `shred_simd.rs`
//! and backed by `sift_shred::like` + `sift_simd`.

use core::ptr;
use core::slice;

use sift_abi::{SIFT_CPU_AVX2, SIFT_CPU_NEON, SIFT_SIMD_AVX2, SIFT_SIMD_NEON};
use sift_shred::like::{LikeNeedle, LikeShape, has_high_byte, parse_like_shape};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::shred_simd::{sift_like_find_avx2, sift_like_fold_ascii_avx2, sift_like_has_high_avx2};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::shred_simd::{sift_like_find_neon, sift_like_fold_ascii_neon, sift_like_has_high_neon};

/// C-ABI mirror of `SiftLikeVerdict` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftLikeVerdict {
    No = 0,
    Yes = 1,
    Maybe = 2,
}

/// C-ABI mirror of `SiftLikeShape` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftLikeShape {
    Other = 0,
    Contains = 1,
    Prefix = 2,
    Suffix = 3,
    Equal = 4,
}

/// C-ABI mirror of `SiftLikeNeedle` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLikeNeedle {
    pub bytes: *mut u8,
    pub len: u32,
    pub fold: bool,
    pub has_ik: bool,
    pub first: u8,
    pub last: u8,
    pub first_or: u8,
    pub last_or: u8,
    pub tw_periodic: bool,
    pub tw_ell: i32,
    pub tw_per: u32,
}

/// C-ABI mirror of `SiftLikeSimdOps` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLikeSimdOps {
    pub find: unsafe extern "C" fn(nd: *const SiftLikeNeedle, hay: *const u8, hlen: usize) -> i64,
    pub has_high: unsafe extern "C" fn(p: *const u8, len: usize) -> bool,
    pub fold_ascii: unsafe extern "C" fn(src: *const u8, dst: *mut u8, len: usize) -> bool,
}

#[inline]
pub const fn ascii_lower(c: u8) -> u8 {
    if c >= b'A' && c <= b'Z' { c + 32 } else { c }
}

#[inline]
const fn fold_or(c: u8) -> u8 {
    if c >= b'a' && c <= b'z' { 0x20 } else { 0x00 }
}

#[derive(Debug)]
pub(crate) enum FindPreflight {
    Done(i64),
    Search(SiftLikeNeedle),
}

#[inline(always)]
pub(crate) unsafe fn like_find_preflight(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> FindPreflight {
    if nd.is_null() {
        return FindPreflight::Done(-1);
    }
    // SAFETY: caller guarantees valid `nd`.
    let n = unsafe { *nd };
    if n.len == 0 {
        return FindPreflight::Done(0);
    }
    if hlen < n.len as usize || hay.is_null() {
        return FindPreflight::Done(-1);
    }
    FindPreflight::Search(n)
}

#[inline(always)]
pub(crate) unsafe fn verify_or_fallback(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
    base: usize,
    pos: usize,
    m: usize,
    spent: &mut usize,
) -> Option<i64> {
    // SAFETY: caller guarantees `hay.add(pos)` holds at least `m` readable bytes.
    if unsafe { sift_like_verify(nd, hay.add(pos)) } {
        return Some(pos as i64);
    }
    *spent += m;
    if *spent > 4 * base + 1024 {
        // SAFETY: `base <= hlen`, remaining haystack slice has `hlen - base` bytes.
        let r = unsafe { sift_like_find_twoway(nd, hay.add(base), hlen - base) };
        return Some(if r < 0 { -1 } else { base as i64 + r });
    }
    None
}

/// # Safety
/// `nd` must point to writable `SiftLikeNeedle`; `folded` must be valid for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_needle_borrow(
    nd: *mut SiftLikeNeedle,
    folded: *const u8,
    len: u32,
    fold: bool,
) {
    if nd.is_null() {
        return;
    }
    let slice = if len == 0 || folded.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `folded` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(folded, len as usize) }
    };
    let has_ik = fold && slice.iter().any(|&b| b == b'i' || b == b'k');
    let first = slice.first().copied().unwrap_or(0);
    let last = slice.last().copied().unwrap_or(0);
    let out = SiftLikeNeedle {
        bytes: folded.cast_mut(),
        len,
        fold,
        has_ik,
        first,
        last,
        first_or: if fold && !slice.is_empty() {
            fold_or(first)
        } else {
            0
        },
        last_or: if fold && !slice.is_empty() {
            fold_or(last)
        } else {
            0
        },
        tw_periodic: false,
        tw_ell: 0,
        tw_per: 1,
    };
    // SAFETY: `nd` is valid writable `SiftLikeNeedle` storage.
    unsafe { ptr::write(nd, out) };
}

/// # Safety
/// `nd` must be initialized; `at` must be readable for at least `nd->len` bytes.
pub unsafe extern "C" fn sift_like_verify(nd: *const SiftLikeNeedle, at: *const u8) -> bool {
    if nd.is_null() || at.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `nd` is valid and `at`/`nd.bytes` hold `nd.len` readable bytes.
    let n = unsafe { &*nd };
    let m = n.len as usize;
    if m <= 2 {
        return true;
    }
    // SAFETY: `m > 2`, so `[1..m-1]` is valid for both `at` and `n.bytes`.
    let (a, b) = unsafe {
        (
            slice::from_raw_parts(at.add(1), m - 2),
            slice::from_raw_parts(n.bytes.add(1), m - 2),
        )
    };
    if !n.fold {
        return a == b;
    }
    a.iter().zip(b.iter()).all(|(&x, &y)| ascii_lower(x) == y)
}

/// # Safety
/// `nd` must be initialized; `hay` must hold `hlen` readable bytes when `hlen > 0`.
pub unsafe extern "C" fn sift_like_find_twoway(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    if nd.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees `nd` is initialized.
    let n = unsafe { &*nd };
    let m = n.len as usize;
    if m == 0 {
        return 0;
    }
    if hlen < m || hay.is_null() || n.bytes.is_null() {
        return -1;
    }
    // SAFETY: `n.bytes` holds `m` bytes and `hay` holds `hlen` bytes.
    let (x, h) = unsafe {
        (
            slice::from_raw_parts(n.bytes, m),
            slice::from_raw_parts(hay, hlen),
        )
    };
    let needle = LikeNeedle::from_folded(x.to_vec(), n.fold);
    needle.find_twoway(h).map_or(-1, |pos| pos as i64)
}

/// # Safety
/// `nd` must be initialized; `hay` must hold `hlen` readable bytes when `hlen > 0`.
pub unsafe extern "C" fn sift_like_find_scalar(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    // SAFETY: caller guarantees valid `nd` and `hay[..hlen]`.
    let n = match unsafe { like_find_preflight(nd, hay, hlen) } {
        FindPreflight::Done(r) => return r,
        FindPreflight::Search(n) => n,
    };
    let m = n.len as usize;
    // SAFETY: caller guarantees `hay` holds `hlen` readable bytes.
    let h = unsafe { slice::from_raw_parts(hay, hlen) };
    if !n.fold && m == 1 {
        return h
            .iter()
            .position(|&b| b == n.first)
            .map_or(-1, |p| p as i64);
    }
    let mut spent = 0usize;
    for pos in 0..=(hlen - m) {
        let ends_ok = if n.fold {
            ascii_lower(h[pos]) == n.first && ascii_lower(h[pos + m - 1]) == n.last
        } else {
            h[pos] == n.first && h[pos + m - 1] == n.last
        };
        if !ends_ok {
            continue;
        }
        // SAFETY: `pos + m <= hlen`; fallback starts at `pos + 1 <= hlen`.
        if let Some(res) = unsafe { verify_or_fallback(nd, hay, hlen, pos + 1, pos, m, &mut spent) }
        {
            return res;
        }
    }
    -1
}

pub(crate) unsafe extern "C" fn like_has_high_scalar(p: *const u8, len: usize) -> bool {
    if len == 0 || p.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `p` holds `len` readable bytes.
    has_high_byte(unsafe { slice::from_raw_parts(p, len) })
}

pub(crate) unsafe extern "C" fn like_fold_ascii_scalar(
    src: *const u8,
    dst: *mut u8,
    len: usize,
) -> bool {
    if len == 0 || src.is_null() || dst.is_null() {
        return false;
    }
    let mut hi = false;
    for i in 0..len {
        // SAFETY: raw pointers allow aliasing (`src == dst` in-place fold) within `0..len`.
        unsafe {
            let b = *src.add(i);
            hi |= (b & 0x80) != 0;
            *dst.add(i) = if b.is_ascii_uppercase() { b | 0x20 } else { b };
        }
    }
    hi
}

static LIKE_SIMD_SCALAR: SiftLikeSimdOps = SiftLikeSimdOps {
    find: sift_like_find_scalar,
    has_high: like_has_high_scalar,
    fold_ascii: like_fold_ascii_scalar,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
static LIKE_SIMD_AVX2: SiftLikeSimdOps = SiftLikeSimdOps {
    find: sift_like_find_avx2,
    has_high: sift_like_has_high_avx2,
    fold_ascii: sift_like_fold_ascii_avx2,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
static LIKE_SIMD_NEON: SiftLikeSimdOps = SiftLikeSimdOps {
    find: sift_like_find_neon,
    has_high: sift_like_has_high_neon,
    fold_ascii: sift_like_fold_ascii_neon,
};

/// Active LIKE SIMD ops pointer exported for C callers (`extern const SiftLikeSimdOps *sift_like_simd`).
#[unsafe(no_mangle)]
pub static sift_like_simd: core::sync::atomic::AtomicPtr<SiftLikeSimdOps> =
    core::sync::atomic::AtomicPtr::new((&raw const LIKE_SIMD_SCALAR).cast_mut());

#[unsafe(no_mangle)]
pub extern "C" fn sift_like_simd_for(level: u32) -> *const SiftLikeSimdOps {
    let snap = sift_simd::cpu_state().snapshot();
    let eff = level.min(snap.detected);
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    if eff >= SIFT_SIMD_AVX2 && (snap.flags & SIFT_CPU_AVX2) != 0 {
        return &LIKE_SIMD_AVX2;
    }
    #[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
    if eff >= SIFT_SIMD_NEON && (snap.flags & SIFT_CPU_NEON) != 0 {
        return &LIKE_SIMD_NEON;
    }
    let _ = (
        eff,
        snap,
        SIFT_CPU_AVX2,
        SIFT_CPU_NEON,
        SIFT_SIMD_AVX2,
        SIFT_SIMD_NEON,
    );
    &LIKE_SIMD_SCALAR
}

/// Refreshes the exported `sift_like_simd` pointer from `sift_simd::cpu_state()`.
pub fn rebind_like_simd() {
    let ops = sift_like_simd_for(sift_simd::cpu_state().active_level());
    sift_like_simd.store(ops.cast_mut(), core::sync::atomic::Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_like_simd_init() {
    rebind_like_simd();
}

#[inline]
fn like_active_ops() -> &'static SiftLikeSimdOps {
    let ptr = sift_like_simd_for(sift_simd::cpu_state().active_level());
    // SAFETY: `sift_like_simd_for` always returns a valid `'static` ops table pointer.
    unsafe { &*ptr }
}

/// # Safety
/// `nd` must be initialized; `hay` valid for `hlen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_find(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    if nd.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees valid `nd`.
    let m = unsafe { (*nd).len as usize };
    if m == 0 {
        return 0;
    }
    if hlen < m {
        return -1;
    }
    // SAFETY: caller guarantees valid `nd` and `hay[..hlen]`.
    unsafe { (like_active_ops().find)(nd, hay, hlen) }
}

/// # Safety
/// `p` must hold `len` readable bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_has_high(p: *const u8, len: usize) -> bool {
    // SAFETY: forwards valid pointer/length to active ops table.
    unsafe { (like_active_ops().has_high)(p, len) }
}

/// # Safety
/// `src` and `dst` must hold `len` bytes (may alias).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_fold_ascii(src: *const u8, dst: *mut u8, len: usize) -> bool {
    // SAFETY: forwards valid pointers/length to active ops table.
    unsafe { (like_active_ops().fold_ascii)(src, dst, len) }
}

/// # Safety
/// `nd` must be initialized; `s` valid for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_test(
    nd: *const SiftLikeNeedle,
    s: *const u8,
    len: u32,
) -> SiftLikeVerdict {
    if nd.is_null() {
        return SiftLikeVerdict::No;
    }
    // SAFETY: caller guarantees valid `nd` and `s[..len]`.
    if unsafe { sift_like_find(nd, s, len as usize) } >= 0 {
        return SiftLikeVerdict::Yes;
    }
    // SAFETY: caller guarantees valid `nd`.
    let has_ik = unsafe { (*nd).has_ik };
    if !has_ik {
        return SiftLikeVerdict::No;
    }
    // SAFETY: caller guarantees `s[..len]` is readable.
    if unsafe { sift_like_has_high(s, len as usize) } {
        SiftLikeVerdict::Maybe
    } else {
        SiftLikeVerdict::No
    }
}

#[inline]
unsafe fn eq_raw_bytes(a: *const u8, b: *const u8, m: usize) -> bool {
    if m == 0 {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `a` and `b` hold `m` readable bytes.
    unsafe { slice::from_raw_parts(a, m) == slice::from_raw_parts(b, m) }
}

/// # Safety
/// `lit` must be initialized; `s` valid for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_shape_holds(
    shape: SiftLikeShape,
    lit: *const SiftLikeNeedle,
    s: *const u8,
    len: u32,
) -> bool {
    if lit.is_null() {
        return false;
    }
    // SAFETY: caller guarantees valid `lit`.
    let l = unsafe { &*lit };
    let m = l.len as usize;
    let slen = len as usize;
    match shape {
        SiftLikeShape::Contains => {
            // SAFETY: caller guarantees valid `lit` and `s[..slen]`.
            unsafe { sift_like_find(lit, s, slen) >= 0 }
        }
        SiftLikeShape::Prefix => {
            // SAFETY: when `slen >= m`, `s` and `l.bytes` hold `m` readable bytes.
            slen >= m && unsafe { eq_raw_bytes(s, l.bytes, m) }
        }
        SiftLikeShape::Suffix => {
            // SAFETY: when `slen >= m`, `s.add(slen - m)` and `l.bytes` hold `m` readable bytes.
            slen >= m && unsafe { eq_raw_bytes(s.add(slen - m), l.bytes, m) }
        }
        SiftLikeShape::Equal | SiftLikeShape::Other => {
            // SAFETY: when `slen == m`, `s` and `l.bytes` hold `m` readable bytes.
            slen == m && unsafe { eq_raw_bytes(s, l.bytes, m) }
        }
    }
}

/// # Safety
/// `nd` initialized; `off` holds `n + 1` entries; `bytes` holds `off[n]` bytes;
/// `match_bits` (and non-null `maybe_bits`) hold `ceil(n / 64)` writable u64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_dict(
    nd: *const SiftLikeNeedle,
    n: u32,
    off: *const u32,
    bytes: *const u8,
    match_bits: *mut u64,
    maybe_bits: *mut u64,
) -> u32 {
    if nd.is_null() || match_bits.is_null() {
        return 0;
    }
    let count = n as usize;
    let nw = count.div_ceil(64);
    // SAFETY: caller guarantees `match_bits` has `nw` writable u64s.
    let matches = unsafe { slice::from_raw_parts_mut(match_bits, nw) };
    matches.fill(0);
    if !maybe_bits.is_null() {
        // SAFETY: caller guarantees `maybe_bits` has `nw` writable u64s.
        unsafe { slice::from_raw_parts_mut(maybe_bits, nw) }.fill(0);
    }
    if count == 0 {
        return 0;
    }
    // SAFETY: caller guarantees valid `nd`.
    let needle = unsafe { &*nd };
    let m = needle.len as usize;
    if m == 0 {
        for i in 0..count {
            matches[i >> 6] |= 1u64 << (i & 63);
        }
        return n;
    }
    if off.is_null() || bytes.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `off` holds `count + 1` entries.
    let offs = unsafe { slice::from_raw_parts(off, count + 1) };
    let total = offs[count] as usize;
    let find_fn = like_active_ops().find;
    let mut tw_cached: Option<LikeNeedle> = None;
    let mut boundary_hits = 0u32;
    let mut found = 0u32;
    let mut e = 0usize;
    let mut start = 0usize;
    while start + m <= total {
        let at = if let Some(ref tw) = tw_cached {
            // SAFETY: `bytes[start..total]` is valid for `total - start` bytes.
            let hay = unsafe { slice::from_raw_parts(bytes.add(start), total - start) };
            tw.find_twoway(hay).map_or(-1, |p| p as i64)
        } else {
            // SAFETY: `bytes.add(start)` has `total - start` readable bytes.
            unsafe { find_fn(nd, bytes.add(start), total - start) }
        };
        if at < 0 {
            break;
        }
        let pos = start + (at as usize);
        while e < count && (offs[e + 1] as usize) <= pos {
            e += 1;
        }
        if e >= count {
            break;
        }
        if pos + m <= offs[e + 1] as usize {
            matches[e >> 6] |= 1u64 << (e & 63);
            found += 1;
        } else if tw_cached.is_none() {
            // Repeated boundary-crossing matches (e.g. `a^150|a^150` vs `a^180`) would
            // re-trigger Two-Way factorization on every entry; build `LikeNeedle` once.
            boundary_hits += 1;
            if boundary_hits >= 2 && !needle.bytes.is_null() {
                // SAFETY: `needle.bytes` holds `m` readable bytes.
                let x = unsafe { slice::from_raw_parts(needle.bytes, m) };
                tw_cached = Some(LikeNeedle::from_folded(x.to_vec(), needle.fold));
            }
        }
        e += 1;
        start = offs[e] as usize;
    }
    if needle.has_ik && !maybe_bits.is_null() {
        // SAFETY: caller guarantees `maybe_bits` has `nw` writable u64s.
        let maybe = unsafe { slice::from_raw_parts_mut(maybe_bits, nw) };
        for i in 0..count {
            if ((matches[i >> 6] >> (i & 63)) & 1) == 0 {
                let lo = offs[i] as usize;
                let hi = offs[i + 1] as usize;
                // SAFETY: `bytes[lo..hi]` lies within `bytes[..total]`.
                if unsafe { sift_like_has_high(bytes.add(lo), hi - lo) } {
                    maybe[i >> 6] |= 1u64 << (i & 63);
                    found += 1;
                }
            }
        }
    }
    found
}

/// # Safety
/// `pat` valid for `len` bytes; `lit` holds `len` writable bytes; `litlen` valid writable `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_parse(
    pat: *const u8,
    len: u32,
    lit: *mut u8,
    litlen: *mut u32,
) -> SiftLikeShape {
    let pat_slice = if len == 0 || pat.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `pat` holds `len` readable bytes.
        unsafe { slice::from_raw_parts(pat, len as usize) }
    };
    let (shape, best) = parse_like_shape(pat_slice, Some(b'\\'));
    if !lit.is_null() && !best.is_empty() {
        // SAFETY: `best.len() <= len` and `lit` holds `len` writable bytes.
        unsafe { ptr::copy_nonoverlapping(best.as_ptr(), lit, best.len()) };
    }
    if !litlen.is_null() {
        // SAFETY: `litlen` is valid writable u32.
        unsafe { *litlen = best.len() as u32 };
    }
    match shape {
        LikeShape::Other => SiftLikeShape::Other,
        LikeShape::Contains => SiftLikeShape::Contains,
        LikeShape::Prefix => SiftLikeShape::Prefix,
        LikeShape::Suffix => SiftLikeShape::Suffix,
        LikeShape::Equal => SiftLikeShape::Equal,
    }
}
