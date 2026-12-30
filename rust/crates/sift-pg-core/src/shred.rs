#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::shred_simd::{sift_like_find_avx2, sift_like_fold_ascii_avx2, sift_like_has_high_avx2};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::shred_simd::{sift_like_find_neon, sift_like_fold_ascii_neon, sift_like_has_high_neon};
use core::ptr;
use sift_abi::{SIFT_CPU_AVX2, SIFT_CPU_NEON, SIFT_SIMD_AVX2, SIFT_SIMD_NEON};
use sift_shred::like::{LikeNeedle, LikeShape, has_high_byte, parse_like_shape};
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
sift_pg_base::from_zeros!(SiftLikeNeedle);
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
    unsafe {
        if sift_like_verify(nd, hay.add(pos)) {
            return Some(pos as i64);
        }
        *spent += m;
        if *spent > 4 * base + 1024 {
            let r = sift_like_find_twoway(nd, hay.add(base), hlen - base);
            return Some(if r < 0 { -1 } else { base as i64 + r });
        }
        None
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_needle_borrow(
    nd: *mut SiftLikeNeedle,
    folded: *const u8,
    len: u32,
    fold: bool,
) {
    unsafe {
        if nd.is_null() {
            return;
        }
        let slice = if len == 0 || folded.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(folded, len as usize)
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
        ptr::write(nd, out);
    }
}
pub unsafe fn sift_like_verify(nd: *const SiftLikeNeedle, at: *const u8) -> bool {
    unsafe {
        if nd.is_null() || at.is_null() {
            return false;
        }
        let n = &*nd;
        let m = n.len as usize;
        if m <= 2 {
            return true;
        }
        let (a, b) = (
            sift_pg_base::guard::opt_slice(at.add(1), m - 2),
            sift_pg_base::guard::opt_slice(n.bytes.add(1), m - 2),
        );
        if !n.fold {
            return a == b;
        }
        a.iter().zip(b.iter()).all(|(&x, &y)| ascii_lower(x) == y)
    }
}
pub unsafe fn sift_like_find_twoway(nd: *const SiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
    unsafe {
        if nd.is_null() {
            return -1;
        }
        let n = &*nd;
        let m = n.len as usize;
        if m == 0 {
            return 0;
        }
        if hlen < m || hay.is_null() || n.bytes.is_null() {
            return -1;
        }
        let (x, h) = (
            sift_pg_base::guard::opt_slice(n.bytes, m),
            sift_pg_base::guard::opt_slice(hay, hlen),
        );
        let needle = LikeNeedle::from_folded(x.to_vec(), n.fold);
        needle.find_twoway(h).map_or(-1, |pos| pos as i64)
    }
}
pub unsafe extern "C" fn sift_like_find_scalar(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    unsafe {
        let n = match like_find_preflight(nd, hay, hlen) {
            FindPreflight::Done(r) => return r,
            FindPreflight::Search(n) => n,
        };
        let m = n.len as usize;
        let h = sift_pg_base::guard::opt_slice(hay, hlen);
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
            if let Some(res) = verify_or_fallback(nd, hay, hlen, pos + 1, pos, m, &mut spent) {
                return res;
            }
        }
        -1
    }
}
pub(crate) unsafe extern "C" fn like_has_high_scalar(p: *const u8, len: usize) -> bool {
    if len == 0 || p.is_null() {
        return false;
    }
    has_high_byte(unsafe { sift_pg_base::guard::opt_slice(p, len) })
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
#[unsafe(no_mangle)]
pub static sift_like_simd: core::sync::atomic::AtomicPtr<SiftLikeSimdOps> =
    core::sync::atomic::AtomicPtr::new((&raw const LIKE_SIMD_SCALAR).cast_mut());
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
    unsafe { &*ptr }
}
pub unsafe extern "C" fn sift_like_find(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> i64 {
    unsafe {
        if nd.is_null() {
            return -1;
        }
        let m = (*nd).len as usize;
        if m == 0 {
            return 0;
        }
        if hlen < m {
            return -1;
        }
        (like_active_ops().find)(nd, hay, hlen)
    }
}
pub unsafe extern "C" fn sift_like_has_high(p: *const u8, len: usize) -> bool {
    unsafe { (like_active_ops().has_high)(p, len) }
}
pub unsafe extern "C" fn sift_like_fold_ascii(src: *const u8, dst: *mut u8, len: usize) -> bool {
    unsafe { (like_active_ops().fold_ascii)(src, dst, len) }
}
pub unsafe fn sift_like_test(nd: *const SiftLikeNeedle, s: *const u8, len: u32) -> SiftLikeVerdict {
    unsafe {
        if nd.is_null() {
            return SiftLikeVerdict::No;
        }
        if sift_like_find(nd, s, len as usize) >= 0 {
            return SiftLikeVerdict::Yes;
        }
        let has_ik = (*nd).has_ik;
        if !has_ik {
            return SiftLikeVerdict::No;
        }
        if sift_like_has_high(s, len as usize) {
            SiftLikeVerdict::Maybe
        } else {
            SiftLikeVerdict::No
        }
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
    unsafe { sift_pg_base::guard::opt_slice(a, m) == sift_pg_base::guard::opt_slice(b, m) }
}
pub unsafe fn sift_like_shape_holds(
    shape: SiftLikeShape,
    lit: *const SiftLikeNeedle,
    s: *const u8,
    len: u32,
) -> bool {
    unsafe {
        if lit.is_null() {
            return false;
        }
        let l = &*lit;
        let (m, slen) = (l.len as usize, len as usize);
        match shape {
            SiftLikeShape::Contains => sift_like_find(lit, s, slen) >= 0,
            SiftLikeShape::Prefix => slen >= m && eq_raw_bytes(s, l.bytes, m),
            SiftLikeShape::Suffix => slen >= m && eq_raw_bytes(s.add(slen - m), l.bytes, m),
            SiftLikeShape::Equal | SiftLikeShape::Other => slen == m && eq_raw_bytes(s, l.bytes, m),
        }
    }
}
pub unsafe extern "C" fn sift_like_dict(
    nd: *const SiftLikeNeedle,
    n: u32,
    off: *const u32,
    bytes: *const u8,
    match_bits: *mut u64,
    maybe_bits: *mut u64,
) -> u32 {
    unsafe {
        if nd.is_null() || match_bits.is_null() {
            return 0;
        }
        let count = n as usize;
        let nw = count.div_ceil(64);
        let matches = sift_pg_base::guard::opt_slice_mut(match_bits, nw);
        matches.fill(0);
        if !maybe_bits.is_null() {
            sift_pg_base::guard::opt_slice_mut(maybe_bits, nw).fill(0);
        }
        if count == 0 {
            return 0;
        }
        let needle = &*nd;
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
        let offs = sift_pg_base::guard::opt_slice(off, count + 1);
        let total = offs[count] as usize;
        let find_fn = like_active_ops().find;
        let mut tw_cached: Option<LikeNeedle> = None;
        let (mut boundary_hits, mut found, mut e, mut start) = (0u32, 0u32, 0usize, 0usize);
        while start + m <= total {
            let at = if let Some(ref tw) = tw_cached {
                let hay = sift_pg_base::guard::opt_slice(bytes.add(start), total - start);
                tw.find_twoway(hay).map_or(-1, |p| p as i64)
            } else {
                find_fn(nd, bytes.add(start), total - start)
            };
            if at < 0 {
                break;
            }
            let pos = start + (at as usize);
            e += offs[e + 1..=count]
                .iter()
                .take_while(|&&o| (o as usize) <= pos)
                .count();
            if e >= count {
                break;
            }
            if pos + m <= offs[e + 1] as usize {
                matches[e >> 6] |= 1u64 << (e & 63);
                found += 1;
            } else if tw_cached.is_none() {
                boundary_hits += 1;
                if boundary_hits >= 2 && !needle.bytes.is_null() {
                    let x = sift_pg_base::guard::opt_slice(needle.bytes, m);
                    tw_cached = Some(LikeNeedle::from_folded(x.to_vec(), needle.fold));
                }
            }
            e += 1;
            start = offs[e] as usize;
        }
        if needle.has_ik && !maybe_bits.is_null() {
            let maybe = sift_pg_base::guard::opt_slice_mut(maybe_bits, nw);
            for i in 0..count {
                if ((matches[i >> 6] >> (i & 63)) & 1) == 0 {
                    let lo = offs[i] as usize;
                    let hi = offs[i + 1] as usize;
                    if sift_like_has_high(bytes.add(lo), hi - lo) {
                        maybe[i >> 6] |= 1u64 << (i & 63);
                        found += 1;
                    }
                }
            }
        }
        found
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_parse(
    pat: *const u8,
    len: u32,
    lit: *mut u8,
    litlen: *mut u32,
) -> SiftLikeShape {
    unsafe {
        let pat_slice = if len == 0 || pat.is_null() {
            &[][..]
        } else {
            sift_pg_base::guard::opt_slice(pat, len as usize)
        };
        let (shape, best) = parse_like_shape(pat_slice, Some(b'\\'));
        if !lit.is_null() && !best.is_empty() {
            sift_pg_base::guard::write_slice(lit, best.as_ref());
        }
        if !litlen.is_null() {
            *litlen = best.len() as u32;
        }
        match shape {
            LikeShape::Other => SiftLikeShape::Other,
            LikeShape::Contains => SiftLikeShape::Contains,
            LikeShape::Prefix => SiftLikeShape::Prefix,
            LikeShape::Suffix => SiftLikeShape::Suffix,
            LikeShape::Equal => SiftLikeShape::Equal,
        }
    }
}
