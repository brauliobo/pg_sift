use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;

use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, SiftColValue};
use crate::f2e_f2agg_ffi::pred_ext::{SIFT_LIKE_MAYBE, SIFT_LIKE_YES};
use crate::f2e_f2agg_ffi::{
    PG_MAX_ALLOC_SIZE, fmix64, host_alloc_in, host_free_ptr, host_realloc_ptr, pg_f8_cmp,
};

use super::*;
use sift_abi::SiftErrBuf;

#[cfg(feature = "testing")]
#[allow(unused_imports)]
use crate::pg::externs::sift_f2e_pg_totals_phase_visit;

#[cfg(feature = "testing")]
#[inline]
fn pred_phase_visit(which: c_int) {
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe { sift_f2e_pg_totals_phase_visit(which) };
}

#[cfg(not(feature = "testing"))]
#[inline]
fn pred_phase_visit(_which: c_int) {}

/// Allocates `n` predicate sets in `cx` with the default `work_mem / 2` budget (`sift_f2_pred_sets_new`).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_sets_new(cx: *mut HostMemCtx, n: c_int) -> *mut CSiftPredSet {
    // SAFETY: reads `work_mem` safely in C.
    let budget = unsafe { sift_f2e_pg_pred_budget_default() };
    // SAFETY: delegates to `sift_f2_pred_sets_alloc`.
    unsafe { sift_f2_pred_sets_alloc(cx, n, budget) }
}

/// Allocates `n` predicate sets in `cx` sharing `budget` bytes (`sift_f2_pred_sets_alloc`).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_sets_alloc(
    cx: *mut HostMemCtx,
    n: c_int,
    budget: usize,
) -> *mut CSiftPredSet {
    pred_phase_visit(13);
    let count = n.max(1) as usize;
    // SAFETY: allocates zeroed `CSiftPredSet` array in `cx`.
    let ps = unsafe { host_alloc_in(cx, count * size_of::<CSiftPredSet>(), 8, true) }
        .cast::<CSiftPredSet>();
    // SAFETY: allocates shared `remaining` budget counter in `cx`.
    let remaining = unsafe { host_alloc_in(cx, size_of::<usize>(), 8, false) }.cast::<usize>();
    if ps.is_null() || remaining.is_null() {
        return ps;
    }
    // SAFETY: `remaining` is valid writable memory.
    unsafe { *remaining = budget };
    for k in 0..n.max(0) as usize {
        // SAFETY: `k < count` within `ps`.
        unsafe {
            (*ps.add(k)).cx = cx;
            (*ps.add(k)).remaining = remaining;
        }
    }
    ps
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum ValKind {
    I64,
    F8,
    Str,
}

#[inline]
unsafe fn val_hash(v: &SiftColValue, kind: ValKind) -> u64 {
    match kind {
        // SAFETY: union field `i` matches `ValKind::I64`.
        ValKind::I64 => fmix64(unsafe { v.v.i } as u64),
        // SAFETY: union field `f` matches `ValKind::F8`.
        ValKind::F8 => f8_hash(unsafe { v.v.f }),
        // SAFETY: union field `s` matches `ValKind::Str`.
        ValKind::Str => str_hash(unsafe { v.v.s }, v.len),
    }
}

#[inline]
unsafe fn pred_val_eq(a: &SiftColValue, b: &SiftColValue, kind: ValKind) -> bool {
    match kind {
        // SAFETY: union field `i` matches `ValKind::I64`.
        ValKind::I64 => unsafe { a.v.i == b.v.i },
        // SAFETY: union field `f` matches `ValKind::F8`.
        ValKind::F8 => pg_f8_cmp(unsafe { a.v.f }, unsafe { b.v.f }) == 0,
        // SAFETY: union field `s` matches `ValKind::Str`.
        ValKind::Str => unsafe { sift_f2_str_cmp(a.v.s, a.len, b.v.s, b.len) == 0 },
    }
}

unsafe fn pred_hash_fill(ps: &mut CSiftPredSet, p: &SiftColPred, kind: ValKind) -> bool {
    pred_phase_visit(10);
    let nvals = p.nvals.max(0) as usize;
    if nvals == 0 || p.vals.is_null() {
        return true;
    }
    // SAFETY: `p.vals` holds `nvals` entries.
    let vals = unsafe { slice::from_raw_parts(p.vals, nvals) };
    let cap_half = ps.mask.div_ceil(2);
    let mut count = 0u32;

    for (j, vj) in vals.iter().enumerate() {
        if vj.isnull {
            continue;
        }
        // SAFETY: union field `f` matches `ValKind::F8`.
        if kind == ValKind::F8 && unsafe { vj.v.f }.is_nan() {
            ps.has_nan = true;
            continue;
        }
        // SAFETY: `vj` is valid for `kind`.
        let mut h = (unsafe { val_hash(vj, kind) } as u32) & ps.mask;
        loop {
            // SAFETY: `h <= ps.mask` within `ps.slots`.
            let slot = unsafe { *ps.slots.add(h as usize) };
            if slot == 0 {
                break;
            }
            // SAFETY: `slot - 1 < nvals` and both values match `kind`.
            if unsafe { pred_val_eq(&vals[(slot - 1) as usize], vj, kind) } {
                break;
            }
            h = (h + 1) & ps.mask;
        }
        // SAFETY: `h <= ps.mask` within `ps.slots`.
        if unsafe { *ps.slots.add(h as usize) } != 0 {
            continue;
        }
        count += 1;
        if count > cap_half {
            return false;
        }
        // SAFETY: `h <= ps.mask` within `ps.slots`.
        unsafe {
            *ps.slots.add(h as usize) = (j as u32) + 1;
        }
    }
    true
}

#[cold]
#[inline(never)]
unsafe fn pred_set_build(ps: &mut CSiftPredSet, p: &SiftColPred, kind: ValKind) {
    pred_phase_visit(11);
    ps.built = true;
    if ps.remaining.is_null() {
        return;
    }
    // SAFETY: `ps.remaining` is non-null and valid.
    let rem = unsafe { &mut *ps.remaining };
    let max_cap = (*rem).min(PG_MAX_ALLOC_SIZE) / size_of::<u32>();
    let mut cap = 32usize;
    while cap <= max_cap {
        let bytes = cap * size_of::<u32>();
        ps.mask = (cap - 1) as u32;
        // SAFETY: allocates zeroed slot array in `ps.cx`.
        ps.slots = unsafe { host_alloc_in(ps.cx, bytes, 4, true) }.cast::<u32>();
        if ps.slots.is_null() {
            return;
        }
        // SAFETY: `ps.slots` holds `cap` zeroed entries.
        if unsafe { pred_hash_fill(ps, p, kind) } {
            *rem = rem.saturating_sub(bytes);
            return;
        }
        // SAFETY: frees failed smaller slot table.
        unsafe { host_free_ptr(ps.slots.cast::<c_void>()) };
        ps.slots = ptr::null_mut();
        match cap.checked_mul(2) {
            Some(next) => cap = next,
            None => break,
        }
    }
}

#[inline]
pub(crate) fn set_meets_i64(set: &[i64], lo: i64, hi: i64) -> bool {
    let idx = set.partition_point(|&x| x < lo);
    idx < set.len() && set[idx] <= hi
}

fn unique_ints(vals: &mut [i64]) -> usize {
    pred_phase_visit(14);
    vals.sort_unstable();
    let mut n = 0usize;
    for j in 0..vals.len() {
        if n == 0 || vals[j] != vals[n - 1] {
            vals[n] = vals[j];
            n += 1;
        }
    }
    n
}

/// Returns a sorted, deduplicated `i64` array for `IN`/`NOT IN` predicate `p` (`sift_f2_pred_i64_set`).
///
/// # Safety
/// `ps`, `p`, and `n` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pred_i64_set(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    n: *mut u32,
) -> *const i64 {
    pred_phase_visit(12);
    if ps.is_null() || p.is_null() || n.is_null() {
        if !n.is_null() {
            // SAFETY: `n` is non-null.
            unsafe { *n = 0 };
        }
        return ptr::null();
    }
    // SAFETY: `ps` and `p` are valid.
    let psr = unsafe { &mut *ps };
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };

    if !psr.sorted {
        psr.sorted = true;
        let cap = if psr.remaining.is_null() {
            0
        } else {
            // SAFETY: `psr.remaining` is non-null.
            let rem = unsafe { *psr.remaining };
            let limit = rem.min(PG_MAX_ALLOC_SIZE) / size_of::<i64>();
            (pr.nvals.max(1) as usize).min(limit)
        };
        if cap > 0 && !pr.vals.is_null() && pr.nvals > 0 {
            // SAFETY: allocates `cap` `i64` slots in `psr.cx`.
            psr.ivals =
                unsafe { host_alloc_in(psr.cx, cap * size_of::<i64>(), 8, false) }.cast::<i64>();
            if !psr.ivals.is_null() {
                // SAFETY: `pr.vals` holds `pr.nvals` entries.
                let vals = unsafe { slice::from_raw_parts(pr.vals, pr.nvals as usize) };
                let mut count = 0usize;
                let mut sorted = 0usize;
                for vj in vals {
                    if vj.isnull {
                        continue;
                    }
                    // SAFETY: integer predicate constant uses union field `i`.
                    let v = unsafe { vj.v.i };
                    if count == cap && count != sorted {
                        // SAFETY: `psr.ivals` holds `count` initialized `i64`s.
                        let sl = unsafe { slice::from_raw_parts_mut(psr.ivals, count) };
                        let u = unique_ints(sl);
                        sorted = u;
                        count = u;
                    }
                    if sorted > 0 {
                        // SAFETY: `psr.ivals[..sorted]` is sorted and initialized.
                        let sorted_sl = unsafe { slice::from_raw_parts(psr.ivals, sorted) };
                        if set_meets_i64(sorted_sl, v, v) {
                            continue;
                        }
                    }
                    if count == cap {
                        // SAFETY: frees `psr.ivals`.
                        unsafe { host_free_ptr(psr.ivals.cast::<c_void>()) };
                        psr.ivals = ptr::null_mut();
                        break;
                    }
                    // SAFETY: `count < cap`.
                    unsafe { *psr.ivals.add(count) = v };
                    count += 1;
                }
                if !psr.ivals.is_null() {
                    // SAFETY: `psr.ivals` holds `count` initialized `i64`s.
                    let sl = unsafe { slice::from_raw_parts_mut(psr.ivals, count) };
                    let uniq = unique_ints(sl);
                    psr.nivals = uniq as u32;
                    let bytes = uniq.max(1) * size_of::<i64>();
                    // SAFETY: `psr.ivals` was host-allocated.
                    let shrunk = unsafe { host_realloc_ptr(psr.ivals.cast::<c_void>(), bytes) }
                        .cast::<i64>();
                    if !shrunk.is_null() {
                        psr.ivals = shrunk;
                    }
                    // SAFETY: `psr.remaining` is non-null.
                    unsafe {
                        *psr.remaining = (*psr.remaining).saturating_sub(bytes);
                    }
                }
            }
        }
    }
    // SAFETY: `n` is valid.
    unsafe { *n = psr.nivals };
    psr.ivals
}

#[inline(always)]
unsafe fn pred_set_contains(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    kind: ValKind,
    is_nan: bool,
    ivals_check: Option<i64>,
    hash: impl FnOnce() -> u64,
    matches: impl Fn(&SiftColValue) -> bool,
) -> bool {
    // SAFETY: `p` is null or valid per caller contract.
    let Some(pr) = (unsafe { p.as_ref() }) else {
        return false;
    };
    if !ps.is_null() {
        // SAFETY: `ps` is non-null.
        let psr = unsafe { &mut *ps };
        if pr.nvals >= SIFT_PRED_SET_MIN_VALS && !psr.built {
            // SAFETY: `psr` and `pr` are valid.
            unsafe { pred_set_build(psr, pr, kind) };
        }
        if let Some(iv) = ivals_check
            && psr.slots.is_null()
            && !psr.ivals.is_null()
        {
            // SAFETY: `psr.ivals` holds `psr.nivals` sorted entries.
            let ivals = unsafe { slice::from_raw_parts(psr.ivals, psr.nivals as usize) };
            return set_meets_i64(ivals, iv, iv);
        }
        if !psr.slots.is_null() {
            if is_nan {
                return psr.has_nan;
            }
            let mut h = (hash() as u32) & psr.mask;
            loop {
                // SAFETY: `h <= psr.mask`.
                let slot = unsafe { *psr.slots.add(h as usize) };
                if slot == 0 {
                    return false;
                }
                // SAFETY: `slot - 1 < pr.nvals`.
                if matches(unsafe { &*pr.vals.add((slot - 1) as usize) }) {
                    return true;
                }
                h = (h + 1) & psr.mask;
            }
        }
    }
    if pr.nvals <= 0 || pr.vals.is_null() {
        return false;
    }
    // SAFETY: `pr.vals` holds `pr.nvals` entries.
    let vals = unsafe { slice::from_raw_parts(pr.vals, pr.nvals as usize) };
    vals.iter().any(|vj| !vj.isnull && matches(vj))
}

/// Fast inline helper for `sift_f2_in_i64` so internal callers avoid C-ABI boundary overhead.
///
/// # Safety
/// `p` must be valid; `ps` may be null or valid.
#[inline(always)]
pub(crate) unsafe fn pred_in_i64_inner(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    v: i64,
) -> bool {
    // SAFETY: integer predicate constants use union field `i`.
    unsafe {
        pred_set_contains(
            ps,
            p,
            ValKind::I64,
            false,
            Some(v),
            || fmix64(v as u64),
            |vj| vj.v.i == v,
        )
    }
}

/// Tests membership of `v` in `i64` predicate list `p` (`sift_f2_in_i64`).
///
/// # Safety
/// `p` must be valid; `ps` may be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_in_i64(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    v: i64,
) -> bool {
    // SAFETY: forwards to `pred_in_i64_inner`.
    unsafe { pred_in_i64_inner(ps, p, v) }
}

/// Tests membership of `v` in `f64` predicate list `p` (`sift_f2_in_f8`).
///
/// # Safety
/// `p` must be valid; `ps` may be null or valid.
pub unsafe fn sift_f2_in_f8(ps: *mut CSiftPredSet, p: *const SiftColPred, v: f64) -> bool {
    // SAFETY: float predicate constants use union field `f`.
    unsafe {
        pred_set_contains(
            ps,
            p,
            ValKind::F8,
            v.is_nan(),
            None,
            || f8_hash(v),
            |vj| pg_f8_cmp(v, vj.v.f) == 0,
        )
    }
}

/// Fast inline helper for `sift_f2_in_str`.
///
/// # Safety
/// `p` must be valid; `ps` may be null or valid; `s` must be readable for `len` bytes.
#[inline(always)]
pub(crate) unsafe fn pred_in_str_inner(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    // SAFETY: string predicate constants use union field `s`.
    unsafe {
        pred_set_contains(
            ps,
            p,
            ValKind::Str,
            false,
            None,
            || str_hash(s, len),
            |vj| sift_f2_str_cmp(s, len, vj.v.s, vj.len) == 0,
        )
    }
}

unsafe fn pred_needle(
    ps: *mut CSiftPredSet,
    p: &SiftColPred,
    fold: bool,
    tmp: &mut CSiftLikeNeedle,
) -> *const CSiftLikeNeedle {
    // SAFETY: `p.vals[0]` holds the pattern bytes.
    let v0 = unsafe { &*p.vals };
    // SAFETY: union field `s` holds the pattern string.
    let pat = unsafe { v0.v.s }.cast::<u8>();
    if !ps.is_null() {
        // SAFETY: `ps` is non-null.
        let psr = unsafe { &mut *ps };
        if !psr.needle_built {
            // SAFETY: borrows `pat[0..v0.len]` into `psr.needle`.
            unsafe {
                sift_like_needle_borrow(ptr::from_mut(&mut psr.needle).cast(), pat, v0.len, fold)
            };
            psr.needle_built = true;
        }
        return &raw const psr.needle;
    }
    // SAFETY: borrows `pat[0..v0.len]` into `tmp`.
    unsafe { sift_like_needle_borrow(ptr::from_mut(tmp).cast(), pat, v0.len, fold) };
    tmp
}

/// Locale-aware UTF-8 case-insensitive substring test (`sift_f2_icontains_utf8`).
///
/// # Safety
/// `nd` must be valid; `s` must be readable for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_icontains_utf8(
    collid: u32,
    nd: *const CSiftLikeNeedle,
    s: *const c_char,
    len: u32,
) -> bool {
    if nd.is_null() {
        return false;
    }
    // SAFETY: `nd` is non-null.
    let ndr = unsafe { &*nd };
    if ndr.len == 0 {
        return true;
    }
    // SAFETY: PG_TRY-guarded C hook performs `str_tolower` + `memmem`.
    unsafe {
        sift_f2e_pg_icontains_utf8(
            collid,
            ndr.bytes,
            ndr.len,
            s,
            len,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    }
}

unsafe fn str_contains(ps: *mut CSiftPredSet, p: &SiftColPred, s: *const c_char, len: u32) -> bool {
    let mut tmp = CSiftLikeNeedle::zeroed();
    // SAFETY: `p` and `ps` are valid.
    let nd = unsafe { pred_needle(ps, p, false, &mut tmp) };
    // SAFETY: `nd` is non-null; `s` is valid for `len` bytes.
    unsafe { (*nd).len == 0 || sift_like_find(nd.cast(), s.cast::<u8>(), len as usize) >= 0 }
}

unsafe fn str_icontains(
    ps: *mut CSiftPredSet,
    p: &SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    let mut tmp = CSiftLikeNeedle::zeroed();
    // SAFETY: `p` and `ps` are valid.
    let nd = unsafe { pred_needle(ps, p, true, &mut tmp) };
    // SAFETY: collation hook is PG_TRY-guarded.
    if p.collid == 0
        // SAFETY: caller guarantees valid C-ABI pointers and bounds.
        || unsafe { sift_f2e_pg_ctype_is_c(p.collid, SiftErrBuf::uninit_header().as_mut_ptr()) }
    {
        // SAFETY: `nd` and `s` are valid.
        return unsafe { sift_like_find(nd.cast(), s.cast::<u8>(), len as usize) >= 0 };
    }
    // SAFETY: `nd` and `s` are valid.
    let lv = unsafe { sift_like_test(nd.cast(), s.cast::<u8>(), len) } as u32;
    if lv != SIFT_LIKE_MAYBE {
        return lv == SIFT_LIKE_YES;
    }
    // SAFETY: `nd` and `s` are valid.
    unsafe { sift_f2_icontains_utf8(p.collid, nd, s, len) }
}

/// Evaluates a string predicate without a cached `SiftPredSet` (`sift_f2_str_pred`).
///
/// # Safety
/// `p` must be valid; `s` must be readable for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_str_pred(
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    // SAFETY: delegates to `sift_f2_str_pred_in`.
    unsafe { sift_f2_str_pred_in(ptr::null_mut(), p, s, len) }
}

/// Fast inline helper for `sift_f2_str_pred_in`.
///
/// # Safety
/// `p` must be valid; `ps` may be null or valid; `s` must be readable for `len` bytes.
#[inline(always)]
pub(crate) unsafe fn str_pred_in_inner(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    match pr.op {
        SIFT_COLOP_PREFIX => {
            // SAFETY: `pr.vals[0]` holds prefix bytes.
            let v = unsafe { &*pr.vals };
            if len < v.len {
                return false;
            }
            if v.len == 0 {
                return true;
            }
            // SAFETY: `s` has at least `v.len` bytes; `v.v.s` has `v.len` bytes.
            let sa = unsafe { slice::from_raw_parts(s.cast::<u8>(), v.len as usize) };
            // SAFETY: `v.v.s` has `v.len` bytes.
            let sb = unsafe { slice::from_raw_parts(v.v.s.cast::<u8>(), v.len as usize) };
            sa == sb
        }
        SIFT_COLOP_SUFFIX => {
            // SAFETY: `pr.vals[0]` holds suffix bytes.
            let v = unsafe { &*pr.vals };
            if len < v.len {
                return false;
            }
            if v.len == 0 {
                return true;
            }
            let off = (len - v.len) as usize;
            // SAFETY: `off + v.len == len`, so `s + off` has `v.len` readable bytes.
            let sa = unsafe { slice::from_raw_parts(s.cast::<u8>().add(off), v.len as usize) };
            // SAFETY: `v.v.s` has `v.len` bytes.
            let sb = unsafe { slice::from_raw_parts(v.v.s.cast::<u8>(), v.len as usize) };
            sa == sb
        }
        // SAFETY: `ps`, `pr`, and `s` are valid.
        SIFT_COLOP_CONTAINS => unsafe { str_contains(ps, pr, s, len) },
        // SAFETY: `ps`, `pr`, and `s` are valid.
        SIFT_COLOP_ICONTAINS => unsafe { str_icontains(ps, pr, s, len) },
        // SAFETY: `ps`, `pr`, and `s` are valid.
        SIFT_COLOP_NOTCONTAINS => !unsafe { str_contains(ps, pr, s, len) },
        SIFT_COLOP_IN | SIFT_COLOP_NOTIN => {
            // SAFETY: `ps`, `p`, and `s` are valid.
            let found = unsafe { pred_in_str_inner(ps, p, s, len) };
            found == (pr.op == SIFT_COLOP_IN)
        }
        _ => {
            // SAFETY: `pr.vals[0]` holds comparison constant.
            let v = unsafe { &*pr.vals };
            // SAFETY: `s` and `v.v.s` are valid.
            cmp_op(pr.op, unsafe { sift_f2_str_cmp(s, len, v.v.s, v.len) })
        }
    }
}

/// Evaluates a string predicate using optional cached `ps` (`sift_f2_str_pred_in`).
///
/// # Safety
/// `p` must be valid; `ps` may be null or valid; `s` must be readable for `len` bytes.
pub unsafe fn sift_f2_str_pred_in(
    ps: *mut CSiftPredSet,
    p: *const SiftColPred,
    s: *const c_char,
    len: u32,
) -> bool {
    // SAFETY: forwards to `str_pred_in_inner`.
    unsafe { str_pred_in_inner(ps, p, s, len) }
}
