//! Thin C-ABI shim for stateful root aggregate tables & helpers moved out of
//! `src/agg/{call_raises,call_raises_cache,cube,datum,vexpr,bounds,open_scan,stats,group/group,order/latest}.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_agg_vexpr::agg_root`.

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int};

use sift_agg_vexpr::agg_root::{
    BoundSlot, BuiltinProcCache, BuiltinProcEntry, RollupMissTable, agg_json_value_type_safe,
    build_batch_sel_mask, mask_has_nan_overlap,
};
use sift_vec::VEC_WORDS;

use crate::guard::{opt_slice, opt_slice_mut};

thread_local! {
    static BUILTIN_PROC_CACHE: RefCell<BuiltinProcCache> = RefCell::new(BuiltinProcCache::new());
    static ROLLUP_MISS_TABLE: RefCell<RollupMissTable> = RefCell::new(RollupMissTable::new());
}

/// C-ABI mirror of `SiftAggBound` (`src/agg/vexpr.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBound {
    pub slot: c_int,
    pub has_lo: bool,
    pub has_hi: bool,
    pub lo: i64,
    pub hi: i64,
    pub isnull: bool,
}

impl From<CSiftAggBound> for BoundSlot {
    #[inline]
    fn from(b: CSiftAggBound) -> Self {
        Self {
            slot: b.slot,
            has_lo: b.has_lo,
            has_hi: b.has_hi,
            lo: b.lo,
            hi: b.hi,
            isnull: b.isnull,
        }
    }
}

impl From<BoundSlot> for CSiftAggBound {
    #[inline]
    fn from(b: BoundSlot) -> Self {
        Self {
            slot: b.slot,
            has_lo: b.has_lo,
            has_hi: b.has_hi,
            lo: b.lo,
            hi: b.hi,
            isnull: b.isnull,
        }
    }
}

/// C-ABI transfer struct for cached `pg_proc` raising classification (`src/agg/call_raises_cache.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBuiltinProcCacheEntry {
    pub fid: u32,
    pub epoch: u64,
    pub prorettype: u32,
    pub cls: u8,
    pub provolatile: c_char,
    pub proretset: bool,
    pub vol_quiet_noargs: bool,
}

#[inline]
unsafe fn cstr_opt<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

// ============================================================================
// 1. Builtin raising-function classifier & proc cache
// ============================================================================

/// Classifies `(proname, prosrc)` pair into `BUILTIN_{NEVER,ALWAYS,CHECK_ARGS}`.
///
/// # Safety
/// `proname` and `prosrc` must be valid NUL-terminated C strings.
pub(crate) fn builtin_cache_lookup(fid: u32, epoch: u64) -> Result<BuiltinProcEntry, usize> {
    BUILTIN_PROC_CACHE.with(|cell| cell.borrow().lookup(fid, epoch))
}

pub(crate) fn builtin_cache_store(slot_idx: usize, entry: BuiltinProcEntry) {
    BUILTIN_PROC_CACHE.with(|cell| {
        cell.borrow_mut().store(slot_idx, entry);
    });
}

/// Returns `true` if any active row in `mask` has its NaN bit set in `nan`.
///
/// # Safety
/// `nan` and `mask` must cover `ceil(n_raw / 64)` readable `u64` words when non-null.
pub(crate) unsafe fn sift_rs_mask_has_nan(
    nan: *const u64,
    mask: *const u64,
    n_raw: u16,
) -> bool {
    if nan.is_null() || mask.is_null() {
        return false;
    }
    let nw = (n_raw as usize).div_ceil(64).min(VEC_WORDS);
    // SAFETY: `nan` and `mask` cover `nw` readable words.
    let (ns, ms) = unsafe { (opt_slice(nan, nw), opt_slice(mask, nw)) };
    mask_has_nan_overlap(ns, ms, n_raw)
}

/// Returns whether `datum_to_json[b]_internal` on OID `t` never raises (`agg_json_value_type_safe`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_json_value_type_safe(t: u32, is_jsonb: bool) -> bool {
    agg_json_value_type_safe(t, is_jsonb)
}

/// Builds `dst_mask` from optional `src_mask` for `n_raw` rows, writing `all_active_out` and returning `n_active`.
///
/// # Safety
/// `dst_mask` must cover `VEC_WORDS` writable `u64`s; `src_mask` may be null or cover `ceil(n_raw / 64)` words.
pub unsafe extern "C" fn sift_rs_build_batch_sel_mask(
    src_mask: *const u64,
    n_raw: u16,
    dst_mask: *mut u64,
    all_active_out: *mut bool,
) -> u16 {
    let nw = (n_raw as usize).div_ceil(64).min(VEC_WORDS);
    // SAFETY: `dst_mask` covers `VEC_WORDS` writable `u64`s; `src_mask` covers `nw` when non-null.
    let (src_opt, dst_s) = unsafe {
        (
            (!src_mask.is_null()).then(|| opt_slice(src_mask, nw)),
            opt_slice_mut(dst_mask, VEC_WORDS),
        )
    };
    let mut buf = [0u64; VEC_WORDS];
    let (na, all_active) = build_batch_sel_mask(src_opt, n_raw, &mut buf);
    if dst_s.len() == VEC_WORDS {
        dst_s.copy_from_slice(&buf);
    }
    // SAFETY: `all_active_out` is null-checked before writing.
    if let Some(a) = unsafe { all_active_out.as_mut() } {
        *a = all_active;
    }
    na
}

// ============================================================================
// 5. Session RollupMissTable (`src/agg/stats.c`)
// ============================================================================

/// Records a session rollup miss (`sift_stats_rollup_miss`).
///
/// # Safety
/// `slug` must be null or a valid NUL-terminated C string.
pub unsafe extern "C" fn sift_rs_stats_rollup_miss(
    rel: u32,
    slug: *const c_char,
    fixable: bool,
    scans: i64,
    units: i64,
) {
    // SAFETY: `slug` is null-checked inside `cstr_opt`.
    let Some(s) = (unsafe { cstr_opt(slug) }) else {
        return;
    };
    ROLLUP_MISS_TABLE.with(|cell| {
        cell.borrow_mut()
            .record_rollup_miss(rel, s, fixable, scans, units);
    });
}

/// Returns whether a recorded fixable rollup miss still needs DDL advice attached.
///
/// # Safety
/// `slug` must be null or a valid NUL-terminated C string.
pub(crate) unsafe fn sift_rs_stats_rollup_needs_advice(rel: u32, slug: *const c_char) -> bool {
    // SAFETY: `slug` is null-checked inside `cstr_opt`.
    let Some(s) = (unsafe { cstr_opt(slug) }) else {
        return false;
    };
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow().needs_rollup_advice(rel, s))
}

pub(crate) unsafe fn sift_rs_stats_rollup_advice(
    rel: u32,
    slug: *const c_char,
    table: u32,
    advice: *const c_char,
) {
    // SAFETY: pointers are null-checked inside `cstr_opt`.
    let (Some(s), Some(a)) = (unsafe { cstr_opt(slug) }, unsafe { cstr_opt(advice) }) else {
        return;
    };
    ROLLUP_MISS_TABLE.with(|cell| {
        cell.borrow_mut().attach_rollup_advice(rel, s, table, a);
    });
}

pub(crate) unsafe fn sift_rs_stats_index_advice(
    rel: u32,
    slug: *const c_char,
    units: i64,
    ddl: *const c_char,
) {
    // SAFETY: pointers are null-checked inside `cstr_opt`.
    let (Some(s), Some(d)) = (unsafe { cstr_opt(slug) }, unsafe { cstr_opt(ddl) }) else {
        return;
    };
    ROLLUP_MISS_TABLE.with(|cell| {
        cell.borrow_mut().record_index_advice(rel, s, units, d);
    });
}

/// Clears all session rollup misses (`sift_stats_reset`).
pub extern "C" fn sift_rs_stats_misses_reset() {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow_mut().clear());
}

/// Returns the number of recorded session miss entries.
pub extern "C" fn sift_rs_stats_misses_count() -> c_int {
    ROLLUP_MISS_TABLE.with(|cell| cell.borrow().len() as c_int)
}

/// Writes sorted entry indices into `order_out[..max_n]` and returns count written.
///
/// # Safety
/// `order_out` must cover `max_n` writable `c_int` entries.
pub unsafe extern "C" fn sift_rs_stats_misses_sorted_order(
    order_out: *mut c_int,
    max_n: c_int,
) -> c_int {
    let cap = max_n.max(0) as usize;
    // SAFETY: `order_out` covers `cap` writable `c_int` entries.
    let dst = unsafe { opt_slice_mut(order_out, cap) };
    ROLLUP_MISS_TABLE.with(|cell| {
        let sorted = cell.borrow().sorted_indices();
        let n = sorted.len().min(dst.len());
        for i in 0..n {
            dst[i] = sorted[i] as c_int;
        }
        n as c_int
    })
}

fn copy_c_string(src: &str, dst: &mut [u8]) {
    if dst.is_empty() {
        return;
    }
    let n = src.len().min(dst.len() - 1);
    dst[..n].copy_from_slice(&src.as_bytes()[..n]);
    dst[n] = 0;
}

#[inline]
unsafe fn write_opt<T>(ptr: *mut T, val: T) {
    // SAFETY: caller guarantees `ptr` is null or valid writable storage.
    if let Some(p) = unsafe { ptr.as_mut() } {
        *p = val;
    }
}

/// Reads entry `idx` into caller-provided C output buffers (borrows `RefCell` only inside this call).
///
/// # Safety
/// Output pointers must be valid for their declared capacities.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_stats_miss_get(
    idx: c_int,
    rel_out: *mut u32,
    table_out: *mut u32,
    fixable_out: *mut bool,
    index_only_out: *mut bool,
    scans_out: *mut i64,
    units_out: *mut i64,
    slug_buf: *mut c_char,
    slug_cap: usize,
    advice_buf: *mut c_char,
    advice_cap: usize,
) -> bool {
    if idx < 0 {
        return false;
    }
    ROLLUP_MISS_TABLE.with(|cell| {
        let tbl = cell.borrow();
        let Some(e) = tbl.get(idx as usize) else {
            return false;
        };
        // SAFETY: output pointers and buffers satisfy caller invariants (null-checked).
        unsafe {
            write_opt(rel_out, e.rel);
            write_opt(table_out, e.table);
            write_opt(fixable_out, e.fixable);
            write_opt(index_only_out, e.index_only);
            write_opt(scans_out, e.scans);
            write_opt(units_out, e.units);
            copy_c_string(&e.slug, opt_slice_mut(slug_buf.cast::<u8>(), slug_cap));
            copy_c_string(
                &e.advice,
                opt_slice_mut(advice_buf.cast::<u8>(), advice_cap),
            );
        }
        true
    })
}
