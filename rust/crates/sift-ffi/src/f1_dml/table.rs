//! C-ABI FFI cutover for Format 1 `sift_table` (`core_pg.c`, `scan_pg.c`, `vac_pg.c`),
//! backed by `#![forbid(unsafe_code)]` `sift-table-f1`.

#[cfg(feature = "host-pg")]
use core::cell::RefCell;
#[cfg(feature = "host-pg")]
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_abi::{SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_f1_store::wire::SIFT_OFFMASK_WORDS;
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_table_f1::relcache::{
    F1AutoDefragTickInput, F1AutoDefragWatermark, F1RelCache, F1RelXactPlan, eval_auto_defrag_tick,
    match_wbuf_gens, plan_append_rec, plan_overflow_write,
};
use sift_table_f1::relcache::{find_page_rec_offset, vers_offmask_rank};

use crate::ffi_guard;
#[cfg(feature = "host-pg")]
use crate::guard::{opt_slice, opt_slice_mut};

/// C-ABI `SiftTblVerPage` matching `src/table/f1/table.h` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblVerPage {
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub first: u32,
    pub _pad: u32,
    pub offmask: [u64; SIFT_OFFMASK_WORDS],
}

const _: () = assert!(size_of::<CSiftTblVerPage>() == 88);
const _: () = assert!(offset_of!(CSiftTblVerPage, xmin) == 0);
const _: () = assert!(offset_of!(CSiftTblVerPage, cmin) == 8);
const _: () = assert!(offset_of!(CSiftTblVerPage, first) == 16);
const _: () = assert!(offset_of!(CSiftTblVerPage, offmask) == 24);

#[cfg(feature = "host-pg")]
#[derive(Default)]
struct F1HostRelCache {
    cache: F1RelCache<usize, usize>,
    drain: F1RelXactPlan<usize, usize>,
}

#[cfg(feature = "host-pg")]
thread_local! {
    static F1_REL_CACHE: RefCell<F1HostRelCache> = RefCell::new(F1HostRelCache::default());
}

// ============================================================================
// 1. Format 1 Relcache & `rd_amcache` retirement state machine (`core_pg.c`)
// ============================================================================

/// Looks up `relid` in the backend Format 1 relation cache, retiring the old
/// context if `rd_amcache` was cleared, the entry was invalidated, or
/// `relnumber` changed.
///
/// # Safety
/// `st_out` must be a valid writable pointer.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_lookup(
    relid: u32,
    relnumber: u32,
    has_amcache: bool,
    tick: u64,
    st_out: *mut *mut c_void,
) -> bool {
    if st_out.is_null() {
        return false;
    }
    let found = F1_REL_CACHE.with(|c| {
        c.borrow_mut()
            .cache
            .lookup_or_retire(relid, relnumber, has_amcache, tick)
    });
    match found {
        Some(addr) => {
            // SAFETY: caller provides writable `st_out`.
            unsafe { *st_out = addr as *mut c_void };
            true
        }
        None => {
            // SAFETY: caller provides writable `st_out`.
            unsafe { *st_out = ptr::null_mut() };
            false
        }
    }
}

/// Installs a newly allocated `(SiftTblRel *, MemoryContext)` pair into the
/// Format 1 relation cache.
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_install(
    relid: u32,
    relnumber: u32,
    tick: u64,
    st: *mut c_void,
    cxt: *mut c_void,
) {
    F1_REL_CACHE.with(|c| {
        c.borrow_mut()
            .cache
            .install(relid, relnumber, tick, st as usize, cxt as usize);
    });
}

/// Marks a cached Format 1 relation entry invalid (e.g. on `TRUNCATE`).
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_mark_invalid(relid: u32) {
    F1_REL_CACHE.with(|c| {
        let _ = c.borrow_mut().cache.mark_invalid(relid);
    });
}

/// Prepares transaction-end retirement and trimming queues.
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_xact_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let plan = h.cache.on_xact_end();
        h.drain.delete_cxts.extend(plan.delete_cxts);
        h.drain.keep_states.extend(plan.keep_states);
    });
}

/// Prepares backend-exit cleanup queue draining all retired and live contexts.
#[cfg(feature = "host-pg")]
pub(crate) fn sift_rs_f1_relcache_exit_begin() {
    F1_REL_CACHE.with(|c| {
        let mut h = c.borrow_mut();
        let cxts = h.cache.drain_all_on_exit();
        h.drain.delete_cxts.extend(cxts);
        h.drain.keep_states.clear();
    });
}

#[cfg(feature = "host-pg")]
#[inline]
unsafe fn write_opt_ptr(next: Option<usize>, out: *mut *mut c_void) -> bool {
    if out.is_null() {
        return false;
    }
    match next {
        Some(addr) => {
            // SAFETY: caller provides writable `out`.
            unsafe { *out = addr as *mut c_void };
            true
        }
        None => false,
    }
}

/// Pops the next context pointer scheduled for `MemoryContextDelete`.
///
/// # Safety
/// `cxt_out` must be a valid writable pointer.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_pop_delete(cxt_out: *mut *mut c_void) -> bool {
    let next = F1_REL_CACHE.with(|c| c.borrow_mut().drain.delete_cxts.pop());
    // SAFETY: caller upholds `cxt_out` contract.
    unsafe { write_opt_ptr(next, cxt_out) }
}

/// Pops the next live `SiftTblRel *` scheduled for transaction-end trimming.
///
/// # Safety
/// `st_out` must be a valid writable pointer.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_pop_keep(st_out: *mut *mut c_void) -> bool {
    let next = F1_REL_CACHE.with(|c| c.borrow_mut().drain.keep_states.pop());
    // SAFETY: caller upholds `st_out` contract.
    unsafe { write_opt_ptr(next, st_out) }
}

/// Returns the oldest evictable cache tick (`u64::MAX` if none).
///
/// # Safety
/// `used_in_xact` must be a valid non-throwing predicate function pointer.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_oldest(
    used_in_xact: Option<unsafe extern "C" fn(u64) -> bool>,
) -> u64 {
    let Some(pred) = used_in_xact else {
        return u64::MAX;
    };
    F1_REL_CACHE.with(|c| {
        // SAFETY: `pred` is a non-throwing PG cache tick check (`sift_cache_used_in_xact`).
        c.borrow()
            .cache
            .oldest_evictable_tick(|t| unsafe { pred(t) })
    })
}

/// Evicts the oldest unused cache entry and writes its `MemoryContext` to `cxt_out`.
///
/// # Safety
/// `used_in_xact` must be a valid non-throwing predicate; `cxt_out` must be writable.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_relcache_evict(
    used_in_xact: Option<unsafe extern "C" fn(u64) -> bool>,
    cxt_out: *mut *mut c_void,
) -> bool {
    if cxt_out.is_null() {
        return false;
    }
    let Some(pred) = used_in_xact else {
        return false;
    };
    let evicted = F1_REL_CACHE.with(|c| {
        // SAFETY: `pred` is a non-throwing PG cache tick check (`sift_cache_used_in_xact`).
        c.borrow_mut().cache.evict_oldest(|t| unsafe { pred(t) })
    });
    match evicted {
        Some(addr) => {
            // SAFETY: caller provides writable `cxt_out`.
            unsafe { *cxt_out = addr as *mut c_void };
            true
        }
        None => false,
    }
}

// ============================================================================
// 2. Write-buffer page_rec, vers rank, directory refresh, overflow & append
// ============================================================================

/// Validates and locates the `SiftTblRec` for TID offset `off` inside an 8 KiB Format 1
/// write-buffer page (`sift_tbl_page_rec` backend).
///
/// # Safety
/// `page` must point to a readable `SIFT_RS_BLCKSZ`-byte page; `rec_out` must be writable;
/// `err` must be null or a valid writable `SiftErrBuf`.
pub unsafe fn sift_rs_f1_tbl_page_rec(
    page: *const u8,
    generation: u64,
    off: u32,
    rec_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if rec_out.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_f1_tbl_page_rec: rec_out must not be null".to_owned(),
            });
        }
        // SAFETY: `rec_out` is valid and writable.
        unsafe { *rec_out = ptr::null() };
        if page.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees `page` points to an 8 KiB PostgreSQL page.
        let pg = unsafe { slice::from_raw_parts(page, SIFT_RS_BLCKSZ) };
        if let Some(byte_off) = find_page_rec_offset(pg, generation, off)? {
            // SAFETY: `find_page_rec_offset` guarantees `byte_off < SIFT_RS_BLCKSZ`.
            unsafe { *rec_out = page.add(byte_off) };
        }
        Ok(())
    })
}

/// Computes `(xmin, cmin)` for 1-based TID offset `off` inside a Format 1 `SiftTblVerPage`
/// (`sift_tbl_vers_rowver` backend).
///
/// # Safety
/// `vp`, `xmin_out`, and `cmin_out` must be valid pointers; when `vp.xmin` is non-null,
/// `vp.xmin` and `vp.cmin` must hold enough entries for the rank of `off`.
pub unsafe fn sift_rs_f1_vers_rowver(
    vp: *const CSiftTblVerPage,
    off: u32,
    xmin_out: *mut u32,
    cmin_out: *mut u32,
) {
    if xmin_out.is_null() || cmin_out.is_null() {
        return;
    }
    // SAFETY: `xmin_out` and `cmin_out` are valid writable pointers.
    unsafe {
        *xmin_out = 0;
        *cmin_out = 0;
    }
    if vp.is_null() {
        return;
    }
    // SAFETY: caller guarantees `vp` is readable.
    let v = unsafe { &*vp };
    if v.xmin.is_null() || v.cmin.is_null() {
        return;
    }
    if let Some(idx) = vers_offmask_rank(&v.offmask, v.first, off) {
        // SAFETY: `vp.xmin` and `vp.cmin` hold entries for every set bit in `offmask`.
        unsafe {
            *xmin_out = *v.xmin.add(idx);
            *cmin_out = *v.cmin.add(idx);
        }
    }
}

/// Matches each `new_gens[i]` against `old_gens[0..nold]`, writing old index or `-1` into
/// `match_out[i]` (`sift_tbl_refresh_full`).
///
/// # Safety
/// Slices must be valid for their declared lengths when non-empty.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_match_wbuf_gens(
    old_gens: *const u64,
    nold: usize,
    new_gens: *const u64,
    nnew: usize,
    match_out: *mut i32,
) {
    // SAFETY: null-safe slice conversion guarded by caller lengths.
    let old_s = unsafe { opt_slice(old_gens, nold) };
    // SAFETY: null-safe slice conversion guarded by caller lengths.
    let new_s = unsafe { opt_slice(new_gens, nnew) };
    // SAFETY: null-safe mutable slice conversion guarded by caller length.
    let out_s = unsafe { opt_slice_mut(match_out, nnew) };
    if out_s.len() < new_s.len() {
        return;
    }
    let matched = match_wbuf_gens(old_s, new_s);
    out_s[..matched.len()].copy_from_slice(&matched);
}

/// Plans overflow page count and wide-row classification (`write_overflow`).
///
/// # Safety
/// `npg_out` and `wide_out` must be valid writable pointers.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_plan_overflow(
    tuple_len: u32,
    ovf_payload: u32,
    wbuf_vcap: u32,
    npg_out: *mut u32,
    wide_out: *mut bool,
) {
    let plan = plan_overflow_write(tuple_len, ovf_payload.max(1), wbuf_vcap);
    if !npg_out.is_null() {
        // SAFETY: caller provides writable `npg_out`.
        unsafe { *npg_out = plan.npg };
    }
    if !wide_out.is_null() {
        // SAFETY: caller provides writable `wide_out`.
        unsafe { *wide_out = plan.wide };
    }
}

/// Plans `SiftTblRec` flags, inline length, and aligned byte size (`sift_tbl_append`).
///
/// # Safety
/// Output pointers must be null or valid writable pointers.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_plan_append_rec(
    tuple_len: u32,
    token: u32,
    flags_out: *mut u16,
    inline_len_out: *mut u16,
    need_out: *mut usize,
) {
    let plan = plan_append_rec(tuple_len, token);
    if !flags_out.is_null() {
        // SAFETY: caller provides writable `flags_out`.
        unsafe { *flags_out = plan.flags };
    }
    if !inline_len_out.is_null() {
        // SAFETY: caller provides writable `inline_len_out`.
        unsafe { *inline_len_out = plan.inline_len };
    }
    if !need_out.is_null() {
        // SAFETY: caller provides writable `need_out`.
        unsafe { *need_out = plan.need };
    }
}

// ============================================================================
// 4. Vacuum / auto-defrag / cluster-copy helpers (`vac_pg.c`)
// ============================================================================

/// Evaluates `sift_tbl_auto_defrag_tick` watermarks and returns whether background
/// maintenance should be requested.
///
/// # Safety
/// `wm_tombs`, `wm_free`, and `wm_vblock` must be valid writable pointers.
#[cfg(feature = "host-pg")]
pub(crate) unsafe fn sift_rs_f1_auto_defrag_eval(
    wm_tombs: *mut u64,
    wm_free: *mut i64,
    wm_vblock: *mut u64,
    next_vblock: u64,
    entries: u64,
    tombs: u64,
    scans: u64,
    nblocks: u32,
    free_blocks: i64,
    free_pct: i32,
    tomb_pressure: bool,
    dead_over: bool,
    space_worth: bool,
) -> bool {
    if wm_tombs.is_null() || wm_free.is_null() || wm_vblock.is_null() {
        return false;
    }
    // SAFETY: caller provides valid readable/writable watermark pointers.
    let prev = unsafe {
        F1AutoDefragWatermark {
            defrag_tombs: *wm_tombs,
            defrag_scans: 0,
            defrag_free: *wm_free,
            defrag_vblock: *wm_vblock,
        }
    };
    let out = eval_auto_defrag_tick(
        prev,
        F1AutoDefragTickInput {
            next_vblock,
            entries,
            tombs,
            scans,
            nblocks,
            free_blocks,
            free_pct,
            tomb_pressure,
            dead_over,
            space_worth,
        },
    );
    // SAFETY: caller provides writable watermark pointers.
    unsafe {
        *wm_tombs = out.watermark.defrag_tombs;
        *wm_free = out.watermark.defrag_free;
        *wm_vblock = out.watermark.defrag_vblock;
    }
    out.request_maint
}
