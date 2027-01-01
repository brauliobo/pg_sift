#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
use crate::shred_simd::{sift_like_find_avx2, sift_like_fold_ascii_avx2, sift_like_has_high_avx2};
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
use crate::shred_simd::{sift_like_find_neon, sift_like_fold_ascii_neon, sift_like_has_high_neon};
use core::{mem::MaybeUninit, ptr};
use sift_abi::{SIFT_CPU_AVX2, SIFT_CPU_NEON, SIFT_SIMD_AVX2, SIFT_SIMD_NEON};
pub use sift_host::shred_wire_types::{SiftLikeShape, SiftLikeVerdict};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_shred::like::{LikeNeedle, LikeShape, has_high_byte, parse_like_shape};
/// C-ABI mirror of `SiftLikeNeedle` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLikeNeedle {
    bytes: *mut u8,
    len: u32,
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
sift_pg_base::from_zeros!(CSiftLikeNeedle);

impl CSiftLikeNeedle {
    #[inline]
    pub const fn zero() -> Self {
        Self {
            bytes: ptr::null_mut(),
            len: 0,
            fold: false,
            has_ik: false,
            first: 0,
            last: 0,
            first_or: 0,
            last_or: 0,
            tw_periodic: false,
            tw_ell: 0,
            tw_per: 0,
        }
    }

    #[inline]
    fn build(slice: &[u8], len: u32, fold: bool) -> Self {
        let (first, last) = (slice.first().copied().unwrap_or(0), slice.last().copied().unwrap_or(0));
        Self {
            bytes: if len == 0 { ptr::null_mut() } else { slice.as_ptr().cast_mut() },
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
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub const fn as_ptr(&self) -> *const u8 {
        self.bytes.cast_const()
    }

    /// # Safety
    /// The pattern allocation must remain readable and unchanged for this borrow.
    #[inline]
    pub unsafe fn view(&self) -> SiftLikeNeedle<'_> {
        SiftLikeNeedle { raw: *self, bytes: unsafe { opt_slice(self.bytes, self.len()) } }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SiftLikeNeedle<'a> {
    raw: CSiftLikeNeedle,
    bytes: &'a [u8],
}

impl<'a> SiftLikeNeedle<'a> {
    pub const fn zero() -> Self {
        Self { raw: CSiftLikeNeedle::zero(), bytes: &[] }
    }

    /// ```compile_fail,E0597
    /// use sift_pg_core::shred::SiftLikeNeedle;
    /// let needle = {
    ///     let pattern = vec![b'x'];
    ///     SiftLikeNeedle::borrow(&pattern, false).unwrap()
    /// };
    /// let _ = needle.as_bytes();
    /// ```
    ///
    /// Checked constructor borrowing an already-folded slice; returns `None` if `folded.len() > u32::MAX`.
    #[inline]
    pub fn borrow(folded: &'a [u8], fold: bool) -> Option<Self> {
        let len = u32::try_from(folded.len()).ok()?;
        Some(Self { raw: CSiftLikeNeedle::build(folded, len, fold), bytes: folded })
    }

    /// # Safety
    /// `(folded, len)` stays readable and unchanged for `'a`. A null pointer gives the empty needle.
    #[inline]
    pub unsafe fn from_raw(folded: *const u8, len: u32, fold: bool) -> Self {
        let bytes = unsafe { opt_slice(folded, len as usize) };
        Self { raw: CSiftLikeNeedle::build(bytes, bytes.len() as u32, fold), bytes }
    }

    #[inline]
    pub fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    #[inline]
    pub fn as_abi(&self) -> &CSiftLikeNeedle {
        &self.raw
    }

    #[inline]
    pub fn find(&self, hay: &[u8]) -> Option<usize> {
        let m = self.raw.len();
        if m == 0 {
            return Some(0);
        }
        if hay.len() < m {
            return None;
        }
        let r = unsafe { (like_active_ops().find)(&self.raw, hay.as_ptr(), hay.len()) };
        usize::try_from(r).ok()
    }

    #[inline]
    pub fn test(&self, hay: &[u8]) -> SiftLikeVerdict {
        if self.find(hay).is_some() {
            SiftLikeVerdict::Yes
        } else if self.raw.has_ik && like_has_high(hay) {
            SiftLikeVerdict::Maybe
        } else {
            SiftLikeVerdict::No
        }
    }

    #[inline]
    pub fn shape_holds(&self, shape: SiftLikeShape, hay: &[u8]) -> bool {
        if self.raw.len() != self.bytes.len() {
            return false;
        }
        match shape {
            SiftLikeShape::Contains => self.find(hay).is_some(),
            SiftLikeShape::Prefix => hay.starts_with(self.bytes),
            SiftLikeShape::Suffix => hay.ends_with(self.bytes),
            SiftLikeShape::Equal | SiftLikeShape::Other => hay == self.bytes,
        }
    }

    pub fn dict(&self, offs: &[u32], bytes: &[u8], matches: &mut [u64], mut maybe: Option<&mut [u64]>) -> u32 {
        matches.fill(0);
        if let Some(mb) = maybe.as_deref_mut() {
            mb.fill(0);
        }
        let count = offs.len().saturating_sub(1);
        if count == 0 {
            return 0;
        }
        if self.raw.is_empty() {
            for i in 0..count {
                if let Some(slot) = matches.get_mut(i >> 6) {
                    *slot |= 1u64 << (i & 63);
                }
            }
            return count as u32;
        }
        if self.raw.len() != self.bytes.len() {
            return 0;
        }
        like_dict_slice(
            &self.raw,
            self.bytes,
            offs,
            bytes,
            matches,
            maybe,
            |h| self.find(h).map_or(-1, |p| p as i64),
            like_has_high,
        )
    }
}
/// C-ABI mirror of `SiftLikeSimdOps` in `src/col/like/simd.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLikeSimdOps {
    pub find: unsafe extern "C" fn(nd: *const CSiftLikeNeedle, hay: *const u8, hlen: usize) -> i64,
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
    Search(CSiftLikeNeedle, &'a [u8], &'a [u8]),
}
#[inline(always)]
pub(crate) unsafe fn like_find_preflight<'a>(nd: Option<&'a CSiftLikeNeedle>, hay: &'a [u8]) -> FindPreflight<'a> {
    let Some(n) = nd else { return FindPreflight::Done(-1) };
    if n.is_empty() {
        return FindPreflight::Done(0);
    }
    if hay.len() < n.len() || n.bytes.is_null() {
        return FindPreflight::Done(-1);
    }
    FindPreflight::Search(*n, unsafe { n.view() }.as_bytes(), hay)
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
pub unsafe extern "C" fn sift_like_needle_borrow(nd: *mut CSiftLikeNeedle, folded: *const u8, len: u32, fold: bool) {
    unsafe {
        if !nd.is_null() {
            ptr::write(nd, *SiftLikeNeedle::from_raw(folded, len, fold).as_abi());
        }
    }
}
pub fn sift_like_find_twoway(nd: &SiftLikeNeedle<'_>, hay: &[u8]) -> Option<usize> {
    like_find_twoway_slice(nd.as_bytes(), nd.raw.fold, hay)
}
pub(crate) fn like_find_scalar_slice(n: &CSiftLikeNeedle, needle: &[u8], h: &[u8]) -> i64 {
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
pub unsafe extern "C" fn sift_like_find_scalar(nd: *const CSiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
    match unsafe { like_find_preflight(nd.as_ref(), opt_slice(hay, hlen)) } {
        FindPreflight::Done(r) => r,
        FindPreflight::Search(n, needle, hay_s) => like_find_scalar_slice(&n, needle, hay_s),
    }
}
pub(crate) unsafe extern "C" fn like_has_high_scalar(p: *const u8, len: usize) -> bool {
    has_high_byte(unsafe { opt_slice(p, len) })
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
fn fold_tail_copy(src: &[u8], dst: &mut [MaybeUninit<u8>], mut hi: bool) -> bool {
    for (&s, d) in src.iter().zip(dst) {
        d.write(fold_byte(s, &mut hi));
    }
    hi
}
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
pub(crate) fn fold_ascii_chunked<const N: usize, S>(
    dst: FoldBuffer<'_>,
    mut state: S,
    mut block: impl FnMut(&mut S, &[u8; N], &mut [u8; N]),
    finish: impl FnOnce(S) -> bool,
) -> bool {
    match dst {
        FoldBuffer::InPlace(buf) => {
            let (chunks, tail) = buf.as_chunks_mut::<N>();
            for b in chunks {
                let copy = *b;
                block(&mut state, &copy, b);
            }
            fold_tail_inplace(tail, finish(state))
        }
        FoldBuffer::Copy(src, dst) => {
            let (s_chunks, s_tail) = src.as_chunks::<N>();
            let (d_chunks, d_tail) = dst.as_chunks_mut::<N>();
            for (s, d) in s_chunks.iter().zip(d_chunks) {
                let mut out = [0; N];
                block(&mut state, s, &mut out);
                d.write_copy_of_slice(&out);
            }
            fold_tail_copy(s_tail, d_tail, finish(state))
        }
    }
}
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
pub(crate) fn has_high_chunked<const N: usize>(bytes: &[u8], mut hit: impl FnMut(&[u8; N]) -> bool) -> bool {
    let (blocks, rest) = bytes.as_chunks::<N>();
    blocks.iter().any(&mut hit) || rest.iter().any(|&b| (b & 0x80) != 0)
}
pub(crate) enum FoldBuffer<'a> {
    InPlace(&'a mut [u8]),
    Copy(&'a [u8], &'a mut [MaybeUninit<u8>]),
}

macro_rules! fold_buffer {
    ($src:ident, $dst:ident, $len:ident) => {{
        if $len == 0 || $src.is_null() || $dst.is_null() {
            return false;
        }
        if $src == $dst.cast_const() {
            $crate::shred::FoldBuffer::InPlace(sift_pg_base::guard::opt_slice_mut($dst, $len))
        } else {
            $crate::shred::FoldBuffer::Copy(
                sift_pg_base::guard::opt_slice($src, $len),
                sift_pg_base::guard::opt_slice_mut($dst.cast(), $len),
            )
        }
    }};
}
#[cfg(all(not(feature = "simd-none"), any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(crate) use fold_buffer;
pub(crate) unsafe extern "C" fn like_fold_ascii_scalar(src: *const u8, dst: *mut u8, len: usize) -> bool {
    match unsafe { fold_buffer!(src, dst, len) } {
        FoldBuffer::InPlace(buf) => fold_tail_inplace(buf, false),
        FoldBuffer::Copy(src, dst) => fold_tail_copy(src, dst, false),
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
#[inline]
pub fn like_has_high(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    unsafe { (like_active_ops().has_high)(bytes.as_ptr(), bytes.len()) }
}
#[inline]
pub fn like_fold_ascii_inplace(bytes: &mut [u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    unsafe { (like_active_ops().fold_ascii)(bytes.as_ptr(), bytes.as_mut_ptr(), bytes.len()) }
}
pub unsafe extern "C" fn sift_like_find(nd: *const CSiftLikeNeedle, hay: *const u8, hlen: usize) -> i64 {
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
fn like_dict_slice(
    needle_meta: &CSiftLikeNeedle,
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
    nd: *const CSiftLikeNeedle,
    n: u32,
    off: *const u32,
    bytes: *const u8,
    match_bits: *mut u64,
    maybe_bits: *mut u64,
) -> u32 {
    if nd.is_null() || match_bits.is_null() {
        return 0;
    }
    let (count, nw) = (n as usize, (n as usize).div_ceil(64));
    unsafe {
        let matches = opt_slice_mut(match_bits, nw);
        let maybe = (!maybe_bits.is_null()).then(|| opt_slice_mut(maybe_bits, nw));
        let needle_meta = &*nd;
        if count == 0 || (!needle_meta.is_empty() && (off.is_null() || bytes.is_null())) {
            matches.fill(0);
            if let Some(mb) = maybe {
                mb.fill(0);
            }
            return 0;
        }
        if needle_meta.is_empty() {
            matches.fill(0);
            if let Some(mb) = maybe {
                mb.fill(0);
            }
            for i in 0..count {
                matches[i >> 6] |= 1u64 << (i & 63);
            }
            return n;
        }
        let offs = opt_slice(off, count + 1);
        needle_meta.view().dict(offs, opt_slice(bytes, offs[count] as usize), matches, maybe)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_like_parse(pat: *const u8, len: u32, lit: *mut u8, litlen: *mut u32) -> SiftLikeShape {
    unsafe {
        let (shape, best) = parse_like_shape(opt_slice(pat, len as usize), Some(b'\\'));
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
