//! Live C-ABI cutover for `src/col/f1/wbuf/lookup.c`.

use crate::f1::wbuf::core_wbuf::corrupt_index;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::ffi::CItemPointerData;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::pg::INVALID_BLOCK_NUMBER;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::c_host::sift_host_hash_bytes_ext;
use crate::f1::abi::ws::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::f1::common::err_from_buf;
use crate::f1::common::invariant_err;
use crate::f1::common::pg_alloc_aligned as pg_alloc;
use crate::f1::common::pg_realloc;
use crate::f1::core::batch::SiftColRowC;
use crate::f1::core::ctest::SiftColPredC;
use crate::f1::wbuf::core_wbuf::{wbuf_cursor_set, wbuf_payload_key, wbuf_rec_at_impl};
use crate::f1::wbuf::pending::{wbuf_count_rows_impl, wbuf_flush_for_read_impl};
use crate::f1::wbuf::read::{
    cwbuf_next_impl, sift_cwbuf_close, wbuf_get_value_impl, wbuf_open_impl, wbuf_read_lane_impl,
};
use crate::f1::wbuf::{
    PageCursorC, SIFT_COLR_CONT, SIFT_COLR_DELETED, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES,
    SIFT_WBUFPAGE_KEYS, SIFT_WBUFPAGE_KEYUNK, SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT,
    SIFT_WBUFPAGE_SPANS, SiftColPageHeadC, SiftColRecHeadC, SiftLanePageHeadC, SiftSegEntryC,
    WbufKeyC, WbufLaneC, page_data, page_data_mut, r3_b_allocset_cache_try, r3_b_cache_commit_try,
    r3_b_cache_register_lookup, r3_b_cache_tick, r3_b_cpoint_hash, r3_b_lane_bulkdelete_try,
    r3_b_lane_extents_try, r3_b_lane_npages_try, r3_b_lane_verify_try, r3_b_rel_locator, recsize,
    tid_cmp, tid_valid, wbuf_hs,
};
use crate::ffi_guard;
use crate::r3_aex_ffi::sift_cache_delete_context;

const WBUF_CACHE_LEAVES: usize = 16;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct WbufEntC {
    h: u64,
    tid: CItemPointerData,
    next: u32,
}

#[repr(C)]
#[derive(Debug)]
struct WbufLeafC {
    rel: CRelFileLocator,
    seg_gen: u64,
    col: c_int,
    used: u64,
    cx: *mut HostMemCtx,
    pinned: bool,
    lane: [WbufLaneC; SIFT_LANES],
    n: u32,
    cap: u32,
    nbuckets: u32,
    bucket: *mut u32,
    ent: *mut WbufEntC,
    nover: u32,
    capover: u32,
    over: *mut CItemPointerData,
}

struct LookupCache {
    cxt: *mut HostMemCtx,
    leaves: [*mut WbufLeafC; WBUF_CACHE_LEAVES],
}

impl Default for LookupCache {
    fn default() -> Self {
        Self {
            cxt: ptr::null_mut(),
            leaves: [ptr::null_mut(); WBUF_CACHE_LEAVES],
        }
    }
}

thread_local! {
    static LOOKUP_CACHE: RefCell<LookupCache> = RefCell::new(LookupCache::default());
}

unsafe fn leaf_free(lf: *mut WbufLeafC) {
    LOOKUP_CACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        for slot in &mut c.leaves {
            if *slot == lf {
                *slot = ptr::null_mut();
            }
        }
    });
    // SAFETY: deletes PG cache child context owning `lf`.
    unsafe { sift_cache_delete_context((*lf).cx.cast()) };
}

fn leaf_victim() -> *mut WbufLeafC {
    LOOKUP_CACHE.with(|cell| {
        let c = cell.borrow();
        let mut lru: *mut WbufLeafC = ptr::null_mut();
        for &lf in &c.leaves {
            if !lf.is_null() {
                // SAFETY: non-null cached leaf pointer is valid.
                let lfr = unsafe { &*lf };
                if !lfr.pinned
                    && (lru.is_null() || {
                        // SAFETY: `lru` is non-null.
                        lfr.used < unsafe { (*lru).used }
                    })
                {
                    lru = lf;
                }
            }
        }
        lru
    })
}

/// Cache callback: oldest unpinned lookup leaf tick.
#[unsafe(no_mangle)]
pub extern "C" fn r3_b_lookup_cache_oldest(_ctx: *mut c_void) -> u64 {
    let lf = leaf_victim();
    if lf.is_null() {
        u64::MAX
    } else {
        // SAFETY: `lf` is non-null.
        unsafe { (*lf).used }
    }
}

/// Cache callback: evict oldest unpinned lookup leaf.
#[unsafe(no_mangle)]
pub extern "C" fn r3_b_lookup_cache_evict(_ctx: *mut c_void) -> bool {
    let lf = leaf_victim();
    if lf.is_null() {
        return false;
    }
    // SAFETY: `lf` is valid and unpinned.
    unsafe { leaf_free(lf) };
    true
}

#[inline]
unsafe fn leaf_hash(is_str: bool, v: &SiftColValueC) -> u64 {
    if is_str {
        // SAFETY: `v.v` points to `v.len` valid bytes.
        unsafe { sift_host_hash_bytes_ext(v.v as *const u8, v.len as usize, 0) }
    } else {
        // SAFETY: infallible point hash.
        unsafe { r3_b_cpoint_hash(v.v as i64) }
    }
}

unsafe fn leaf_add(lf: &mut WbufLeafC, h: u64, tid: CItemPointerData) -> Result<(), SiftError> {
    if lf.n == lf.cap {
        let grown = 64u32.max(lf.cap * 2);
        let bytes = (grown as usize) * size_of::<WbufEntC>();
        // SAFETY: allocates or regrows `lf.ent` in `lf.cx`.
        lf.ent = if lf.ent.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
            unsafe { pg_alloc(lf.cx, bytes, 8, false)? }.cast()
        } else {
            // SAFETY: `lf.ent` is a valid PG allocation.
            unsafe { pg_realloc(lf.ent.cast(), bytes)? }.cast()
        };
        lf.cap = grown;
    }
    if lf.n >= lf.nbuckets {
        let grown = 64u32.max(lf.nbuckets * 2);
        let bytes = (grown as usize) * size_of::<u32>();
        // SAFETY: allocates or regrows `lf.bucket` in `lf.cx`.
        lf.bucket = if lf.bucket.is_null() {
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `pg_alloc`.
            unsafe { pg_alloc(lf.cx, bytes, 8, true)? }.cast()
        } else {
            // SAFETY: `lf.bucket` is a valid PG allocation.
            let p = unsafe { pg_realloc(lf.bucket.cast(), bytes)? }.cast::<u32>();
            // SAFETY: zeroes rehashed bucket table.
            unsafe { ptr::write_bytes(p, 0, grown as usize) };
            p
        };
        lf.nbuckets = grown;
        let mask = grown - 1;
        for i in 0..lf.n {
            // SAFETY: `i < lf.n <= lf.cap` and `b < grown`.
            unsafe {
                let ent = &mut *lf.ent.add(i as usize);
                let b = (ent.h as u32) & mask;
                ent.next = *lf.bucket.add(b as usize);
                *lf.bucket.add(b as usize) = i + 1;
            }
        }
    }
    let b = ((h as u32) & (lf.nbuckets - 1)) as usize;
    let idx = lf.n as usize;
    // SAFETY: `idx < lf.cap` and `b < lf.nbuckets`.
    unsafe {
        let prev = *lf.bucket.add(b);
        *lf.ent.add(idx) = WbufEntC { h, tid, next: prev };
        lf.n += 1;
        *lf.bucket.add(b) = lf.n;
    }
    Ok(())
}

unsafe fn leaf_get(
    index: *mut c_void,
    entry: &SiftSegEntryC,
    col: c_int,
) -> Result<*mut WbufLeafC, SiftError> {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `index->rd_locator`.
    unsafe { r3_b_rel_locator(index, &mut loc) };

    let need_init = LOOKUP_CACHE.with(|cell| cell.borrow().cxt.is_null());
    if need_init {
        // SAFETY: creates lookup cache context and registers callbacks.
        let cxt = unsafe {
            super::batches::ensure_wbuf_cache_cxt(
                c"sift cache write buffer keys",
                r3_b_cache_register_lookup,
            )?
        };
        LOOKUP_CACHE.with(|cell| cell.borrow_mut().cxt = cxt);
    }

    let mut to_drop = Vec::<*mut WbufLeafC>::new();
    let mut hit: *mut WbufLeafC = ptr::null_mut();
    let mut free_slot: Option<usize> = None;
    let mut lru_slot: Option<usize> = None;
    let mut lru_used: u64 = u64::MAX;

    LOOKUP_CACHE.with(|cell| {
        let c = cell.borrow();
        for (i, &lf) in c.leaves.iter().enumerate() {
            if lf.is_null() {
                free_slot = Some(i);
            } else {
                // SAFETY: `lf` is valid.
                let lfr = unsafe { &*lf };
                if lfr.rel == loc && lfr.seg_gen == entry.seg_gen && lfr.col == col {
                    hit = lf;
                    return;
                }
                if !lfr.pinned && (lru_slot.is_none() || lfr.used < lru_used) {
                    lru_slot = Some(i);
                    lru_used = lfr.used;
                }
            }
        }
        for (i, &lf) in c.leaves.iter().enumerate() {
            if !lf.is_null() {
                // SAFETY: `lf` is valid.
                let lfr = unsafe { &*lf };
                if !lfr.pinned && lfr.rel == loc && lfr.seg_gen < entry.seg_gen {
                    to_drop.push(lf);
                    free_slot = Some(i);
                }
            }
        }
    });

    if !hit.is_null() {
        return Ok(hit);
    }
    for lf in to_drop {
        // SAFETY: `lf` is unpinned.
        unsafe { leaf_free(lf) };
    }
    let slot = if let Some(s) = free_slot {
        s
    } else if let Some(l) = lru_slot {
        let victim = LOOKUP_CACHE.with(|cell| cell.borrow().leaves[l]);
        // SAFETY: `victim` is unpinned.
        unsafe { leaf_free(victim) };
        l
    } else {
        return Err(invariant_err(
            "write buffer lookup: every cached leaf is being read",
        ));
    };

    let parent = LOOKUP_CACHE.with(|cell| cell.borrow().cxt);
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: creates child cache AllocSet via `SIFT_HOST_TRY`.
        unsafe {
            r3_b_allocset_cache_try(
                parent,
                c"sift cache write buffer leaf".as_ptr(),
                &mut cx,
                eb,
            )
        }
    })?;
    // SAFETY: allocates `WbufLeafC` in `cx`.
    let lf = unsafe { pg_alloc(cx, size_of::<WbufLeafC>(), 8, true)? } as *mut WbufLeafC;
    // SAFETY: initializes `lf`.
    unsafe {
        let lfr = &mut *lf;
        lfr.cx = cx;
        lfr.rel = loc;
        lfr.seg_gen = entry.seg_gen;
        lfr.col = col;
        for l in &mut lfr.lane {
            l.blk = INVALID_BLOCK_NUMBER;
        }
    }
    LOOKUP_CACHE.with(|cell| cell.borrow_mut().leaves[slot] = lf);
    Ok(lf)
}

/// Direct C-ABI export of `sift_cwbuf_lookup_forget`.
///
/// # Safety
/// `index` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cwbuf_lookup_forget(index: *mut c_void) {
    let mut loc = CRelFileLocator::default();
    // SAFETY: reads `index->rd_locator`.
    unsafe { r3_b_rel_locator(index, &mut loc) };
    let mut to_drop = Vec::<*mut WbufLeafC>::new();
    LOOKUP_CACHE.with(|cell| {
        let c = cell.borrow();
        for &lf in &c.leaves {
            if !lf.is_null() {
                // SAFETY: `lf` is valid.
                if unsafe { (*lf).rel } == loc {
                    to_drop.push(lf);
                }
            }
        }
    });
    for lf in to_drop {
        // SAFETY: `lf` is valid and unpinned.
        unsafe { leaf_free(lf) };
    }
}

unsafe fn leaf_fill(
    lf: &mut WbufLeafC,
    index: *mut c_void,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
) -> Result<(), SiftError> {
    let tmp = crate::f1::common::allocset_create(ptr::null_mut(), c"sift col write buffer lookup")?;
    // SAFETY: switches into `tmp` and always restores `old` and deletes `tmp`.
    let old = unsafe { sift_r3_mcxt_switch(tmp) };
    let res = (|| -> Result<(), SiftError> {
        // SAFETY: opens write buffer reader in `tmp`.
        let r = unsafe { wbuf_open_impl(index, entry, schema, tmp)? };
        // SAFETY: `schema` is valid.
        let sref = unsafe { &*schema };
        let col = lf.col as usize;
        // SAFETY: `col < sref.ncols`.
        let is_str = unsafe { (*sref.cols.add(col)).store == SIFT_COLS_STR };
        for l in 0..SIFT_LANES {
            // SAFETY: `r` is valid.
            let head = unsafe { (*r).it.head[l] };
            if head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let mut lane_st = lf.lane[l];
            // SAFETY: reads newly appended records of lane `l`.
            let lane_res = unsafe {
                wbuf_read_lane_impl(&mut *r, head, &mut lane_st, |rr, rec| {
                    let mut p = rec.payload;
                    let end = rec.payload.add(rec.len);
                    for id in 0..=col {
                        let def = &*sref.cols.add(id);
                        if def.parent < 0 {
                            p = wbuf_get_value_impl(rr, def, p, end, &mut *rr.val.add(id))?;
                        }
                    }
                    let v = &*rr.val.add(col);
                    if v.overflow {
                        if lf.nover == lf.capover {
                            let new_cap = 16u32.max(lf.capover * 2);
                            let bytes = (new_cap as usize) * size_of::<CItemPointerData>();
                            lf.over = if lf.over.is_null() {
                                pg_alloc(lf.cx, bytes, 8, false)?.cast()
                            } else {
                                pg_realloc(lf.over.cast(), bytes)?.cast()
                            };
                            lf.capover = new_cap;
                        }
                        *lf.over.add(lf.nover as usize) = rec.tid;
                        lf.nover += 1;
                    } else if !v.isnull {
                        leaf_add(lf, leaf_hash(is_str, v), rec.tid)?;
                    }
                    Ok(())
                })
            };
            lf.lane[l] = lane_st;
            lane_res?;
        }
        // SAFETY: closes `r`.
        unsafe { sift_cwbuf_close(r) };
        Ok(())
    })();
    // SAFETY: always restores context and deletes `tmp`.
    unsafe {
        sift_r3_mcxt_switch(old);
        sift_r3_mcxt_delete(tmp);
    }
    res
}

/// C-ABI FFI entrypoint for `sift_cwbuf_lookup`.
///
/// # Safety
/// Caller must pass valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cwbuf_lookup(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    pred: *const SiftColPredC,
    mcxt: *mut HostMemCtx,
    n: *mut u32,
    rows: *mut u64,
    out: *mut *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `entry`, `pred`, `schema` are valid.
        let (eref, pref, sref) = unsafe { (&*entry, &*pred, &*schema) };
        // SAFETY: gets or creates cached lookup leaf.
        let lf = unsafe { leaf_get(index, eref, pref.col)? };
        // SAFETY: pins `lf` during fill & lookup.
        unsafe {
            (*lf).used = r3_b_cache_tick();
            (*lf).pinned = true;
        }
        let res = (|| -> Result<*mut CItemPointerData, SiftError> {
            // SAFETY: populates new records into `lf`.
            unsafe { leaf_fill(&mut *lf, index, eref, schema)? };
            // SAFETY: `lf` is valid.
            let lfr = unsafe { &*lf };
            // SAFETY: `rows` is valid.
            unsafe { *rows = u64::from(lfr.n) + u64::from(lfr.nover) };
            // SAFETY: `pref.col < sref.ncols`.
            let is_str = unsafe { (*sref.cols.add(pref.col as usize)).store == SIFT_COLS_STR };
            let mut tids = Vec::<CItemPointerData>::with_capacity((lfr.nover as usize) + 16);
            for i in 0..(lfr.nover as usize) {
                // SAFETY: `lfr.over` holds `lfr.nover` entries.
                tids.push(unsafe { *lfr.over.add(i) });
            }
            if !lfr.bucket.is_null() {
                let mask = lfr.nbuckets - 1;
                for j in 0..(pref.nvals as usize) {
                    // SAFETY: `pref.vals[j]` is valid.
                    let h = unsafe { leaf_hash(is_str, &*pref.vals.add(j)) };
                    // SAFETY: `h & mask < lfr.nbuckets`.
                    let mut e = unsafe { *lfr.bucket.add(((h as u32) & mask) as usize) };
                    while e != 0 {
                        // SAFETY: `e - 1 < lfr.n`.
                        let ent = unsafe { &*lfr.ent.add((e - 1) as usize) };
                        if ent.h == h {
                            tids.push(ent.tid);
                        }
                        e = ent.next;
                    }
                }
            }
            if tids.len() > 1 {
                tids.sort_by(|&a, &b| tid_cmp(a, b));
                tids.dedup_by(|a, b| tid_cmp(*a, *b).is_eq());
            }
            let m = tids.len();
            // SAFETY: allocates output TID array in `mcxt`.
            let dst = unsafe { pg_alloc(mcxt, m.max(1) * size_of::<CItemPointerData>(), 8, false)? }
                as *mut CItemPointerData;
            if m > 0 {
                // SAFETY: `dst` holds `m` entries.
                unsafe { ptr::copy_nonoverlapping(tids.as_ptr(), dst, m) };
            }
            // SAFETY: `n` is valid.
            unsafe { *n = m as u32 };
            Ok(dst)
        })();
        match res {
            Ok(dst) => {
                // SAFETY: unpins `lf` and checks cache budget.
                unsafe { (*lf).pinned = false };
                let mut keep = true;
                let mut eb = SiftErrBuf::zeroed();
                // SAFETY: commits cache budget via `SIFT_HOST_TRY`.
                let st = unsafe { r3_b_cache_commit_try(&mut keep, &mut eb) };
                if !st.is_ok() {
                    // SAFETY: frees `lf` on error.
                    unsafe { leaf_free(lf) };
                    return Err(err_from_buf(st, &eb));
                }
                if !keep {
                    // SAFETY: evicts `lf` when over budget.
                    unsafe { leaf_free(lf) };
                }
                // SAFETY: `out` is valid.
                unsafe { *out = dst };
                Ok(())
            }
            Err(e) => {
                // SAFETY: drops half-filled `lf` on error.
                unsafe { leaf_free(lf) };
                Err(e)
            }
        }
    })
}

/// Callback invoked from `sift_lane_bulkdelete` via C trampoline to collect live records on a page.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wbuf_collect_rows(
    index: *mut c_void,
    hs: usize,
    page: *mut u8,
    offs: *mut usize,
    tids: *mut CItemPointerData,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut c = PageCursorC {
            index,
            page: ptr::null_mut(),
            hs,
            pos: 0,
            used: 0,
        };
        // SAFETY: sets cursor over `page`.
        unsafe { wbuf_cursor_set(&mut c, page) };
        let mut n: c_int = 0;
        while c.pos < c.used {
            let mut sz = 0usize;
            // SAFETY: validates record header.
            let h = unsafe { &*wbuf_rec_at_impl(&c, &mut sz)? };
            if (h.flags & (SIFT_COLR_CONT | SIFT_COLR_DELETED)) == 0 {
                // SAFETY: `offs` and `tids` hold all records on the page.
                unsafe {
                    *offs.add(n as usize) = c.hs + c.pos;
                    *tids.add(n as usize) = h.tid;
                }
                n += 1;
            }
            c.pos += sz;
        }
        // SAFETY: `n_out` is valid.
        unsafe { *n_out = n };
        Ok(())
    })
}

/// Direct infallible callback for `sift_lane_bulkdelete`: marks a record deleted in place.
///
/// # Safety
/// `page` must be valid and `off` must point to a `SiftColRecHead`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wbuf_flag_row(page: *mut u8, off: usize) {
    // SAFETY: `page_data_mut(page) + off` points to `SiftColRecHeadC`.
    unsafe {
        let h = page_data_mut(page).add(off) as *mut SiftColRecHeadC;
        (*h).flags |= SIFT_COLR_DELETED;
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_bulkdelete`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_cwbuf_bulkdelete(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    stats: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: flushes pending rows before bulkdelete.
        unsafe { wbuf_flush_for_read_impl(index)? };
        // SAFETY: `entry` is valid.
        let hs = wbuf_hs(u16::from(unsafe { (*entry).format }));
        crate::guard::host_try(|eb| {
            // SAFETY: runs lane bulkdelete via `SIFT_HOST_TRY`.
            unsafe {
                r3_b_lane_bulkdelete_try(index, entry, hs, recsize(0), cb, cbstate, stats, out, eb)
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_pages`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_pages(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    n: *mut c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: flushes pending rows.
        unsafe { wbuf_flush_for_read_impl(index)? };
        crate::guard::host_try(|eb| {
            // SAFETY: queries lane extents via `SIFT_HOST_TRY`.
            unsafe { r3_b_lane_extents_try(index, entry, n, out, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_summary`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_summary(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    nrows: *mut u64,
    npages: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: flushes pending rows.
        unsafe { wbuf_flush_for_read_impl(index)? };
        // SAFETY: counts all rows in write buffer.
        let nr = unsafe { wbuf_count_rows_impl(index, &*entry, false)? };
        let mut np: u64 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: reads header page count via `SIFT_HOST_TRY`.
            unsafe { r3_b_lane_npages_try(index, entry, &mut np, eb) }
        })?;
        // SAFETY: `nrows` and `npages` are valid.
        unsafe {
            *nrows = nr;
            *npages = 1 + np;
        }
        Ok(())
    })
}

/// Callback invoked from `sift_lane_verify` via C trampoline to validate one page.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_wbuf_verify_page(
    index: *mut c_void,
    hs: usize,
    schema: *const SiftColSchema,
    page: *mut u8,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut c = PageCursorC {
            index,
            page: ptr::null_mut(),
            hs,
            pos: 0,
            used: 0,
        };
        // SAFETY: sets cursor over `page`.
        unsafe { wbuf_cursor_set(&mut c, page) };
        // SAFETY: reads `SiftLanePageHead` at start of page data.
        let lhead = unsafe { &*(page_data(page) as *const SiftLanePageHeadC) };
        let mut nrecs: u64 = 0;
        let known_flags = SIFT_COLR_DELETED | SIFT_COLR_CONT | SIFT_COLR_XMIN | SIFT_COLR_REF;
        while c.pos < c.used {
            let mut sz = 0usize;
            // SAFETY: validates record header.
            let h = unsafe { &*wbuf_rec_at_impl(&c, &mut sz)? };
            if !tid_valid(h.tid) || (h.flags & !known_flags) != 0 {
                let bno = ((u32::from(h.tid.bi_hi)) << 16) | u32::from(h.tid.bi_lo);
                return Err(corrupt_index(format!(
                    "A write buffer record has tid ({bno},{}) and flags {:x}.",
                    h.tid.ip_posid, h.flags
                )));
            }
            if (h.flags & SIFT_COLR_CONT) == 0 {
                nrecs += 1;
            }
            let check_key = hs == size_of::<SiftColPageHeadC>()
                && (h.flags & (SIFT_COLR_CONT | SIFT_COLR_REF)) == 0
                && (lhead.flags & SIFT_WBUFPAGE_KEYUNK) == 0
                && !((lhead.flags & SIFT_WBUFPAGE_SPANS) != 0 && c.pos + sz == c.used);
            if check_key {
                // SAFETY: `hs == sizeof(SiftColPageHeadC)` guarantees `SiftColPageHeadC` at page start.
                let ph = unsafe { &*(page_data(page) as *const SiftColPageHeadC) };
                let leaf = c_int::from(
                    (ph.lane.flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT,
                ) - 1;
                // SAFETY: `schema` is valid.
                let ncols = unsafe { (*schema).ncols };
                if leaf < 0 || leaf >= ncols {
                    return Err(corrupt_index(format!(
                        "Write buffer block {blk} holds rows and names key leaf {leaf} of {ncols}."
                    )));
                }
                let mut key = WbufKeyC {
                    leaf: -1,
                    has: false,
                    unknown: false,
                    v: 0,
                };
                // SAFETY: `h + 1` holds `h.len` payload bytes.
                unsafe {
                    let pay = (h as *const SiftColRecHeadC).add(1).cast();
                    wbuf_payload_key(schema, leaf, h.flags, pay, h.len as usize, &mut key);
                }
                let has_keys = (ph.lane.flags & SIFT_WBUFPAGE_KEYS) != 0;
                if key.has && (!has_keys || key.v < ph.kmin || key.v > ph.kmax) {
                    let kmin = if has_keys { ph.kmin } else { 0 };
                    let kmax = if has_keys { ph.kmax } else { 0 };
                    return Err(corrupt_index(format!(
                        "Write buffer block {blk} holds a row with key {} and its range is {kmin} to {kmax}.",
                        key.v
                    )));
                }
            }
            c.pos += sz;
        }
        if nrecs != u64::from(lhead.nrecs) {
            return Err(corrupt_index(format!(
                "Write buffer block {blk} holds {nrecs} rows, its header {}.",
                lhead.nrecs
            )));
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint for `sift_cwbuf_verify`.
///
/// # Safety
/// Caller must pass valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cwbuf_verify(
    index: *mut c_void,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: flushes pending rows.
        unsafe { wbuf_flush_for_read_impl(index)? };
        // SAFETY: `entry` is valid.
        let hs = wbuf_hs(u16::from(unsafe { (*entry).format }));
        crate::guard::host_try(|eb| {
            // SAFETY: runs lane verify via `SIFT_HOST_TRY`.
            unsafe { r3_b_lane_verify_try(index, entry, hs, schema, eb) }
        })?;
        // SAFETY: opens reader in CurrentMemoryContext and scans all rows.
        let r = unsafe { wbuf_open_impl(index, &*entry, schema, ptr::null_mut())? };
        let mut live: u64 = 0;
        let res = (|| -> Result<(), SiftError> {
            // SAFETY: zero-init `SiftColRowC`.
            let mut row: SiftColRowC = unsafe { core::mem::zeroed() };
            let mut deleted = false;
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `cwbuf_next_impl`.
            while unsafe { cwbuf_next_impl(&mut *r, &mut row, &mut deleted)? } {
                if !deleted {
                    live += 1;
                }
            }
            Ok(())
        })();
        // SAFETY: closes `r`.
        unsafe { sift_cwbuf_close(r) };
        res?;
        // SAFETY: `out` is valid.
        unsafe { *out = live };
        Ok(())
    })
}
