//! Live C-ABI FFI exports replacing:
//! - `src/col/f2/preagg/distinct.c`
//! - `src/col/f2/preagg/distinct_read.c` (`sift_preagg_dist_values` throws via C trampoline)

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_f2_preagg::wire::{
    SIFT_PAG_DIST_LIST_MAX, SIFT_PAG_DIST_PACKED_MAX, SIFT_PDIST_C_ALL_ONE, SIFT_PDIST_C_FIXED,
    SIFT_PDIST_DICT_BM, SIFT_PDIST_I64_COUNTED, SIFT_PDIST_I64_DELTA, SIFT_PDIST_I64_DELTA_C,
    SIFT_PDIST_I64_FIXED, SIFT_PDIST_I64_LIST, SIFT_PDIST_INLINE_I64, SIFT_PDIST_INLINE_U32,
    SIFT_PDIST_MODE_MASK, SIFT_PDIST_U32_LIST, Span, unzigzag,
};

use crate::f2_derived_compact_ffi::preagg_types::SiftPreaggDistRef;
use crate::f2_derived_compact_ffi::{SiftPartBuf, SiftSpan, host_alloc_bytes, host_free_ptr};

pub const SIFT_PDIST_MULT_SAT: u32 = u32::MAX;

/// C-ABI mirror of `SiftDictEnc` in `src/col/granule/granule.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDictEnc {
    pub n: u32,
    pub p: *mut *const c_char,
    pub len: *mut u32,
    pub row_codes: *mut u32,
    pub nrows: core::ffi::c_int,
}

const _: () = assert!(size_of::<SiftDictEnc>() == 40);

/// C-ABI mirror of `SiftPreaggDistinct` in `src/col/f2/preagg/distinct.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggDistinct {
    pub n: u16,
    pub cap: u16,
    pub packed: bool,
    pub over: bool,
    pub bm_bytes: u16,
    pub vals: *mut i64,
    pub bm: *mut u8,
}

/// C-ABI mirror of `SiftPreaggSetWriter` in `src/col/f2/preagg/distinct.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggSetWriter {
    pub dist: *mut SiftPartBuf,
    pub r: SiftPreaggDistRef,
    pub n: u32,
    pub i: u32,
    pub delta_bytes: u32,
    pub mult_bytes: u32,
    pub first: i64,
    pub last: i64,
    pub first_mult: u32,
    pub mbits: u8,
    pub pass: u8,
    pub all_one: bool,
    pub saturated: bool,
    pub fixed: bool,
}

impl SiftPreaggSetWriter {
    pub(super) fn zeroed() -> Self {
        Self {
            dist: ptr::null_mut(),
            r: SiftPreaggDistRef::default(),
            n: 0,
            i: 0,
            delta_bytes: 0,
            mult_bytes: 0,
            first: 0,
            last: 0,
            first_mult: 0,
            mbits: 0,
            pass: 0,
            all_one: true,
            saturated: false,
            fixed: false,
        }
    }
}

/// C-ABI mirror of `SiftPreaggDistIter` in `src/col/f2/preagg/distinct.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPreaggDistIter {
    pub span: SiftSpan,
    pub counts: *const u8,
    pub n: u32,
    pub i: u32,
    pub last: i64,
    pub mode: u8,
    pub one: u8,
    pub fixed: bool,
    pub bad: bool,
}

#[inline]
pub(crate) const fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

#[inline]
pub(crate) const fn mult_add(a: u32, b: u32) -> u32 {
    if a >= SIFT_PDIST_MULT_SAT - b {
        SIFT_PDIST_MULT_SAT
    } else {
        a + b
    }
}

#[inline]
pub(crate) unsafe fn dist_mult_ptr(a: &SiftPreaggDistinct) -> *mut u32 {
    // SAFETY: `a.vals` holds `cap` i64s followed by `cap` u32s.
    unsafe { a.vals.add(usize::from(a.cap)).cast::<u32>() }
}

#[inline]
pub(crate) unsafe fn dist_slots_ptr(a: &SiftPreaggDistinct) -> *mut u16 {
    // SAFETY: `dist_mult_ptr(a)` is followed by `2 * cap` u16 slots when `a.packed`.
    unsafe { dist_mult_ptr(a).add(usize::from(a.cap)).cast::<u16>() }
}

pub(crate) unsafe fn dist_probe(a: &SiftPreaggDistinct, v: i64) -> usize {
    let mask = 2 * usize::from(a.cap) - 1;
    // SAFETY: `a.packed` is true and `a.cap` is a power of two.
    let slots = unsafe { dist_slots_ptr(a) };
    let mut at = (fmix64(v as u64) as usize) & mask;
    loop {
        // SAFETY: `at <= mask < 2 * cap`.
        let s = unsafe { *slots.add(at) };
        if s == 0 {
            return at;
        }
        // SAFETY: `s - 1 < a.n <= a.cap`.
        if unsafe { *a.vals.add(usize::from(s - 1)) } == v {
            return at;
        }
        at = (at + 1) & mask;
    }
}

pub(crate) unsafe fn dist_grow(a: &mut SiftPreaggDistinct) {
    let cap: u16 = if a.cap == 0 { 4 } else { a.cap * 2 };
    let extra = if a.packed { 2 * size_of::<u16>() } else { 0 };
    let bytes = usize::from(cap) * (size_of::<i64>() + size_of::<u32>() + extra);
    // SAFETY: active host memory context.
    let vals = unsafe { host_alloc_bytes(bytes, false) }.cast::<i64>();
    if a.n > 0 && !a.vals.is_null() {
        let n = usize::from(a.n);
        // SAFETY: copying existing `n` values and `n` multiplicities into larger buffer.
        unsafe {
            ptr::copy_nonoverlapping(a.vals, vals, n);
            let old_mult = dist_mult_ptr(a);
            let new_mult = vals.add(usize::from(cap)).cast::<u32>();
            ptr::copy_nonoverlapping(old_mult, new_mult, n);
            host_free_ptr(a.vals.cast::<c_void>());
        }
    }
    a.vals = vals;
    a.cap = cap;
    if a.packed {
        // SAFETY: `slots` has `2 * cap` u16 entries.
        let slots = unsafe { dist_slots_ptr(a) };
        // SAFETY: zeroing freshly allocated slot array.
        unsafe { ptr::write_bytes(slots, 0, 2 * usize::from(cap)) };
        for i in 0..a.n {
            // SAFETY: `i < a.n <= a.cap`.
            let v = unsafe { *a.vals.add(usize::from(i)) };
            // SAFETY: probing into zeroed slot table.
            let at = unsafe { dist_probe(a, v) };
            // SAFETY: `at < 2 * cap`.
            unsafe { *slots.add(at) = i + 1 };
        }
    }
}

/// Initializes a streaming iterator over a persisted integer distinct set.
///
/// # Safety
/// `it` and `ref_ptr` must be valid; `bytes` must cover `ref_ptr.len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_iter_init(
    it: *mut SiftPreaggDistIter,
    ref_ptr: *const SiftPreaggDistRef,
    bytes: *const u8,
) -> bool {
    if it.is_null() || ref_ptr.is_null() {
        return false;
    }
    // SAFETY: `ref_ptr` is valid per caller contract.
    let r = unsafe { *ref_ptr };
    let mode = r.mode & SIFT_PDIST_MODE_MASK;
    // SAFETY: `it` is writable per caller contract.
    let out = unsafe { &mut *it };
    *out = SiftPreaggDistIter {
        span: SiftSpan {
            ptr: bytes,
            len: usize::from(r.len),
        },
        counts: ptr::null(),
        n: 0,
        i: 0,
        last: 0,
        mode,
        one: 0,
        fixed: false,
        bad: false,
    };
    if mode == SIFT_PDIST_INLINE_I64 {
        out.n = 1;
        out.last = i64::from(r.off as i32);
        out.one = r.count;
        out.span.len = 0;
        return r.len == 0 && r.count != 0 && r.count <= 3;
    }
    if mode == SIFT_PDIST_I64_LIST {
        let cnt = u32::from(r.count);
        out.n = cnt;
        out.fixed = true;
        let val_bytes = (cnt as usize) * size_of::<i64>();
        let mult_bytes = (cnt as usize).div_ceil(4);
        if cnt == 0
            || (cnt as usize) > SIFT_PAG_DIST_LIST_MAX
            || val_bytes + mult_bytes > usize::from(r.len)
            || bytes.is_null()
        {
            return false;
        }
        // SAFETY: `val_bytes <= r.len` within `bytes`.
        out.counts = unsafe { bytes.add(val_bytes) };
        out.span.len = val_bytes;
        return true;
    }
    if bytes.is_null() && r.len > 0 {
        return false;
    }
    let slice_b = if r.len == 0 {
        &[]
    } else {
        // SAFETY: `bytes` holds `r.len` readable bytes.
        unsafe { slice::from_raw_parts(bytes, usize::from(r.len)) }
    };
    let mut sp = Span::new(slice_b);
    if mode == SIFT_PDIST_I64_DELTA_C || mode == SIFT_PDIST_I64_COUNTED {
        let Some(hdr) = sp.read_u8() else {
            return false;
        };
        out.fixed = (hdr & SIFT_PDIST_C_FIXED) != 0;
        out.n = u32::from(hdr >> 2);
        if out.n == 0 {
            let Some(n32) = sp.read_varint32() else {
                return false;
            };
            out.n = n32;
        }
        if out.n == 0
            || (out.n as usize) > SIFT_PAG_DIST_PACKED_MAX
            || (r.count != 0 && out.n <= 255 && out.n != u32::from(r.count))
        {
            return false;
        }
        out.one = u8::from((hdr & SIFT_PDIST_C_ALL_ONE) != 0);
        let consumed = slice_b.len() - sp.remaining();
        // SAFETY: `consumed <= slice_b.len()`.
        out.span.ptr = unsafe { bytes.add(consumed) };
        out.span.len = sp.remaining();
        if mode == SIFT_PDIST_I64_COUNTED {
            return out.one == 0;
        }
    } else {
        out.fixed = mode == SIFT_PDIST_I64_FIXED;
        let Some(raw_n) = sp.take(2) else {
            return false;
        };
        let n16 = u16::from_le_bytes([raw_n[0], raw_n[1]]);
        out.n = u32::from(n16);
        let consumed = slice_b.len() - sp.remaining();
        // SAFETY: `consumed <= slice_b.len()`.
        out.span.ptr = unsafe { bytes.add(consumed) };
        out.span.len = sp.remaining();
        if (out.n as usize) <= SIFT_PAG_DIST_LIST_MAX
            || (out.n as usize) > SIFT_PAG_DIST_PACKED_MAX
            || out.span.len < size_of::<i64>() + (out.n as usize).div_ceil(4)
        {
            return false;
        }
    }
    if out.one == 0 {
        let nmult = (out.n as usize).div_ceil(4);
        if out.span.len < nmult {
            return false;
        }
        out.span.len -= nmult;
        // SAFETY: `out.span.len` lies within original `bytes` buffer.
        out.counts = unsafe { out.span.ptr.add(out.span.len) };
    }
    true
}

/// Yields the next `(value, mult)` from an initialized `SiftPreaggDistIter`.
///
/// # Safety
/// `it`, `value`, and `mult` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_iter_next(
    it: *mut SiftPreaggDistIter,
    value: *mut i64,
    mult: *mut u32,
) -> bool {
    if it.is_null() || value.is_null() || mult.is_null() {
        return false;
    }
    // SAFETY: `it` is valid and writable per caller contract.
    let s = unsafe { &mut *it };
    let i = s.i;
    if i == s.n {
        s.bad = s.span.len != 0;
        return false;
    }
    // SAFETY: caller guarantees `s.span.ptr` holds `s.span.len` readable elements when non-null.
    let slice_b = unsafe { crate::guard::opt_slice(s.span.ptr, s.span.len) };
    let mut sp = Span::new(slice_b);
    let v = if s.mode == SIFT_PDIST_INLINE_I64 {
        s.last
    } else if s.fixed || (i == 0 && s.mode == SIFT_PDIST_I64_DELTA) {
        let Some(raw) = sp.take(8) else {
            s.bad = true;
            return false;
        };
        i64::from_le_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ])
    } else {
        let Some(z) = sp.read_varint() else {
            s.bad = true;
            return false;
        };
        if i == 0 {
            unzigzag(z)
        } else {
            (s.last as u64).wrapping_add(z) as i64
        }
    };

    let m = if s.mode != SIFT_PDIST_I64_COUNTED {
        let code = if s.counts.is_null() {
            s.one
        } else {
            // SAFETY: `i < s.n` so `i >> 2` is within the 2-bit multiplicity tail.
            let byte = unsafe { *s.counts.add((i >> 2) as usize) };
            (byte >> ((i & 3) * 2)) & 3
        };
        if code == 3 {
            SIFT_PDIST_MULT_SAT
        } else {
            u32::from(code)
        }
    } else {
        let Some(exact) = sp.read_varint() else {
            s.bad = true;
            return false;
        };
        if exact == 0 || exact >= u64::from(SIFT_PDIST_MULT_SAT) {
            s.bad = true;
            return false;
        }
        exact as u32
    };

    let consumed = slice_b.len() - sp.remaining();
    if consumed > 0 {
        // SAFETY: `consumed <= s.span.len`.
        s.span.ptr = unsafe { s.span.ptr.add(consumed) };
        s.span.len = sp.remaining();
    }

    if (i != 0 && v <= s.last) || (m == 0 && s.mode != SIFT_PDIST_I64_LIST) {
        s.bad = true;
        return false;
    }
    s.last = v;
    s.i += 1;
    // SAFETY: `value` and `mult` are writable per caller contract.
    unsafe {
        *value = v;
        *mult = m;
    }
    true
}

impl SiftPreaggDistIter {
    pub(super) fn zeroed() -> Self {
        Self {
            span: SiftSpan {
                ptr: ptr::null(),
                len: 0,
            },
            counts: ptr::null(),
            n: 0,
            i: 0,
            last: 0,
            mode: 0,
            one: 0,
            fixed: false,
            bad: false,
        }
    }
}

/// Unpacks an integer distinct set into `values[..cap]` and optional `mult[..cap]`.
///
/// # Safety
/// `ref_ptr` must be valid; `bytes` covers `ref_ptr.len`; non-null `values`/`mult` hold `cap` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_distinct_unpack(
    ref_ptr: *const SiftPreaggDistRef,
    bytes: *const u8,
    values: *mut i64,
    mult: *mut u32,
    cap: u32,
) -> u32 {
    let mut it = SiftPreaggDistIter::zeroed();
    // SAFETY: `it`, `ref_ptr`, and `bytes` are valid.
    if !unsafe { sift_preagg_dist_iter_init(&mut it, ref_ptr, bytes) } {
        return u32::MAX;
    }
    let mut v = 0i64;
    let mut m = 0u32;
    // SAFETY: `it`, `v`, `m` are valid stack variables.
    while unsafe { sift_preagg_dist_iter_next(&mut it, &mut v, &mut m) } {
        if it.i <= cap {
            let idx = (it.i - 1) as usize;
            if !values.is_null() {
                // SAFETY: `idx < cap`.
                unsafe { *values.add(idx) = v };
            }
            if !mult.is_null() {
                // SAFETY: `idx < cap`.
                unsafe { *mult.add(idx) = m };
            }
        }
    }
    if it.bad { u32::MAX } else { it.n.min(cap + 1) }
}

/// Decodes any persisted distinct set (dictionary or integer) into `out[..cap]`, returning
/// `u32::MAX` on malformed bytes or `cap + 1` if more than `cap` values exist.
///
/// # Safety
/// `ref_ptr` must be valid; `bytes` covers `ref_ptr.len`; `out` holds `cap` writable `i64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_dist_decode(
    ref_ptr: *const SiftPreaggDistRef,
    bytes: *const u8,
    out: *mut i64,
    cap: u32,
) -> u32 {
    if ref_ptr.is_null() {
        return u32::MAX;
    }
    // SAFETY: `ref_ptr` is valid.
    let r = unsafe { *ref_ptr };
    let mode = r.mode & SIFT_PDIST_MODE_MASK;
    let bslice = if r.len == 0 || bytes.is_null() {
        &[]
    } else {
        // SAFETY: caller guarantees `bytes` holds `r.len` readable bytes.
        unsafe { slice::from_raw_parts(bytes, usize::from(r.len)) }
    };
    let mut n = 0u32;
    match mode {
        SIFT_PDIST_U32_LIST => {
            for chunk in bslice.chunks_exact(4) {
                let v = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                if n == cap {
                    return cap + 1;
                }
                // SAFETY: `n < cap`.
                unsafe { *out.add(n as usize) = i64::from(v) };
                n += 1;
            }
            n
        }
        SIFT_PDIST_I64_LIST => {
            let count = usize::from(r.count);
            let mb = count.div_ceil(4);
            if count > SIFT_PAG_DIST_LIST_MAX || count * 8 + mb > bslice.len() {
                return u32::MAX;
            }
            for i in 0..count {
                let m = (bslice[count * 8 + (i >> 2)] >> ((i & 3) * 2)) & 3;
                if m == 0 {
                    continue;
                }
                if n == cap {
                    return cap + 1;
                }
                let off = i * 8;
                let v = i64::from_le_bytes([
                    bslice[off],
                    bslice[off + 1],
                    bslice[off + 2],
                    bslice[off + 3],
                    bslice[off + 4],
                    bslice[off + 5],
                    bslice[off + 6],
                    bslice[off + 7],
                ]);
                // SAFETY: `n < cap`.
                unsafe { *out.add(n as usize) = v };
                n += 1;
            }
            n
        }
        SIFT_PDIST_INLINE_I64 => {
            if cap == 0 {
                return 1;
            }
            // SAFETY: `cap >= 1`.
            unsafe { *out = i64::from(r.off as i32) };
            1
        }
        SIFT_PDIST_INLINE_U32 => {
            if cap == 0 {
                return 1;
            }
            // SAFETY: `cap >= 1`.
            unsafe { *out = i64::from(r.off) };
            1
        }
        SIFT_PDIST_I64_DELTA
        | SIFT_PDIST_I64_FIXED
        | SIFT_PDIST_I64_DELTA_C
        | SIFT_PDIST_I64_COUNTED => {
            // SAFETY: delegates to `sift_preagg_distinct_unpack`.
            unsafe { sift_preagg_distinct_unpack(ref_ptr, bytes, out, ptr::null_mut(), cap) }
        }
        SIFT_PDIST_DICT_BM => {
            for (i, &byte) in bslice.iter().enumerate() {
                let mut bits = u32::from(byte);
                while bits != 0 {
                    if n == cap {
                        return cap + 1;
                    }
                    let tz = bits.trailing_zeros();
                    // SAFETY: `n < cap`.
                    unsafe { *out.add(n as usize) = (i as i64) * 8 + i64::from(tz) };
                    n += 1;
                    bits &= bits - 1;
                }
            }
            n
        }
        _ => 0,
    }
}
