//! Thin C-ABI shim for portable partition key bounds and ranges
//! (`sift_col_am::range` and `sift_f1_store::bound`).

use core::ffi::{c_int, c_uint, c_void};

pub use sift_col_am::range::{
    SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_BOUND_PAYLOAD, SIFT_BOUND_TID_MAX, SIFT_KEY_DESC,
    SIFT_KEY_NULLS_FIRST, SiftBound, SiftComp, SiftKeyRange, SiftRange,
};
use sift_col_am::range::{range_apart, range_span};

use crate::guard::{opt_slice, opt_slice_mut};

pub type SiftBoundAt = unsafe extern "C" fn(refs: *const c_void, i: u32) -> *const SiftBound;

/// Resets `b` to the empty bound.
///
/// # Safety
/// `b` must be null or point to a writable `SiftBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_clear(b: *mut SiftBound) {
    // SAFETY: caller guarantees `b` is null or writable.
    if let Some(b) = unsafe { b.as_mut() } {
        b.clear();
    }
}

/// Appends an integer key component with ordering `flags` (`SIFT_KEY_*`).
///
/// # Safety
/// `b` must point to a valid writable `SiftBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_push_key_i64(b: *mut SiftBound, v: i64, flags: c_uint) -> bool {
    // SAFETY: caller guarantees `b` is valid.
    unsafe { b.as_mut() }.is_some_and(|b| b.push_key_i64(v, flags))
}

/// Appends a NULL key component with ordering `flags` (`SIFT_KEY_*`).
///
/// # Safety
/// `b` must point to a valid writable `SiftBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_push_key_null(b: *mut SiftBound, flags: c_uint) -> bool {
    // SAFETY: caller guarantees `b` is valid.
    unsafe { b.as_mut() }.is_some_and(|b| b.push_key_null(flags))
}

/// Appends an ascending, NULLS LAST integer key component.
///
/// # Safety
/// `b` must point to a valid writable `SiftBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_push_i64(b: *mut SiftBound, v: i64) -> bool {
    // SAFETY: caller guarantees `b` is valid.
    unsafe { b.as_mut() }.is_some_and(|b| b.push_key_i64(v, 0))
}

/// Appends a 48-bit heap TID to `b`.
///
/// # Safety
/// `b` must point to a valid writable `SiftBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_push_tid(b: *mut SiftBound, tid: u64) -> bool {
    // SAFETY: caller guarantees `b` is valid.
    unsafe { b.as_mut() }.is_some_and(|b| b.push_tid(tid))
}

/// Replaces the 48-bit TID already stored in `b`.
///
/// # Safety
/// `b` must point to a valid writable `SiftBound`.
pub unsafe extern "C" fn sift_bound_set_tid(b: *mut SiftBound, tid: u64) -> bool {
    // SAFETY: caller guarantees `b` is valid.
    unsafe { b.as_mut() }.is_some_and(|b| b.set_tid(tid))
}

/// Packs `b` into 40 zero-padded bytes at `out`.
///
/// # Safety
/// `b` must be readable and `out` must be writable for `SIFT_BOUND_BYTES` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_pack(b: *const SiftBound, out: *mut u8) {
    // SAFETY: caller guarantees `b` is readable and `out` holds `SIFT_BOUND_BYTES` bytes.
    if let Some(b) = unsafe { b.as_ref() } {
        // SAFETY: `out` holds `SIFT_BOUND_BYTES` writable bytes when non-null.
        let dst = unsafe { opt_slice_mut(out, SIFT_BOUND_BYTES) };
        b.pack(dst);
    }
}

/// Unpacks and validates 40 stored bytes from `input` into `b`.
///
/// # Safety
/// `input` must be readable for `SIFT_BOUND_BYTES` bytes and `b` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_unpack(input: *const u8, b: *mut SiftBound) -> bool {
    // SAFETY: caller guarantees `input` holds `SIFT_BOUND_BYTES` bytes and `b` is writable.
    let (Some(out), raw) = (unsafe { b.as_mut() }, unsafe {
        opt_slice(input, SIFT_BOUND_BYTES)
    }) else {
        return false;
    };
    out.unpack(raw)
}

/// Extracts component `i` of `b`.
///
/// # Safety
/// `b` must be readable; when returning `SiftComp::Value`, `v` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_comp(b: *const SiftBound, i: u32, v: *mut i64) -> SiftComp {
    // SAFETY: caller guarantees `b` is readable and `v` is null or writable.
    let Some(b) = (unsafe { b.as_ref() }) else {
        return SiftComp::None;
    };
    let (kind, val) = b.comp(i);
    if kind == SiftComp::Value {
        // SAFETY: caller guarantees `v` is null or writable.
        if let Some(vp) = unsafe { v.as_mut() } {
            *vp = val;
        }
    }
    kind
}

/// Extracts the 48-bit TID of `b` when present.
///
/// # Safety
/// `b` must be readable and `tid` must be writable when returning `true`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_tid(b: *const SiftBound, tid: *mut u64) -> bool {
    // SAFETY: caller guarantees `b` is readable.
    let Some(t) = (unsafe { b.as_ref() }).and_then(SiftBound::tid) else {
        return false;
    };
    // SAFETY: caller guarantees `tid` is null or writable.
    if let Some(tp) = unsafe { tid.as_mut() } {
        *tp = t;
    }
    true
}

/// Compares two bounds in encoded byte order.
///
/// # Safety
/// `a` and `b` must be valid readable `SiftBound` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_cmp(a: *const SiftBound, b: *const SiftBound) -> c_int {
    // SAFETY: caller guarantees `a` and `b` are valid.
    unsafe { (&*a).cmp_bytes(&*b) }
}

/// Counts leading key components in which `a` and `b` agree.
///
/// # Safety
/// `a` and `b` must be valid readable `SiftBound` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_depth(a: *const SiftBound, b: *const SiftBound) -> u32 {
    // SAFETY: caller guarantees `a` and `b` are valid.
    unsafe { (&*a).common_depth(&*b) }
}

fn bound_prefix_next(src: SiftBound) -> Option<SiftBound> {
    let b = sift_f1_store::bound::SiftBound {
        len: src.len,
        ncomp: src.ncomp,
        bytes: src.bytes,
    };
    b.prefix_next().map(|next| SiftBound {
        len: next.len,
        ncomp: next.ncomp,
        bytes: next.bytes,
    })
}

/// Computes the least bound strictly above every extension of prefix `p`.
///
/// # Safety
/// `p` must be readable and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_prefix_next(p: *const SiftBound, out: *mut SiftBound) -> bool {
    // SAFETY: caller guarantees `p` is readable and `out` is writable.
    let (Some(src), Some(dst)) = (unsafe { p.as_ref() }, unsafe { out.as_mut() }) else {
        return false;
    };
    if let Some(next) = bound_prefix_next(*src) {
        *dst = next;
        true
    } else {
        dst.clear();
        false
    }
}

/// Returns whether `[a.lo, a.hi)` and `[b.lo, b.hi)` overlap.
///
/// # Safety
/// `a` and `b` must be valid readable `SiftRange` pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_overlap(a: *const SiftRange, b: *const SiftRange) -> bool {
    // SAFETY: caller guarantees `a` and `b` are valid.
    unsafe { (&*a).overlaps(&*b) }
}

/// Returns whether `[r.lo, r.hi)` contains `key`.
///
/// # Safety
/// `r` and `key` must be valid readable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_contains(r: *const SiftRange, key: *const SiftBound) -> bool {
    // SAFETY: caller guarantees `r` and `key` are valid.
    unsafe { (&*r).contains(&*key) }
}

/// Returns whether two `SiftKeyRange` restrictions are equal.
///
/// # Safety
/// `a` and `b` must be valid readable pointers.
pub unsafe extern "C" fn sift_key_range_equal(
    a: *const SiftKeyRange,
    b: *const SiftKeyRange,
) -> bool {
    // SAFETY: caller guarantees `a` and `b` are valid.
    unsafe { (&*a).equal(&*b) }
}

/// Computes the half-open range covering all keys with `ncomp` components and prefix `prefix`.
///
/// # Safety
/// `prefix` must be readable and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_prefix_range(
    prefix: *const SiftBound,
    ncomp: u32,
    out: *mut SiftRange,
) {
    // SAFETY: caller guarantees `prefix` is readable and `out` is writable.
    let (Some(src), Some(dst)) = (unsafe { prefix.as_ref() }, unsafe { out.as_mut() }) else {
        return;
    };
    let mut low = *src;
    if !low.has_tid() {
        while (low.ncomp as u32) < ncomp {
            let _ = low.push_key_i64(i64::MIN, 0);
        }
        let _ = low.push_tid(0);
    }
    dst.lo = low;
    dst.hi = bound_prefix_next(*src).unwrap_or_else(SiftBound::empty);
}

/// Computes the contiguous partition span `[*first, *last)` overlapping `keys`.
///
/// # Safety
/// `at` must be safe to call for `0..n` on `refs`; `keys`, `first`, and `last` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_span(
    refs: *const c_void,
    at: SiftBoundAt,
    n: u32,
    keys: *const SiftRange,
    shared: bool,
    first: *mut u32,
    last: *mut u32,
) {
    // SAFETY: caller guarantees `keys`, `first`, and `last` are valid.
    let (Some(kr), Some(f_out), Some(l_out)) = (
        unsafe { keys.as_ref() },
        unsafe { first.as_mut() },
        unsafe { last.as_mut() },
    ) else {
        return;
    };
    let (f, l) = range_span(n, kr, shared, |i| {
        // SAFETY: `at(refs, i)` returns a valid readable `*const SiftBound` for `i < n`.
        unsafe { *at(refs, i) }
    });
    *f_out = f;
    *l_out = l;
}

/// Weighted interval scheduling: returns the maximum-weight subset of strictly apart
/// ranges `r[0..n]` (with `r[a].hi < r[b].lo`), storing chosen indices in `out[0..ret]`.
///
/// # Safety
/// When `n > 0`, `r`, `weight`, and `out` must each be valid for `n` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_range_apart(
    r: *const SiftRange,
    weight: *const u64,
    n: u32,
    out: *mut u32,
) -> u32 {
    let nu = n as usize;
    if nu == 0 || r.is_null() || weight.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `r`, `weight`, and `out` hold `nu` valid elements.
    let (ranges, weights, out_sl) = unsafe {
        (
            opt_slice(r, nu),
            opt_slice(weight, nu),
            opt_slice_mut(out, nu),
        )
    };
    let chosen = range_apart(ranges, weights);
    out_sl[..chosen.len()].copy_from_slice(&chosen);
    chosen.len() as u32
}
