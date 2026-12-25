//! Shared C-ABI structs, SIMD dispatch binding, and `SIFT_TESTING` counters for
//! compressed filter kernels (`src/col/granule/cfilt/kern.h`, `src/col/cfilt_stats.h`).

#[cfg(feature = "testing")]
use core::cell::Cell;
use core::slice;
#[cfg(feature = "testing")]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering;
#[cfg(feature = "testing")]
use std::sync::Mutex;

use sift_granule::cfilt::{CfKind, CfResult, CfTest};

pub(crate) const BLOCK: u32 = 64;
pub(crate) const SET_BITMAP_BITS: u64 = 1u64 << 18;
#[cfg(feature = "testing")]
pub const SIFT_CFSTAT_COUNT: usize = 9;
#[cfg(feature = "testing")]
pub const SIFT_CFSTAT_PACKED_PASSES: u32 = 0;

/// C-ABI mirror of `SiftCfResult` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftCfResult {
    False = 0,
    True = 1,
    Bits = 2,
    Unsupported = 3,
}

impl From<CfResult> for SiftCfResult {
    #[inline]
    fn from(r: CfResult) -> Self {
        match r {
            CfResult::False => Self::False,
            CfResult::True => Self::True,
            CfResult::Bits => Self::Bits,
            CfResult::Unsupported => Self::Unsupported,
        }
    }
}

/// C-ABI mirror of `SiftCfKind` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SiftCfKind {
    None = 0,
    All = 1,
    Range = 2,
    NRange = 3,
    Set = 4,
    NSet = 5,
    Member = 6,
}

/// C-ABI mirror of `SiftCfTest` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfTest {
    pub kind: SiftCfKind,
    pub lo: i64,
    pub hi: i64,
    pub set: *const i64,
    pub nset: u32,
    pub member: *const u64,
    pub nmember: u32,
}

/// C-ABI mirror of `SiftCfBounds` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCfBounds {
    pub known: bool,
    pub vmin: i64,
    pub vmax: i64,
}

/// C-ABI mirror of `SiftCfFor` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfFor {
    pub base: i64,
    pub bits: u8,
    pub n: u32,
    pub packed: *const u8,
    pub range: SiftCfBounds,
    pub live: *const u64,
}

/// C-ABI mirror of `SiftCfRle` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfRle {
    pub nruns: u32,
    pub n: u32,
    pub vals: *const i64,
    pub lens: *const u32,
}

/// C-ABI mirror of `SiftCfDict` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfDict {
    pub dict_n: u32,
    pub bits: u8,
    pub n: u32,
    pub packed: *const u8,
    pub match_bits: *const u64,
    pub live: *const u64,
}

pub use crate::flip3_f2_storage::cfilt_simd_ffi::SiftCfSimdOps;
use crate::flip3_f2_storage::cfilt_simd_ffi::sift_cf_simd;

#[inline]
pub(crate) unsafe fn active_cf_simd() -> &'static SiftCfSimdOps {
    // SAFETY: `sift_cf_simd` is initialized by `col/granule/cfilt/simd.c` (or test stub)
    // to a valid `'static` `SiftCfSimdOps` table.
    unsafe { &*sift_cf_simd.load(Ordering::Relaxed) }
}

// ============================================================================
// Testing counters (`SIFT_TESTING`)
// ============================================================================

#[cfg(feature = "testing")]
type SiftCfiltStatHook = unsafe extern "C" fn(id: u32, delta: u64);

#[cfg(feature = "testing")]
static CFILT_LOCAL_STATS: [AtomicU64; SIFT_CFSTAT_COUNT] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

#[cfg(feature = "testing")]
static CFILT_STAT_HOOK: Mutex<Option<SiftCfiltStatHook>> = Mutex::new(None);

#[cfg(feature = "testing")]
thread_local! {
    static CFILT_FRAMED_DEPTH: Cell<i32> = const { Cell::new(0) };
    static CFILT_FRAMED_PACKED: Cell<bool> = const { Cell::new(false) };
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_cfilt_stat_set_hook(hook: Option<SiftCfiltStatHook>) {
    *CFILT_STAT_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = hook;
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_cfilt_stat_framed_begin() {
    CFILT_FRAMED_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur + 1);
        if cur == 0 {
            CFILT_FRAMED_PACKED.with(|p| p.set(false));
        }
    });
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_cfilt_stat_framed_end() {
    let fire = CFILT_FRAMED_DEPTH.with(|d| {
        let next = d.get() - 1;
        d.set(next);
        if next == 0 {
            CFILT_FRAMED_PACKED.with(|p| p.replace(false))
        } else {
            false
        }
    });
    if fire {
        sift_cfilt_stat_add(SIFT_CFSTAT_PACKED_PASSES, 1);
    }
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub extern "C" fn sift_cfilt_stat_add(id: u32, delta: u64) {
    if delta == 0 || (id as usize) >= SIFT_CFSTAT_COUNT {
        return;
    }
    if id == SIFT_CFSTAT_PACKED_PASSES && CFILT_FRAMED_DEPTH.with(Cell::get) > 0 {
        CFILT_FRAMED_PACKED.with(|p| p.set(true));
        return;
    }
    let hook = *CFILT_STAT_HOOK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(hook) = hook {
        // SAFETY: hook is a C stat callback that never longjmps; lock already dropped.
        unsafe { hook(id, delta) };
    } else {
        CFILT_LOCAL_STATS[id as usize].fetch_add(delta, Ordering::Relaxed);
    }
}

/// # Safety
/// `out` must point to at least `SIFT_CFSTAT_COUNT` writable `u64`s.
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cfilt_stat_read_local(out: *mut u64, reset: bool) {
    if out.is_null() {
        return;
    }
    // SAFETY: caller guarantees `out` holds `SIFT_CFSTAT_COUNT` writable u64s.
    let dst = unsafe { slice::from_raw_parts_mut(out, SIFT_CFSTAT_COUNT) };
    for (slot, stat) in dst.iter_mut().zip(CFILT_LOCAL_STATS.iter()) {
        *slot = if reset {
            stat.swap(0, Ordering::Relaxed)
        } else {
            stat.load(Ordering::Relaxed)
        };
    }
}

#[inline]
pub(crate) fn cfstat_add(_id: u32, _delta: u64) {
    #[cfg(feature = "testing")]
    sift_cfilt_stat_add(_id, _delta);
}

// ============================================================================
// Shared pure bit/test helpers
// ============================================================================

#[inline]
pub(crate) const fn words_of(n: u32) -> usize {
    (n as usize).div_ceil(64)
}

#[inline]
pub(crate) const fn width_mask(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    }
}

#[inline]
pub(crate) const fn is_range(t: &SiftCfTest) -> bool {
    matches!(t.kind, SiftCfKind::Range | SiftCfKind::NRange)
}

#[inline]
pub(crate) fn test_to_rust<'a>(t: &'a SiftCfTest) -> CfTest<'a> {
    let kind = match t.kind {
        SiftCfKind::None => CfKind::None,
        SiftCfKind::All => CfKind::All,
        SiftCfKind::Range => CfKind::Range,
        SiftCfKind::NRange => CfKind::NotRange,
        SiftCfKind::Set => CfKind::Set,
        SiftCfKind::NSet => CfKind::NotSet,
        SiftCfKind::Member => CfKind::Member,
    };
    let set = if t.nset == 0 || t.set.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `t.set` holds `t.nset` readable `i64`s.
        unsafe { slice::from_raw_parts(t.set, t.nset as usize) }
    };
    let member_words = (t.nmember as usize).div_ceil(64);
    let member = if member_words == 0 || t.member.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `t.member` holds `ceil(t.nmember / 64)` readable `u64`s.
        unsafe { slice::from_raw_parts(t.member, member_words) }
    };
    CfTest {
        kind,
        lo: t.lo,
        hi: t.hi,
        set,
        member,
        nmember: t.nmember,
    }
}

#[inline]
pub(crate) fn bounds_verdict(t: &SiftCfTest, b: &SiftCfBounds) -> SiftCfResult {
    if t.kind == SiftCfKind::None {
        return SiftCfResult::False;
    }
    if t.kind == SiftCfKind::All {
        return SiftCfResult::True;
    }
    if !b.known || t.kind == SiftCfKind::Member {
        return SiftCfResult::Bits;
    }
    let (may_in, all_in) = if is_range(t) {
        (
            t.lo <= t.hi && t.hi >= b.vmin && t.lo <= b.vmax,
            t.lo <= t.hi && t.lo <= b.vmin && t.hi >= b.vmax,
        )
    } else {
        let set = if t.nset == 0 || t.set.is_null() {
            &[][..]
        } else {
            // SAFETY: caller guarantees `t.set` holds `t.nset` sorted `i64`s.
            unsafe { slice::from_raw_parts(t.set, t.nset as usize) }
        };
        let idx = set.partition_point(|&v| v < b.vmin);
        let may = idx < set.len() && set[idx] <= b.vmax;
        (may, b.vmin == b.vmax && may)
    };
    if matches!(t.kind, SiftCfKind::Range | SiftCfKind::Set) {
        if !may_in {
            SiftCfResult::False
        } else if all_in {
            SiftCfResult::True
        } else {
            SiftCfResult::Bits
        }
    } else if !may_in {
        SiftCfResult::True
    } else if all_in {
        SiftCfResult::False
    } else {
        SiftCfResult::Bits
    }
}

#[inline]
pub(crate) fn finish_live(out: &mut [u64], live: Option<&[u64]>, n: u32) -> SiftCfResult {
    if n == 0 {
        return SiftCfResult::False;
    }
    let nw = words_of(n);
    let rem = n & 63;
    let tail_mask = if rem != 0 {
        (1u64 << rem) - 1
    } else {
        u64::MAX
    };
    if rem != 0 {
        out[nw - 1] &= tail_mask;
    }
    let mut cnt = 0u32;
    let mut lcnt = 0u32;
    for w in 0..nw {
        if let Some(lv) = live {
            let lw = if w + 1 == nw {
                lv[w] & tail_mask
            } else {
                lv[w]
            };
            out[w] &= lw;
            lcnt += lw.count_ones();
        }
        cnt += out[w].count_ones();
    }
    let total = if live.is_some() { lcnt } else { n };
    if cnt == 0 {
        SiftCfResult::False
    } else if cnt == total {
        SiftCfResult::True
    } else {
        SiftCfResult::Bits
    }
}

#[inline]
pub(crate) fn invert_bits(out: &mut [u64], n: u32) {
    for w in out.iter_mut().take(words_of(n)) {
        *w = !*w;
    }
}

#[inline]
pub(crate) fn offset_window(
    t: &SiftCfTest,
    base: i64,
    maxoff: u64,
) -> Result<(u64, u64), SiftCfResult> {
    let mut lo = i128::from(t.lo) - i128::from(base);
    let mut hi = i128::from(t.hi) - i128::from(base);
    let is_in = t.kind == SiftCfKind::Range;
    if lo < 0 {
        lo = 0;
    }
    if hi > i128::from(maxoff) {
        hi = i128::from(maxoff);
    }
    if t.lo > t.hi || lo > hi {
        return Err(if is_in {
            SiftCfResult::False
        } else {
            SiftCfResult::True
        });
    }
    if lo == 0 && hi == i128::from(maxoff) {
        return Err(if is_in {
            SiftCfResult::True
        } else {
            SiftCfResult::False
        });
    }
    Ok((lo as u64, (hi - lo) as u64))
}

pub(crate) fn set_bitmap(
    t: &SiftCfTest,
    base: i64,
    maxoff: u64,
    range: &SiftCfBounds,
) -> Option<(Vec<u64>, u64)> {
    if t.kind != SiftCfKind::Set && t.kind != SiftCfKind::NSet {
        return None;
    }
    let span = (range.vmax as u64).wrapping_sub(base as u64);
    let top = if range.known && span < maxoff {
        span
    } else {
        maxoff
    };
    if top >= SET_BITMAP_BITS {
        return None;
    }
    let words = (top / 64 + 1) as usize;
    let mut bm = vec![0u64; words];
    let set = if t.nset == 0 || t.set.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `t.set` holds `t.nset` readable `i64`s.
        unsafe { slice::from_raw_parts(t.set, t.nset as usize) }
    };
    for &v in set {
        let off = (v as u64).wrapping_sub(base as u64);
        if off <= top {
            bm[(off >> 6) as usize] |= 1u64 << (off & 63);
        }
    }
    Some((bm, top))
}

#[inline]
pub(crate) fn bitmap_has(bm: &[u64], lim: u64, o: u64) -> bool {
    o <= lim && ((bm[(o >> 6) as usize] >> (o & 63)) & 1) != 0
}

pub(crate) fn collect_set_offsets(
    t: &SiftCfTest,
    base: i64,
    bits: u32,
    vals: &mut [u32; 16],
) -> u32 {
    let wmask = width_mask(bits);
    let set = if t.nset == 0 || t.set.is_null() {
        &[][..]
    } else {
        // SAFETY: caller guarantees `t.set` holds `t.nset` readable `i64`s.
        unsafe { slice::from_raw_parts(t.set, t.nset as usize) }
    };
    let mut nvals = 0u32;
    for &v in set {
        let off = (v as u64).wrapping_sub(base as u64);
        if off <= wmask && (nvals as usize) < vals.len() {
            vals[nvals as usize] = off as u32;
            nvals += 1;
        }
    }
    nvals
}

pub(crate) fn match_summary(match_bits: &[u64], dict_n: u32) -> (u32, u32, u32) {
    let mut k = 0u32;
    let mut first = dict_n;
    let mut last = 0u32;
    let nw = words_of(dict_n);
    for (w, &raw_word) in match_bits.iter().enumerate().take(nw) {
        let mut word = raw_word;
        if w + 1 == nw && (dict_n & 63) != 0 {
            word &= (1u64 << (dict_n & 63)) - 1;
        }
        if word == 0 {
            continue;
        }
        if k == 0 {
            first = ((w as u32) << 6) + word.trailing_zeros();
        }
        last = ((w as u32) << 6) + (63 - word.leading_zeros());
        k += word.count_ones();
    }
    (k, first, last)
}

#[inline]
pub(crate) fn preflight_bits_n(bits: u32, max_bits: u32, n: u32) -> Option<SiftCfResult> {
    if bits > max_bits {
        Some(SiftCfResult::Unsupported)
    } else if n == 0 {
        Some(SiftCfResult::False)
    } else {
        None
    }
}

pub(crate) unsafe fn prepare_out_and_live<'a>(
    out: *mut u64,
    live: *const u64,
    n: u32,
) -> (&'a mut [u64], Option<&'a [u64]>) {
    cfstat_add(0, 1);
    let nw = words_of(n);
    // SAFETY: caller guarantees `out` holds `nw` writable `u64`s.
    let out_slice = unsafe { slice::from_raw_parts_mut(out, nw) };
    out_slice.fill(0);
    let live_slice = if live.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `live` holds `nw` readable `u64`s.
        Some(unsafe { slice::from_raw_parts(live, nw) })
    };
    (out_slice, live_slice)
}

pub(crate) enum DictPreflight<'a> {
    Done(SiftCfResult),
    Scan {
        match_slice: &'a [u64],
        k: u32,
        first: u32,
        last: u32,
    },
}

pub(crate) unsafe fn dict_preflight<'a>(
    dict_n: u32,
    bits: u32,
    n: u32,
    match_bits: *const u64,
    allow_zero_bits: bool,
) -> DictPreflight<'a> {
    let min_bits = u32::from(!allow_zero_bits);
    if bits < min_bits
        || bits > 32
        || (dict_n == 0 && (n > 0 || !allow_zero_bits))
        || (bits < 32 && u64::from(dict_n) > (1u64 << bits))
    {
        return DictPreflight::Done(SiftCfResult::Unsupported);
    }
    if n == 0 {
        return DictPreflight::Done(SiftCfResult::False);
    }
    if match_bits.is_null() {
        return DictPreflight::Done(SiftCfResult::Unsupported);
    }
    // SAFETY: caller guarantees `match_bits` holds `ceil(dict_n / 64)` readable `u64`s.
    let match_slice = unsafe { slice::from_raw_parts(match_bits, words_of(dict_n)) };
    let (k, first, last) = match_summary(match_slice, dict_n);
    if k == 0 {
        return DictPreflight::Done(SiftCfResult::False);
    }
    if k == dict_n && bits < 32 && u64::from(dict_n) >= (1u64 << bits) {
        return DictPreflight::Done(SiftCfResult::True);
    }
    DictPreflight::Scan {
        match_slice,
        k,
        first,
        last,
    }
}
