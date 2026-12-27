//! Live C-ABI cutover for `src/col/f1/wbuf/lookup.c`.

use crate::common::host_out;
use crate::wbuf::core_wbuf::corrupt_index;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::ws::{sift_r3_mcxt_delete, sift_r3_mcxt_switch};
use crate::c_host::sift_host_hash_bytes_ext;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::pg_realloc;
use crate::common::{err_from_buf, invariant_err};
use crate::core::batch::SiftColRowC;
use crate::core::ctest::SiftColPredC;
use crate::host::sift_cache_delete_context;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::core_wbuf::{wbuf_cursor_set, wbuf_payload_key, wbuf_rec_at_impl};
use crate::wbuf::pending::{wbuf_count_rows_impl, wbuf_flush_for_read_impl};
use crate::wbuf::read::{
    cwbuf_next_impl, sift_cwbuf_close, wbuf_get_value_impl, wbuf_open_impl, wbuf_read_lane_impl,
};
use crate::wbuf::{
    PageCursorC, SIFT_COLR_CONT, SIFT_COLR_DELETED, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES,
    SIFT_WBUFPAGE_KEYS, SIFT_WBUFPAGE_KEYUNK, SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT,
    SIFT_WBUFPAGE_SPANS, SiftColPageHeadC, SiftColRecHeadC, SiftLanePageHeadC, SiftSegEntryC,
    WbufKeyC, WbufLaneC, allocset_cache_try, cache_commit_try, cache_register_lookup,
    lane_bulkdelete_try, lane_extents_try, lane_npages_try, lane_verify_try, page_data,
    page_data_mut, recsize, rel_locator, tid_cmp, tid_valid, wbuf_hs,
};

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
    unsafe { sift_cache_delete_context((*lf).cx) };
}

fn leaf_victim() -> *mut WbufLeafC {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        LOOKUP_CACHE.with(|cell| {
            let c = cell.borrow();
            let mut lru: *mut WbufLeafC = ptr::null_mut();
            for &lf in &c.leaves {
                if !lf.is_null() {
                    let lfr = &*lf;
                    if !lfr.pinned && (lru.is_null() || { lfr.used < (*lru).used }) {
                        lru = lf;
                    }
                }
            }
            lru
        })
    }
}

/// Cache callback: oldest unpinned lookup leaf tick.
#[unsafe(export_name = "sift_rs_f1_wbuf_lookup_cache_oldest")]
pub extern "C" fn lookup_cache_oldest(_ctx: *mut c_void) -> u64 {
    let lf = leaf_victim();
    if lf.is_null() {
        u64::MAX
    } else {
        // SAFETY: `lf` is non-null.
        unsafe { (*lf).used }
    }
}

/// Cache callback: evict oldest unpinned lookup leaf.
#[unsafe(export_name = "sift_rs_f1_wbuf_lookup_cache_evict")]
pub extern "C" fn lookup_cache_evict(_ctx: *mut c_void) -> bool {
    let lf = leaf_victim();
    if lf.is_null() {
        return false;
    }
    // SAFETY: `lf` is valid and unpinned.
    unsafe { leaf_free(lf) };
    true
}

#[inline]
fn leaf_hash(is_str: bool, v: &SiftColValueC) -> u64 {
    if is_str {
        // SAFETY: `v.v` points to `v.len` valid bytes.
        unsafe { sift_host_hash_bytes_ext(v.v as *const u8, v.len as usize, 0) }
    } else {
        crate::table::col::point::sift_cpoint_hash(v.v as i64)
    }
}

fn leaf_add(lf: &mut WbufLeafC, h: u64, tid: CItemPointerData) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if lf.n == lf.cap {
            let grown = 64u32.max(lf.cap * 2);
            let bytes = (grown as usize) * size_of::<WbufEntC>();
            lf.ent = if lf.ent.is_null() {
                pg_alloc(lf.cx, bytes, 8, false)?.cast()
            } else {
                pg_realloc(lf.ent.cast(), bytes)?.cast()
            };
            lf.cap = grown;
        }
        if lf.n >= lf.nbuckets {
            let grown = 64u32.max(lf.nbuckets * 2);
            let bytes = (grown as usize) * size_of::<u32>();
            lf.bucket = if lf.bucket.is_null() {
                pg_alloc(lf.cx, bytes, 8, true)?.cast()
            } else {
                let p = pg_realloc(lf.bucket.cast(), bytes)?.cast::<u32>();
                ptr::write_bytes(p, 0, grown as usize);
                p
            };
            lf.nbuckets = grown;
            let mask = grown - 1;
            for i in 0..lf.n {
                {
                    let ent = &mut *lf.ent.add(i as usize);
                    let b = (ent.h as u32) & mask;
                    ent.next = *lf.bucket.add(b as usize);
                    *lf.bucket.add(b as usize) = i + 1;
                }
            }
        }
        let b = ((h as u32) & (lf.nbuckets - 1)) as usize;
        let idx = lf.n as usize;

        let prev = *lf.bucket.add(b);
        *lf.ent.add(idx) = WbufEntC { h, tid, next: prev };
        lf.n += 1;
        *lf.bucket.add(b) = lf.n;

        Ok(())
    }
}

unsafe fn leaf_get(
    index: *mut HostRel,
    entry: &SiftSegEntryC,
    col: c_int,
) -> Result<*mut WbufLeafC, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut loc = CRelFileLocator::default();
        rel_locator(index.cast(), &mut loc);

        let need_init = LOOKUP_CACHE.with(|cell| cell.borrow().cxt.is_null());
        if need_init {
            let cxt = super::batches::ensure_wbuf_cache_cxt(
                c"sift cache write buffer keys",
                cache_register_lookup,
            )?;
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
                    let lfr = &*lf;
                    if lfr.rel == loc && lfr.seg_gen == entry.r#gen && lfr.col == col {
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
                    let lfr = &*lf;
                    if !lfr.pinned && lfr.rel == loc && lfr.seg_gen < entry.r#gen {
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
            leaf_free(lf);
        }
        let slot = if let Some(s) = free_slot {
            s
        } else if let Some(l) = lru_slot {
            let victim = LOOKUP_CACHE.with(|cell| cell.borrow().leaves[l]);
            leaf_free(victim);
            l
        } else {
            return Err(invariant_err(
                "write buffer lookup: every cached leaf is being read",
            ));
        };

        let parent = LOOKUP_CACHE.with(|cell| cell.borrow().cxt);
        let cx: *mut HostMemCtx = host_out(ptr::null_mut(), |output, err| {
            allocset_cache_try(
                parent,
                c"sift cache write buffer leaf".as_ptr(),
                output,
                err,
            )
        })?;
        let lf = pg_alloc(cx, size_of::<WbufLeafC>(), 8, true)? as *mut WbufLeafC;
        {
            let lfr = &mut *lf;
            lfr.cx = cx;
            lfr.rel = loc;
            lfr.seg_gen = entry.r#gen;
            lfr.col = col;
            for l in &mut lfr.lane {
                l.blk = INVALID_BLOCK_NUMBER;
            }
        }
        LOOKUP_CACHE.with(|cell| cell.borrow_mut().leaves[slot] = lf);
        Ok(lf)
    }
}

/// Direct C-ABI export of `sift_cwbuf_lookup_forget`.
///
/// # Safety
/// `index` must be a valid PostgreSQL `Relation`.
pub unsafe fn sift_cwbuf_lookup_forget(index: *mut HostRel) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut loc = CRelFileLocator::default();
        rel_locator(index.cast(), &mut loc);
        let mut to_drop = Vec::<*mut WbufLeafC>::new();
        LOOKUP_CACHE.with(|cell| {
            let c = cell.borrow();
            for &lf in &c.leaves {
                if !lf.is_null() {
                    if (*lf).rel == loc {
                        to_drop.push(lf);
                    }
                }
            }
        });
        for lf in to_drop {
            leaf_free(lf);
        }
    }
}

unsafe fn leaf_fill(
    lf: &mut WbufLeafC,
    index: *mut HostRel,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let tmp = crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer lookup")?;
        let old = sift_r3_mcxt_switch(tmp);
        let res = (|| -> Result<(), SiftError> {
            let r = wbuf_open_impl(index, entry, schema, tmp)?;
            let sref = &*schema;
            let col = lf.col as usize;
            let is_str = (*sref.cols.add(col)).store == SIFT_COLS_STR;
            for l in 0..SIFT_LANES {
                let head = (*r).it.head[l];
                if head == INVALID_BLOCK_NUMBER {
                    continue;
                }
                let mut lane_st = lf.lane[l];
                let lane_res = wbuf_read_lane_impl(&mut *r, head, &mut lane_st, |rr, rec| {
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
                });
                lf.lane[l] = lane_st;
                lane_res?;
            }
            sift_cwbuf_close(r);
            Ok(())
        })();

        sift_r3_mcxt_switch(old);
        sift_r3_mcxt_delete(tmp);

        res
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_lookup`.
///
/// # Safety
/// Caller must pass valid pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cwbuf_lookup(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    pred: *const SiftColPredC,
    mcxt: *mut HostMemCtx,
    n: &mut u32,
    rows: &mut u64,
    out: &mut *mut CItemPointerData,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (eref, pref, sref) = (&*entry, &*pred, &*schema);
        let lf = leaf_get(index, eref, pref.col)?;

        (*lf).used = crate::host::sift_cache_tick();
        (*lf).pinned = true;

        let res = (|| -> Result<*mut CItemPointerData, SiftError> {
            leaf_fill(&mut *lf, index, eref, schema)?;
            let lfr = &*lf;
            *rows = u64::from(lfr.n) + u64::from(lfr.nover);
            let is_str = (*sref.cols.add(pref.col as usize)).store == SIFT_COLS_STR;
            let mut tids = Vec::<CItemPointerData>::with_capacity((lfr.nover as usize) + 16);
            for i in 0..(lfr.nover as usize) {
                tids.push(*lfr.over.add(i));
            }
            if !lfr.bucket.is_null() {
                let mask = lfr.nbuckets - 1;
                for j in 0..(pref.nvals as usize) {
                    let h = leaf_hash(is_str, &*pref.vals.add(j));
                    let mut e = *lfr.bucket.add(((h as u32) & mask) as usize);
                    while e != 0 {
                        let ent = &*lfr.ent.add((e - 1) as usize);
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
            let dst = pg_alloc(mcxt, m.max(1) * size_of::<CItemPointerData>(), 8, false)?
                as *mut CItemPointerData;
            if m > 0 {
                ptr::copy_nonoverlapping(tids.as_ptr(), dst, m);
            }
            *n = m as u32;
            Ok(dst)
        })();
        match res {
            Ok(dst) => {
                (*lf).pinned = false;
                let mut keep = true;
                let mut eb = SiftErrBuf::zeroed();
                let st = cache_commit_try(&mut keep, &mut eb);
                if !st.is_ok() {
                    leaf_free(lf);
                    return Err(err_from_buf(st, &eb));
                }
                if !keep {
                    leaf_free(lf);
                }
                *out = dst;
                Ok(())
            }
            Err(e) => {
                leaf_free(lf);
                Err(e)
            }
        }
    }
}

/// Callback invoked from `sift_lane_bulkdelete` via C trampoline to collect live records on a page.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_wbuf_collect_rows(
    index: *mut HostRel,
    hs: usize,
    page: *mut u8,
    offs: *mut usize,
    tids: *mut CItemPointerData,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut c = PageCursorC {
            index,
            page: ptr::null_mut(),
            hs,
            pos: 0,
            used: 0,
        };
        wbuf_cursor_set(&mut c, page);
        let mut n: c_int = 0;
        while c.pos < c.used {
            let mut sz = 0usize;
            let h = &*wbuf_rec_at_impl(&c, &mut sz)?;
            if (h.flags & (SIFT_COLR_CONT | SIFT_COLR_DELETED)) == 0 {
                *offs.add(n as usize) = c.hs + c.pos;
                *tids.add(n as usize) = h.tid;

                n += 1;
            }
            c.pos += sz;
        }
        *n_out = n;
        Ok(())
    }
}

/// Direct infallible callback for `sift_lane_bulkdelete`: marks a record deleted in place.
///
/// # Safety
/// `page` must be valid and `off` must point to a `SiftColRecHead`.
pub unsafe fn sift_rs_wbuf_flag_row(page: *mut u8, off: usize) {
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
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cwbuf_bulkdelete(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    stats: *mut c_void,
    out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _f = || {
            wbuf_flush_for_read_impl(index)?;
            let hs = wbuf_hs(u16::from((*entry).format));

            sift_pg_base::host_result!(lane_bulkdelete_try(
                index,
                entry,
                hs,
                recsize(0),
                cb,
                cbstate,
                stats,
                out
            ))?;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_pages`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_pages(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    n: *mut c_int,
    out: *mut *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: flushes pending rows.
    unsafe { wbuf_flush_for_read_impl(index)? };
    // SAFETY: queries lane extents via `SIFT_HOST_TRY`.
    unsafe { host_result!(lane_extents_try(index, entry, n, out)) }?;
    Ok(())
}

/// C-ABI FFI entrypoint for `sift_cwbuf_summary`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_summary(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    nrows: *mut u64,
    npages: *mut u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        wbuf_flush_for_read_impl(index)?;
        let nr = wbuf_count_rows_impl(index, &*entry, false)?;
        let np: u64 = host_out(0, |output, err| lane_npages_try(index, entry, output, err))?;

        *nrows = nr;
        *npages = 1 + np;

        Ok(())
    }
}

/// Callback invoked from `sift_lane_verify` via C trampoline to validate one page.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_wbuf_verify_page(
    index: *mut HostRel,
    hs: usize,
    schema: *const SiftColSchema,
    page: *mut u8,
    blk: u32,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut c = PageCursorC {
            index,
            page: ptr::null_mut(),
            hs,
            pos: 0,
            used: 0,
        };
        wbuf_cursor_set(&mut c, page);
        let lhead = &*(page_data(page) as *const SiftLanePageHeadC);
        let mut nrecs: u64 = 0;
        let known_flags = SIFT_COLR_DELETED | SIFT_COLR_CONT | SIFT_COLR_XMIN | SIFT_COLR_REF;
        while c.pos < c.used {
            let mut sz = 0usize;
            let h = &*wbuf_rec_at_impl(&c, &mut sz)?;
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
                let ph = &*(page_data(page) as *const SiftColPageHeadC);
                let leaf = c_int::from(
                    (ph.lane.flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT,
                ) - 1;
                let ncols = (*schema).ncols;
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

                let pay = (h as *const SiftColRecHeadC).add(1).cast();
                wbuf_payload_key(schema, leaf, h.flags, pay, h.len as usize, &mut key);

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
    }
}

/// C-ABI FFI entrypoint for `sift_cwbuf_verify`.
///
/// # Safety
/// Caller must pass valid pointers.
pub unsafe fn sift_rs_cwbuf_verify(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    out: &mut u64,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        wbuf_flush_for_read_impl(index)?;
        let hs = wbuf_hs(u16::from((*entry).format));
        host_result!(lane_verify_try(index, entry, hs, schema))?;
        let r = wbuf_open_impl(index, &*entry, schema, ptr::null_mut())?;
        let mut live: u64 = 0;
        let res = (|| -> Result<(), SiftError> {
            let mut row: SiftColRowC = core::mem::zeroed();
            let mut deleted = false;
            while cwbuf_next_impl(&mut *r, &mut row, &mut deleted)? {
                if !deleted {
                    live += 1;
                }
            }
            Ok(())
        })();
        sift_cwbuf_close(r);
        res?;
        *out = live;
        Ok(())
    }
}
