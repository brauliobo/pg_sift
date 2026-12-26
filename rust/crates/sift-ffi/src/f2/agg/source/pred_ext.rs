//! Thin C-ABI FFI shim for `src/col/f2/pred/ext.c` (`col/f2/pred/ext.h`), backed by
//! `#![forbid(unsafe_code)]` `sift_f2_agg::pred_ext`.
//!
//! Portable across all hosts (`host-pg` and `host-embed`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::pred_ext::{
    SIFT_ARR_TEXT, SIFT_ARRQ_LINEAR, arr_int_hash, arr_match_mark_seen, arr_match_next_gen,
    arr_query_grow_plan, arr_query_insert, arr_query_probe, fnv1a_64, has_ascii_upper,
    iin_dict_eval, iin_fold_match_slice, iin_hash_insert, iin_hash_probe, iin_len_ok,
    iin_table_nslots, iprefix_test,
};
pub use sift_f2_agg::pred_ext::{SIFT_LIKE_MAYBE, SIFT_LIKE_NO, SIFT_LIKE_YES};
use sift_shred::has_high_byte;

use crate::am_table_ffi::col_api::sift_arr_img_next;
use crate::am_table_ffi::col_api::sift_arr_img_open;
use crate::f2_part_l0_ffi::zone_verdict::SiftColPred;
use crate::f2e_f2agg_ffi::{
    PG_MAX_ALLOC_SIZE, host_alloc_in, host_free_ptr, host_realloc_ptr, slice_from_raw_mut_opt,
    slice_from_raw_opt,
};

#[cfg(all(feature = "host-pg", feature = "testing"))]
#[allow(unused_imports)]
use crate::pg::externs::sift_f2e_pg_totals_phase_visit;

#[cfg(all(feature = "host-pg", feature = "testing"))]
#[inline]
fn arr_phase_visit(which: c_int) {
    // SAFETY: pure counter increment under `SIFT_TESTING`, never throws.
    unsafe { sift_f2e_pg_totals_phase_visit(which) };
}

#[cfg(not(all(feature = "host-pg", feature = "testing")))]
#[inline]
fn arr_phase_visit(_which: c_int) {}

const SIFT_ARR_BAD: i32 = -1;
use crate::f2::agg::consts::SIFT_ARR_END;
const SIFT_ARR_VALUE: i32 = 2;

/// C-ABI mirror of `SiftArrImg` (`src/col/arr_img.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftArrImg {
    pub p: *const u8,
    pub len: u64,
    pub pos: u64,
    pub idx: u32,
    pub nitems: u32,
    pub nullmap: *const u8,
    pub kind: u32,
}

/// C-ABI mirror of `SiftArrQuery` (`src/col/api/source.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftArrQuery {
    pub kind: u32,
    pub n: u32,
    pub has_null: bool,
    pub ptr: *mut *const u8,
    pub len: *mut u32,
    pub ival: *mut i64,
    pub nslots: u32,
    pub slot: *mut i32,
    pub seen: *mut u32,
    pub gen_id: u32,
}

/// Opaque C struct `SiftIinSet` (`src/col/f2/pred/ext.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftIinSet {
    pub has_high: bool,
    pub n: u32,
    pub ptr: *mut *const u8,
    pub len: *mut u32,
    pub min_len: u32,
    pub max_len: u32,
    pub len_mask: u64,
    pub has_long: bool,
    pub nslots: u32,
    pub slots: *mut u32,
}

/// Evaluates `lower(s) = pat` (`exact_eq = true`) or `lower(s) LIKE pat || '%'` (`exact_eq = false`),
/// where `pat[0..plen]` is already lowercase ASCII (`sift_f2_iprefix_test`).
///
/// # Safety
/// `s` must be readable for `len` bytes when `len > 0`; `pat` must be readable for `plen` bytes
/// when `plen > 0`.
pub(crate) unsafe fn sift_f2_iprefix_test(
    s: *const c_char,
    len: u32,
    pat: *const u8,
    plen: u32,
    exact_eq: bool,
    has_ik: bool,
) -> u32 {
    // SAFETY: caller guarantees `s` and `pat` cover `len` and `plen` bytes respectively.
    let (s_slice, pat_slice) = unsafe {
        (
            slice_from_raw_opt(s.cast::<u8>(), len as usize),
            slice_from_raw_opt(pat, plen as usize),
        )
    };
    iprefix_test(s_slice, pat_slice, exact_eq, has_ik)
}

unsafe fn iin_set_has(set: &SiftIinSet, needle: &[u8]) -> bool {
    let n = set.n as usize;
    // SAFETY: `set.ptr` and `set.len` hold `set.n` entries; `set.slots` holds `set.nslots` entries.
    let (ptrs, lens, slots) = unsafe {
        (
            slice_from_raw_opt(set.ptr.cast_const(), n),
            slice_from_raw_opt(set.len.cast_const(), n),
            slice_from_raw_opt(set.slots.cast_const(), set.nslots as usize),
        )
    };
    let eq_at = |idx: usize| -> bool {
        let elen = lens[idx] as usize;
        if elen != needle.len() {
            return false;
        }
        // SAFETY: `ptrs[idx]` is valid for `elen` readable bytes.
        let ep = unsafe { slice_from_raw_opt(ptrs[idx], elen) };
        ep == needle
    };
    if slots.is_empty() {
        (0..n).any(eq_at)
    } else {
        iin_hash_probe(slots, needle, eq_at)
    }
}

unsafe fn iin_set_add(set: &mut SiftIinSet, ptr_bytes: *const u8, len: u32) {
    // SAFETY: caller guarantees `ptr_bytes` is valid for `len` bytes.
    let s = unsafe { slice_from_raw_opt(ptr_bytes, len as usize) };
    // SAFETY: `set` arrays are valid for `set.n` entries.
    if unsafe { iin_set_has(set, s) } {
        return;
    }
    let idx = set.n as usize;
    // SAFETY: `set.ptr` and `set.len` were sized for at least `p.nvals` entries.
    unsafe {
        *set.ptr.add(idx) = ptr_bytes;
        *set.len.add(idx) = len;
    }
    if len < set.min_len {
        set.min_len = len;
    }
    if len > set.max_len {
        set.max_len = len;
    }
    if len < 64 {
        set.len_mask |= 1u64 << len;
    } else {
        set.has_long = true;
    }
    set.n += 1;
    if set.nslots != 0 {
        // SAFETY: `set.slots` holds `set.nslots` writable entries.
        let slots = unsafe { slice_from_raw_mut_opt(set.slots, set.nslots as usize) };
        iin_hash_insert(slots, s, set.n);
    }
}

/// Allocates a `SiftIinSet` in memory context `cx` (or `CurrentMemoryContext` when null).
///
/// # Safety
/// `cx` must be null or a valid host `MemoryContext`; `p` must be a valid `SiftColPred`.
pub(crate) unsafe fn iin_set_new_in(cx: *mut HostMemCtx, p: *const SiftColPred) -> *mut SiftIinSet {
    // SAFETY: allocates zeroed `SiftIinSet` in `cx`.
    let set_ptr =
        unsafe { host_alloc_in(cx, size_of::<SiftIinSet>(), 8, true) }.cast::<SiftIinSet>();
    if set_ptr.is_null() || p.is_null() {
        return set_ptr;
    }
    // SAFETY: `set_ptr` and `p` are non-null and valid.
    let (set, pred) = unsafe { (&mut *set_ptr, &*p) };
    let nvals = pred.nvals.max(0) as usize;
    let n = nvals.max(1);
    set.min_len = u32::MAX;

    // SAFETY: `pred.vals` holds `nvals` entries when non-null.
    let vals = unsafe { slice_from_raw_opt(pred.vals, nvals) };
    for v in vals {
        if !v.isnull && v.len > 0 {
            // SAFETY: `v.v.s` is readable for `v.len` bytes.
            let bs = unsafe { slice_from_raw_opt(v.v.s.cast::<u8>(), v.len as usize) };
            if has_high_byte(bs) {
                set.has_high = true;
                return set_ptr;
            }
        }
    }

    // SAFETY: allocates `ptr` and `len` arrays in `cx`.
    unsafe {
        set.ptr = host_alloc_in(cx, n * size_of::<*const u8>(), 8, false).cast::<*const u8>();
        set.len = host_alloc_in(cx, n * size_of::<u32>(), 4, false).cast::<u32>();
    }
    if set.ptr.is_null() || set.len.is_null() {
        return set_ptr;
    }

    let nslots = iin_table_nslots(pred.nvals);
    if nslots != 0 {
        set.nslots = nslots;
        // SAFETY: allocates zeroed hash slot table in `cx`.
        set.slots = unsafe { host_alloc_in(cx, (nslots as usize) * size_of::<u32>(), 4, true) }
            .cast::<u32>();
        if set.slots.is_null() {
            set.nslots = 0;
        }
    }

    for v in vals {
        if v.isnull {
            continue;
        }
        // SAFETY: `v.v.s` is readable for `v.len` bytes.
        let vp = unsafe { v.v.s }.cast::<u8>();
        // SAFETY: `vp` covers `v.len` bytes.
        let bs = unsafe { slice_from_raw_opt(vp, v.len as usize) };
        if !has_ascii_upper(bs) {
            // SAFETY: `set` has capacity for `nvals` entries.
            unsafe { iin_set_add(set, vp, v.len) };
        }
    }
    set_ptr
}

/// Builds a `SiftIinSet` in `CurrentMemoryContext` (`sift_f2_iin_set_new`).
///
/// # Safety
/// `p` must be a valid `SiftColPred` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_iin_set_new(p: *const SiftColPred) -> *mut SiftIinSet {
    // SAFETY: delegates to `iin_set_new_in` with `CurrentMemoryContext`.
    unsafe { iin_set_new_in(ptr::null_mut(), p) }
}

/// Frees a `SiftIinSet` and its internal arrays (`sift_f2_iin_set_free`).
///
/// # Safety
/// `set` must be null or a live pointer returned by `sift_f2_iin_set_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_iin_set_free(set: *mut SiftIinSet) {
    if set.is_null() {
        return;
    }
    // SAFETY: `set` is non-null and owned by the caller; sub-arrays came from `host_alloc_in`.
    unsafe {
        let s = &*set;
        host_free_ptr(s.ptr.cast::<c_void>());
        host_free_ptr(s.len.cast::<c_void>());
        host_free_ptr(s.slots.cast::<c_void>());
        host_free_ptr(set.cast::<c_void>());
    }
}

/// Tests one string against a compiled `SiftIinSet` (`sift_f2_iin_test`).
///
/// # Safety
/// `set` must be valid; `s` must be readable for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_iin_test(
    set: *const SiftIinSet,
    s: *const c_char,
    len: u32,
) -> u32 {
    if set.is_null() {
        return SIFT_LIKE_NO;
    }
    // SAFETY: `set` is valid and `s` covers `len` readable bytes.
    let (sr, bs) = unsafe { (&*set, slice_from_raw_opt(s.cast::<u8>(), len as usize)) };
    if sr.has_high || has_high_byte(bs) {
        return SIFT_LIKE_MAYBE;
    }
    if sr.n == 0 || !iin_len_ok(sr.min_len, sr.max_len, sr.len_mask, sr.has_long, len) {
        return SIFT_LIKE_NO;
    }
    let mut buf = [0u8; 4096];
    let hit = iin_fold_match_slice(bs, &mut buf, &|folded| {
        // SAFETY: `sr` is valid for the duration of this call.
        unsafe { iin_set_has(sr, folded) }
    });
    if hit { SIFT_LIKE_YES } else { SIFT_LIKE_NO }
}

/// Evaluates `lower(col) IN (...)` over a dictionary of `n` strings (`sift_f2_iin_dict`).
///
/// # Safety
/// `p` must be valid; `off` holds `n + 1` entries when `n > 0`; `bytes` covers `off[n]` bytes;
/// `yes` and `maybe` hold `n.div_ceil(64)` writable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_iin_dict(
    p: *const SiftColPred,
    n: u32,
    off: *const u32,
    bytes: *const u8,
    yes: *mut u64,
    maybe: *mut u64,
) -> u32 {
    let nw = n.div_ceil(64) as usize;
    // SAFETY: `yes` and `maybe` hold `nw` writable `u64` words.
    let (yes_sl, maybe_sl) = unsafe {
        (
            slice_from_raw_mut_opt(yes, nw),
            slice_from_raw_mut_opt(maybe, nw),
        )
    };
    yes_sl.fill(0);
    maybe_sl.fill(0);
    // SAFETY: `p` is valid.
    let set_ptr = unsafe { sift_f2_iin_set_new(p) };
    if set_ptr.is_null() {
        return 0;
    }
    // SAFETY: `set_ptr` is valid; `off` holds `n + 1` entries when `n > 0`.
    let found = unsafe {
        let set = &*set_ptr;
        let offs = if n == 0 {
            &[]
        } else {
            slice_from_raw_opt(off, (n as usize) + 1)
        };
        let total = offs.get(n as usize).copied().unwrap_or(0) as usize;
        let dict_bytes = slice_from_raw_opt(bytes, total);
        iin_dict_eval(
            n,
            offs,
            dict_bytes,
            set.has_high,
            set.n == 0,
            |elen| iin_len_ok(set.min_len, set.max_len, set.len_mask, set.has_long, elen),
            |folded| iin_set_has(set, folded),
            yes_sl,
            maybe_sl,
        )
    };
    // SAFETY: frees `set_ptr`.
    unsafe { sift_f2_iin_set_free(set_ptr) };
    found
}

unsafe fn query_find(q: &CSiftArrQuery, p: *const u8, len: u32, v: i64) -> i32 {
    let n = q.n as usize;
    // SAFETY: caller guarantees `q` arrays cover `q.n` (and `q.slot` covers `q.nslots`).
    let (ptrs, lens, ivals, slots, needle) = unsafe {
        (
            slice_from_raw_opt(q.ptr.cast_const(), n),
            slice_from_raw_opt(q.len.cast_const(), n),
            slice_from_raw_opt(q.ival.cast_const(), n),
            slice_from_raw_opt(q.slot.cast_const(), q.nslots as usize),
            slice_from_raw_opt(p, len as usize),
        )
    };
    let eq_at = |idx: usize| -> bool {
        if q.kind == SIFT_ARR_TEXT {
            if lens[idx] as usize != needle.len() {
                return false;
            }
            // SAFETY: `ptrs[idx]` covers `lens[idx]` bytes.
            let qa = unsafe { slice_from_raw_opt(ptrs[idx], lens[idx] as usize) };
            qa == needle
        } else {
            ivals[idx] == v
        }
    };
    if slots.is_empty() {
        return (0..n).position(eq_at).map_or(-1, |i| i as i32);
    }
    let h = if q.kind == SIFT_ARR_TEXT {
        fnv1a_64(needle)
    } else {
        arr_int_hash(v)
    };
    arr_query_probe(slots, h, eq_at)
}

unsafe fn query_insert(q: &mut CSiftArrQuery, i: usize) {
    arr_phase_visit(20);
    let h = if q.kind == SIFT_ARR_TEXT {
        // SAFETY: `i` indexes `q.ptr` and `q.len`.
        let bs = unsafe { slice_from_raw_opt(*q.ptr.add(i), *q.len.add(i) as usize) };
        fnv1a_64(bs)
    } else {
        // SAFETY: `i` indexes `q.ival`.
        arr_int_hash(unsafe { *q.ival.add(i) })
    };
    // SAFETY: `q.slot` covers `q.nslots` writable entries.
    let slots = unsafe { slice_from_raw_mut_opt(q.slot, q.nslots as usize) };
    arr_query_insert(slots, h, i);
}

unsafe fn alloc_or_realloc(old: *mut c_void, bytes: usize, align: usize) -> *mut c_void {
    if old.is_null() {
        // SAFETY: allocates in `CurrentMemoryContext`.
        unsafe { host_alloc_in(ptr::null_mut(), bytes, align, false) }
    } else {
        // SAFETY: `old` came from host allocator.
        unsafe { host_realloc_ptr(old, bytes) }
    }
}

unsafe fn query_grow(q: &mut CSiftArrQuery, remaining: &mut usize) -> bool {
    arr_phase_visit(21);
    let Some(plan) = arr_query_grow_plan(q.kind, q.n, q.nslots, *remaining, PG_MAX_ALLOC_SIZE)
    else {
        return false;
    };
    *remaining = plan.new_remaining;
    let cap = plan.cap as usize;

    if q.kind == SIFT_ARR_TEXT {
        // SAFETY: allocates/reallocates text pointer and length arrays in `CurrentMemoryContext`.
        let (new_ptr, new_len) = unsafe {
            (
                alloc_or_realloc(q.ptr.cast(), cap * size_of::<*const u8>(), 8).cast::<*const u8>(),
                alloc_or_realloc(q.len.cast(), cap * size_of::<u32>(), 4).cast::<u32>(),
            )
        };
        if new_ptr.is_null() || new_len.is_null() {
            return false;
        }
        q.ptr = new_ptr;
        q.len = new_len;
    } else {
        // SAFETY: allocates/reallocates integer value array in `CurrentMemoryContext`.
        let new_ival =
            unsafe { alloc_or_realloc(q.ival.cast(), cap * size_of::<i64>(), 8) }.cast::<i64>();
        if new_ival.is_null() {
            return false;
        }
        q.ival = new_ival;
    }

    if plan.slots != 0 {
        // SAFETY: allocates zeroed slot table and frees old slot table.
        let table = unsafe {
            host_alloc_in(
                ptr::null_mut(),
                (plan.slots as usize) * size_of::<i32>(),
                4,
                true,
            )
        }
        .cast::<i32>();
        if table.is_null() {
            return false;
        }
        // SAFETY: `q.slot` was host-allocated (or null).
        unsafe { host_free_ptr(q.slot.cast::<c_void>()) };
        q.slot = table;
        q.nslots = plan.slots;
        for i in 0..q.n as usize {
            // SAFETY: `i < q.n`.
            unsafe { query_insert(q, i) };
        }
    }
    true
}

/// Inserts a deduplicated array element into `SiftArrQuery` (`sift_arr_query_add`).
///
/// # Safety
/// `q` and `remaining` must be valid writable pointers; for text queries `p` must be valid for `len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_arr_query_add(
    q: *mut CSiftArrQuery,
    p: *const u8,
    len: u32,
    v: i64,
    remaining: *mut usize,
) -> bool {
    if q.is_null() || remaining.is_null() {
        return false;
    }
    // SAFETY: `q` and `remaining` are non-null and valid.
    let (qr, rem) = unsafe { (&mut *q, &mut *remaining) };
    // SAFETY: `qr` and `p` are valid.
    if unsafe { query_find(qr, p, len, v) } >= 0 {
        return true;
    }
    if qr.n == 0 || qr.n == SIFT_ARRQ_LINEAR.max(qr.nslots / 2) {
        // SAFETY: `qr` and `rem` are valid mutable references.
        if !unsafe { query_grow(qr, rem) } {
            return false;
        }
    }
    let idx = qr.n as usize;
    // SAFETY: `idx < capacity` after `query_grow`.
    unsafe {
        if qr.kind == SIFT_ARR_TEXT {
            *qr.ptr.add(idx) = p;
            *qr.len.add(idx) = len;
        } else {
            *qr.ival.add(idx) = v;
        }
        if qr.nslots != 0 {
            query_insert(qr, idx);
        }
    }
    qr.n += 1;
    true
}

/// Tests whether stored array image `img[0..img_len]` overlaps (`contains = false`) or contains
/// (`contains = true`) `q` (`sift_f2_arr_match`).
///
/// # Safety
/// `q` must be valid (with `q.seen` of length `>= q.n` when `contains` is true and `q.n > 0`);
/// `img` must be readable for `img_len` bytes.
pub unsafe extern "C" fn sift_f2_arr_match(
    q: *mut CSiftArrQuery,
    img: *const u8,
    img_len: u32,
    contains: bool,
) -> u32 {
    if q.is_null() {
        return SIFT_LIKE_MAYBE;
    }
    // SAFETY: `q` is non-null and valid.
    let qr = unsafe { &mut *q };
    let mut a = CSiftArrImg {
        p: ptr::null(),
        len: 0,
        pos: 0,
        idx: 0,
        nitems: 0,
        nullmap: ptr::null(),
        kind: 0,
    };
    // SAFETY: `sift_arr_img_open` initializes `a` from `img[0..img_len]`.
    if !unsafe { sift_arr_img_open(ptr::from_mut(&mut a).cast(), qr.kind, img, img_len) }
        || (contains && qr.has_null)
    {
        return SIFT_LIKE_MAYBE;
    }
    if contains && qr.n == 0 {
        return SIFT_LIKE_YES;
    }
    if a.nitems == 0 || qr.n == 0 {
        return SIFT_LIKE_NO;
    }
    // SAFETY: `qr.seen` holds `qr.n` writable `u32`s when non-null.
    let seen = unsafe { slice_from_raw_mut_opt(qr.seen, qr.n as usize) };
    let gen_id = arr_match_next_gen(&mut qr.gen_id, seen);
    let mut hits = 0u32;
    let mut elen = 0u32;
    let mut ep: *const u8 = ptr::null();
    let mut ev = 0i64;
    let step = loop {
        // SAFETY: `a` was opened by `sift_arr_img_open`.
        let st =
            unsafe { sift_arr_img_next(ptr::from_mut(&mut a).cast(), &mut ep, &mut elen, &mut ev) }
                as i32;
        if st <= SIFT_ARR_END {
            break st;
        }
        let hit = if st == SIFT_ARR_VALUE {
            // SAFETY: `ep`/`elen`/`ev` were populated by `sift_arr_img_next`.
            unsafe { query_find(qr, ep, elen, ev) }
        } else {
            -1
        };
        if hit < 0 {
            continue;
        }
        if !contains {
            return SIFT_LIKE_YES;
        }
        if arr_match_mark_seen(seen, gen_id, hit as usize, &mut hits, qr.n) {
            return SIFT_LIKE_YES;
        }
    };
    if step == SIFT_ARR_BAD {
        SIFT_LIKE_MAYBE
    } else {
        SIFT_LIKE_NO
    }
}
