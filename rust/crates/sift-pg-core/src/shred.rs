#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::shred_simd::{sift_like_find_avx2, sift_like_fold_ascii_avx2, sift_like_has_high_avx2};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::shred_simd::{sift_like_find_neon, sift_like_fold_ascii_neon, sift_like_has_high_neon};
use core::ptr;
use sift_abi::{SIFT_CPU_AVX2, SIFT_CPU_NEON, SIFT_SIMD_AVX2, SIFT_SIMD_NEON};
pub use sift_host::shred_wire_types::{SiftLikeShape, SiftLikeVerdict};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_shred::like::{LikeNeedle, LikeShape, has_high_byte, parse_like_shape};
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
pub(crate) enum FindPreflight<'a> {
    Done(i64),
    Search(SiftLikeNeedle, &'a [u8], &'a [u8]),
}
#[inline(always)]
pub(crate) unsafe fn opt_bytes<'a>(p: *const u8, len: usize) -> Option<&'a [u8]> {
    (len == 0 || !p.is_null()).then(|| unsafe { opt_slice(p, len) })
}
#[inline(always)]
pub(crate) unsafe fn like_find_preflight<'a>(
    nd: *const SiftLikeNeedle,
    hay: *const u8,
    hlen: usize,
) -> FindPreflight<'a> {
    unsafe {
        let Some(n) = nd.as_ref().copied() else {
            return FindPreflight::Done(-1);
        };
        let m = n.len as usize;
        if m == 0 {
            return FindPreflight::Done(0);
        }
        let (Some(needle), Some(hay_s)) = (opt_bytes(n.bytes, m), opt_bytes(hay, hlen)) else {
            return FindPreflight::Done(-1);
        };
        if hay_s.len() < m { FindPreflight::Done(-1) } else { FindPreflight::Search(n, needle, hay_s) }
    }
}
#[inline(always)]
pub(crate) fn like_verify_slice(needle: &[u8], fold: bool, at: &[u8]) -> bool {
    let m = needle.len();
    if m <= 2 {
        return true;
    }
    let (Some(a), Some(b)) = (at.get(1..m - 1), needle.get(1..m - 1)) else {
        return false;
    };
    if !fold { a == b } else { a.iter().zip(b).all(|(&x, &y)| ascii_lower(x) == y) }
}
#[inline(always)]
pub(crate) fn like_find_twoway_slice(needle: &[u8], fold: bool, hay: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    (hay.len() >= needle.len()).then(|| LikeNeedle::from_folded(needle.to_vec(), fold).find_twoway(hay)).flatten()
}
#[inline(always)]
pub(crate) fn like_verify_or_fallback(
    needle: &[u8],
    fold: bool,
    hay: &[u8],
    base: usize,
    pos: usize,
    spent: &mut usize,
) -> Option<i64> {
    if like_verify_slice(needle, fold, hay.get(pos..).unwrap_or(&[])) {
        return Some(pos as i64);
    }
    *spent += needle.len();
    if *spent > 4 * base + 1024 {
        let found = like_find_twoway_slice(needle, fold, hay.get(base..).unwrap_or(&[]));
        return Some(found.map_or(-1, |r| (base + r) as i64));
    }
    None
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_needle_borrow(nd: *mut SiftLikeNeedle, folded: *const u8, len: u32, fold: bool) {
    if nd.is_null() {
        return;
    }
    unsafe {
        let slice = opt_bytes(folded, len as usize).unwrap_or(&[]);
        let (first, last) = (slice.first().copied().unwrap_or(0), slice.last().copied().unwrap_or(0));
        let out = SiftLikeNeedle {
            bytes: folded.cast_mut(),
            len,
            fold,
            has_ik: fold && slice.iter().any(|&b| b == b'i' || b == b'k'),
            first,
            last,
            first_or: if fold && !slice.is_empty() { fold_or(first) } else { 0 },
            last_or: if fold && !slice.is_empty() { fold_or(last) } else { 0 },
            tw_periodic: false,
            tw_ell: 0,
            tw_per: 1,
        };
        ptr::write(nd, out);
    }
}
pub unsafe fn sift_like_find_twoway(nd: *const SiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
    match unsafe { like_find_preflight(nd, hay, hlen) } {
        FindPreflight::Done(r) => r,
        FindPreflight::Search(n, needle, hay_s) => {
            like_find_twoway_slice(needle, n.fold, hay_s).map_or(-1, |pos| pos as i64)
        }
    }
}
pub(crate) fn like_find_scalar_slice(n: &SiftLikeNeedle, needle: &[u8], h: &[u8]) -> i64 {
    let m = needle.len();
    if m == 0 {
        return 0;
    }
    if h.len() < m {
        return -1;
    }
    if !n.fold && m == 1 {
        return h.iter().position(|&b| b == n.first).map_or(-1, |p| p as i64);
    }
    let mut spent = 0usize;
    for pos in 0..=(h.len() - m) {
        let ends_ok = if n.fold {
            ascii_lower(h[pos]) == n.first && ascii_lower(h[pos + m - 1]) == n.last
        } else {
            h[pos] == n.first && h[pos + m - 1] == n.last
        };
        if ends_ok && let Some(res) = like_verify_or_fallback(needle, n.fold, h, pos + 1, pos, &mut spent) {
            return res;
        }
    }
    -1
}
pub unsafe extern "C" fn sift_like_find_scalar(nd: *const SiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
    match unsafe { like_find_preflight(nd, hay, hlen) } {
        FindPreflight::Done(r) => r,
        FindPreflight::Search(n, needle, hay_s) => like_find_scalar_slice(&n, needle, hay_s),
    }
}
pub(crate) unsafe extern "C" fn like_has_high_scalar(p: *const u8, len: usize) -> bool {
    unsafe { opt_bytes(p, len) }.is_some_and(has_high_byte)
}
#[inline(always)]
fn fold_byte(b: u8, hi: &mut bool) -> u8 {
    *hi |= (b & 0x80) != 0;
    if b.is_ascii_uppercase() { b | 0x20 } else { b }
}
#[inline(never)]
fn fold_tail_inplace(rem: &mut [u8], mut hi: bool) -> bool {
    for b in rem {
        *b = fold_byte(*b, &mut hi);
    }
    hi
}
#[inline(never)]
fn fold_tail_copy(src: &[u8], dst: &mut [u8], mut hi: bool) -> bool {
    for (&s, d) in src.iter().zip(dst) {
        *d = fold_byte(s, &mut hi);
    }
    hi
}
#[inline(always)]
pub(crate) unsafe fn fold_ascii_chunked<const N: usize, S>(
    src: *const u8,
    dst: *mut u8,
    len: usize,
    mut state: S,
    mut block: impl FnMut(&mut S, &[u8; N], &mut [u8; N]),
    finish: impl FnOnce(S) -> bool,
) -> bool {
    if len == 0 || src.is_null() || dst.is_null() {
        return false;
    }
    if src == dst.cast_const() {
        let rem = unsafe { opt_slice_mut(dst, len) };
        let (chunks, tail) = rem.as_chunks_mut::<N>();
        for b in chunks {
            let copy = *b;
            block(&mut state, &copy, b);
        }
        let hi = finish(state);
        if tail.is_empty() { hi } else { fold_tail_inplace(tail, hi) }
    } else {
        let (s_rem, d_rem) = unsafe { (opt_slice(src, len), opt_slice_mut(dst, len)) };
        let ((s_chunks, s_tail), (d_chunks, d_tail)) = (s_rem.as_chunks::<N>(), d_rem.as_chunks_mut::<N>());
        for (s, d) in s_chunks.iter().zip(d_chunks) {
            block(&mut state, s, d);
        }
        let hi = finish(state);
        if s_tail.is_empty() { hi } else { fold_tail_copy(s_tail, d_tail, hi) }
    }
}
#[inline(always)]
pub(crate) unsafe fn has_high_chunked<const N: usize>(
    p: *const u8,
    len: usize,
    mut hit: impl FnMut(&[u8; N]) -> bool,
) -> bool {
    let Some(bytes) = (unsafe { opt_bytes(p, len) }) else {
        return false;
    };
    let (blocks, rest) = bytes.as_chunks::<N>();
    blocks.iter().any(&mut hit) || rest.iter().any(|&b| (b & 0x80) != 0)
}
pub(crate) unsafe extern "C" fn like_fold_ascii_scalar(src: *const u8, dst: *mut u8, len: usize) -> bool {
    if len == 0 || src.is_null() || dst.is_null() {
        return false;
    }
    unsafe {
        if src == dst.cast_const() {
            fold_tail_inplace(opt_slice_mut(dst, len), false)
        } else {
            fold_tail_copy(opt_slice(src, len), opt_slice_mut(dst, len), false)
        }
    }
}
static LIKE_SIMD_SCALAR: SiftLikeSimdOps =
    SiftLikeSimdOps { find: sift_like_find_scalar, has_high: like_has_high_scalar, fold_ascii: like_fold_ascii_scalar };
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
fn like_ops_for(level: u32) -> &'static SiftLikeSimdOps {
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
    let _ = (eff, snap, SIFT_CPU_AVX2, SIFT_CPU_NEON, SIFT_SIMD_AVX2, SIFT_SIMD_NEON);
    &LIKE_SIMD_SCALAR
}
pub extern "C" fn sift_like_simd_for(level: u32) -> *const SiftLikeSimdOps {
    like_ops_for(level)
}
pub fn rebind_like_simd() {
    sift_like_simd.store(
        sift_like_simd_for(sift_simd::cpu_state().active_level()).cast_mut(),
        core::sync::atomic::Ordering::Release,
    );
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_like_simd_init() {
    rebind_like_simd();
}
#[inline]
fn like_active_ops() -> &'static SiftLikeSimdOps {
    like_ops_for(sift_simd::cpu_state().active_level())
}
pub unsafe extern "C" fn sift_like_find(nd: *const SiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
    unsafe {
        let Some(n) = nd.as_ref() else {
            return -1;
        };
        let m = n.len as usize;
        if m == 0 {
            0
        } else if hlen < m {
            -1
        } else {
            (like_active_ops().find)(nd, hay, hlen)
        }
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
        let Some(n) = nd.as_ref() else {
            return SiftLikeVerdict::No;
        };
        if sift_like_find(nd, s, len as usize) >= 0 {
            SiftLikeVerdict::Yes
        } else if n.has_ik && sift_like_has_high(s, len as usize) {
            SiftLikeVerdict::Maybe
        } else {
            SiftLikeVerdict::No
        }
    }
}
pub unsafe fn sift_like_shape_holds(shape: SiftLikeShape, lit: *const SiftLikeNeedle, s: *const u8, len: u32) -> bool {
    unsafe {
        let Some(l) = lit.as_ref() else {
            return false;
        };
        if matches!(shape, SiftLikeShape::Contains) {
            return sift_like_find(lit, s, len as usize) >= 0;
        }
        let (Some(needle), Some(hay)) = (opt_bytes(l.bytes, l.len as usize), opt_bytes(s, len as usize)) else {
            return false;
        };
        match shape {
            SiftLikeShape::Prefix => hay.starts_with(needle),
            SiftLikeShape::Suffix => hay.ends_with(needle),
            SiftLikeShape::Equal | SiftLikeShape::Other => hay == needle,
            SiftLikeShape::Contains => false,
        }
    }
}
fn like_dict_slice(
    needle_meta: &SiftLikeNeedle,
    needle: &[u8],
    offs: &[u32],
    bytes: &[u8],
    matches: &mut [u64],
    mut maybe: Option<&mut [u64]>,
    find: impl Fn(&[u8]) -> i64,
    has_high: impl Fn(&[u8]) -> bool,
) -> u32 {
    let (count, m) = (offs.len().saturating_sub(1), needle.len());
    let total = (offs[count] as usize).min(bytes.len());
    let (mut tw_cached, mut boundary_hits, mut found, mut e, mut start) =
        (None::<LikeNeedle>, 0u32, 0u32, 0usize, 0usize);
    while start + m <= total {
        let hay = &bytes[start..total];
        let at = tw_cached.as_ref().map_or_else(|| find(hay), |tw| tw.find_twoway(hay).map_or(-1, |p| p as i64));
        if at < 0 {
            break;
        }
        let pos = start + (at as usize);
        e += offs[e + 1..=count].iter().take_while(|&&o| (o as usize) <= pos).count();
        if e >= count {
            break;
        }
        if pos + m <= offs[e + 1] as usize {
            matches[e >> 6] |= 1u64 << (e & 63);
            found += 1;
        } else if tw_cached.is_none() {
            boundary_hits += 1;
            if boundary_hits >= 2 {
                tw_cached = Some(LikeNeedle::from_folded(needle.to_vec(), needle_meta.fold));
            }
        }
        e += 1;
        start = offs[e] as usize;
    }
    if needle_meta.has_ik
        && let Some(mb) = maybe.as_deref_mut()
    {
        for i in 0..count {
            if ((matches[i >> 6] >> (i & 63)) & 1) == 0
                && has_high(&bytes[(offs[i] as usize).min(total)..(offs[i + 1] as usize).min(total)])
            {
                mb[i >> 6] |= 1u64 << (i & 63);
                found += 1;
            }
        }
    }
    found
}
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
    let (count, nw, ops) = (n as usize, (n as usize).div_ceil(64), like_active_ops());
    unsafe {
        let matches = opt_slice_mut(match_bits, nw);
        let mut maybe = (!maybe_bits.is_null()).then(|| opt_slice_mut(maybe_bits, nw));
        matches.fill(0);
        if let Some(mb) = maybe.as_deref_mut() {
            mb.fill(0);
        }
        let needle_meta = &*nd;
        let m = needle_meta.len as usize;
        if count == 0 {
            return 0;
        }
        if m == 0 {
            for i in 0..count {
                matches[i >> 6] |= 1u64 << (i & 63);
            }
            return n;
        }
        let Some(needle) = opt_bytes(needle_meta.bytes, m).filter(|_| !off.is_null() && !bytes.is_null()) else {
            return 0;
        };
        let offs = opt_slice(off, count + 1);
        like_dict_slice(
            needle_meta,
            needle,
            offs,
            opt_slice(bytes, offs[count] as usize),
            matches,
            maybe,
            |h| (ops.find)(nd, h.as_ptr(), h.len()),
            |h| (ops.has_high)(h.as_ptr(), h.len()),
        )
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_parse(pat: *const u8, len: u32, lit: *mut u8, litlen: *mut u32) -> SiftLikeShape {
    unsafe {
        let (shape, best) = parse_like_shape(opt_bytes(pat, len as usize).unwrap_or(&[]), Some(b'\\'));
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
