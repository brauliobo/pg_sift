use crate::common::invariant_err;
use crate::common::{pg_alloc_aligned as pg_alloc, pg_realloc};
use crate::core::batch::SiftColRowC;
use crate::core::ctest::SiftColPredC;
use crate::host::sift_cache_delete_context;
use crate::table::col::api::SiftColSchema;
use crate::table::col::dict::SiftColValueC;
use crate::wbuf::core_wbuf::{corrupt_index, wbuf_payload_key};
use crate::wbuf::pending::{wbuf_count_rows_impl, wbuf_flush_for_read_impl};
use crate::wbuf::read::{cwbuf_next_impl, wbuf_get_value_impl, wbuf_open_impl, wbuf_read_lane_impl};
use crate::wbuf::{
    PageCursor, SIFT_COLR_CONT, SIFT_COLR_DELETED, SIFT_COLR_REF, SIFT_COLR_XMIN, SIFT_LANES, SIFT_PAGE_DATA_OFFSET,
    SIFT_WBUFPAGE_KEYS, SIFT_WBUFPAGE_KEYUNK, SIFT_WBUFPAGE_LEAF_MASK, SIFT_WBUFPAGE_LEAF_SHIFT, SIFT_WBUFPAGE_SPANS,
    SiftColPageHeadC, SiftColRecHeadC, SiftSegEntryC, WbufLaneC, allocset_cache_try, cache_commit_try,
    cache_register_lookup, col_page_head, lane_bulkdelete_try, lane_extents_try, lane_npages_try, lane_page_head,
    lane_verify_try, tid_cmp, tid_valid, wbuf_hs,
};
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr::{self, NonNull};
use sift_abi::bytes::{PageBytes, put_u16_at, u16_at};
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_base::zero::FromZeros;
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
    leaves: [Option<NonNull<WbufLeafC>>; WBUF_CACHE_LEAVES],
}
impl Default for LookupCache {
    fn default() -> Self {
        Self { cxt: ptr::null_mut(), leaves: [None; WBUF_CACHE_LEAVES] }
    }
}
sift_pg_base::pg_backend_local! {
    static LOOKUP_CACHE: RefCell<LookupCache> = RefCell::new(LookupCache::default());
}
fn leaf_free(lf: NonNull<WbufLeafC>) {
    LOOKUP_CACHE.with(|cell| {
        for slot in &mut cell.borrow_mut().leaves {
            if *slot == Some(lf) {
                *slot = None;
            }
        }
    });
    unsafe { sift_cache_delete_context((*lf.as_ptr()).cx) };
}
fn leaf_victim() -> Option<NonNull<WbufLeafC>> {
    LOOKUP_CACHE.with(|cell| {
        let c = cell.borrow();
        let mut lru: Option<NonNull<WbufLeafC>> = None;
        unsafe {
            for &opt in &c.leaves {
                let Some(lf) = opt else { continue };
                let lfr = lf.as_ref();
                if !lfr.pinned && lru.is_none_or(|cur| lfr.used < cur.as_ref().used) {
                    lru = Some(lf);
                }
            }
        }
        lru
    })
}
#[unsafe(export_name = "sift_rs_f1_wbuf_lookup_cache_oldest")]
pub extern "C" fn lookup_cache_oldest(_ctx: *mut c_void) -> u64 {
    leaf_victim().map_or(u64::MAX, |lf| unsafe { lf.as_ref().used })
}
#[unsafe(export_name = "sift_rs_f1_wbuf_lookup_cache_evict")]
pub extern "C" fn lookup_cache_evict(_ctx: *mut c_void) -> bool {
    let Some(lf) = leaf_victim() else {
        return false;
    };
    leaf_free(lf);
    true
}
#[inline]
fn leaf_hash(is_str: bool, v: &SiftColValueC) -> u64 {
    if is_str {
        unsafe { hash_bytes_seeded(opt_slice(v.v as *const u8, v.len as usize), 0) }
    } else {
        crate::table::col::point::sift_cpoint_hash(v.v as i64)
    }
}
fn leaf_add(lf: &mut WbufLeafC, h: u64, tid: CItemPointerData) -> Result<(), SiftError> {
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
                sift_pg_base::zero::zero_slice(p, grown as usize);
                p
            };
            lf.nbuckets = grown;
            let mask = grown - 1;
            for i in 0..lf.n {
                let ent = &mut *lf.ent.add(i as usize);
                let b = ((ent.h as u32) & mask) as usize;
                ent.next = *lf.bucket.add(b);
                *lf.bucket.add(b) = i + 1;
            }
        }
        let b = ((h as u32) & (lf.nbuckets - 1)) as usize;
        let prev = *lf.bucket.add(b);
        *lf.ent.add(lf.n as usize) = WbufEntC { h, tid, next: prev };
        lf.n += 1;
        *lf.bucket.add(b) = lf.n;
        Ok(())
    }
}
fn leaf_get(index: &HostRel, entry: &SiftSegEntryC, col: c_int) -> Result<NonNull<WbufLeafC>, SiftError> {
    unsafe {
        let loc = index.locator();
        if LOOKUP_CACHE.with(|cell| cell.borrow().cxt.is_null()) {
            let cxt = super::batches::ensure_wbuf_cache_cxt(c"sift cache write buffer keys", cache_register_lookup)?;
            LOOKUP_CACHE.with(|cell| cell.borrow_mut().cxt = cxt);
        }
        let (mut to_drop, mut hit, mut free_slot, mut lru_slot, mut lru_used) =
            (Vec::new(), None, None, None, u64::MAX);
        LOOKUP_CACHE.with(|cell| {
            let c = cell.borrow();
            for (i, &opt) in c.leaves.iter().enumerate() {
                let Some(lf) = opt else {
                    free_slot = Some(i);
                    continue;
                };
                let lfr = lf.as_ref();
                if lfr.rel == loc && lfr.seg_gen == entry.r#gen && lfr.col == col {
                    hit = Some(lf);
                    return;
                }
                if !lfr.pinned && (lru_slot.is_none() || lfr.used < lru_used) {
                    lru_slot = Some(i);
                    lru_used = lfr.used;
                }
            }
            for (i, &opt) in c.leaves.iter().enumerate() {
                if let Some(lf) = opt {
                    let lfr = lf.as_ref();
                    if !lfr.pinned && lfr.rel == loc && lfr.seg_gen < entry.r#gen {
                        to_drop.push(lf);
                        free_slot = Some(i);
                    }
                }
            }
        });
        if let Some(lf) = hit {
            return Ok(lf);
        }
        for lf in to_drop {
            leaf_free(lf);
        }
        let slot = if let Some(s) = free_slot {
            s
        } else if let Some(l) = lru_slot {
            if let Some(victim) = LOOKUP_CACHE.with(|cell| cell.borrow().leaves[l]) {
                leaf_free(victim);
            }
            l
        } else {
            return Err(invariant_err("write buffer lookup: every cached leaf is being read"));
        };
        let parent = LOOKUP_CACHE.with(|cell| cell.borrow().cxt);
        let cx = allocset_cache_try(sift_pg_base::pg::context(parent), c"sift cache write buffer leaf")?;
        let ptr_lf = pg_alloc(cx, size_of::<WbufLeafC>(), 8, true)? as *mut WbufLeafC;
        let lfr = &mut *ptr_lf;
        lfr.cx = cx;
        lfr.rel = loc;
        lfr.seg_gen = entry.r#gen;
        lfr.col = col;
        for l in &mut lfr.lane {
            l.blk = INVALID_BLOCK_NUMBER;
        }
        let lf = NonNull::new_unchecked(ptr_lf);
        LOOKUP_CACHE.with(|cell| cell.borrow_mut().leaves[slot] = Some(lf));
        Ok(lf)
    }
}
pub unsafe fn sift_cwbuf_lookup_forget(index: Option<&HostRel>) {
    let to_drop: Vec<_> = unsafe {
        let Some(idx) = index else { return };
        let loc = idx.locator();
        LOOKUP_CACHE
            .with(|cell| cell.borrow().leaves.iter().flatten().copied().filter(|&lf| lf.as_ref().rel == loc).collect())
    };
    for lf in to_drop {
        leaf_free(lf);
    }
}
fn leaf_fill(
    lf: &mut WbufLeafC,
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
) -> Result<(), SiftError> {
    let tmp_raw = crate::common::allocset_create(ptr::null_mut(), c"sift col write buffer lookup")?;
    unsafe {
        let _tmp = PgMemCtx::from_owned(tmp_raw);
        let _old_mcxt = PgMcxtGuard::switch(tmp_raw);
        let mut r = wbuf_open_impl(index, entry, schema, tmp_raw.as_ref())?;
        let col = lf.col as usize;
        let cols = schema.cols();
        let is_str = cols[col].store == SIFT_COLS_STR;
        for l in 0..SIFT_LANES {
            let head = r.it.heads()[l];
            if head == INVALID_BLOCK_NUMBER {
                continue;
            }
            let mut lane_st = lf.lane[l];
            let lane_res = wbuf_read_lane_impl(&mut r, head, &mut lane_st, None, |rr, rec| {
                let mut p = rec.payload;
                let mut v = FromZeros::new_zeroed();
                for def in &cols[..=col] {
                    if def.parent < 0 {
                        p = wbuf_get_value_impl(rr, def, p, &mut v)?;
                    }
                }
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
                    leaf_add(lf, leaf_hash(is_str, &v), rec.tid)?;
                }
                Ok(())
            });
            lf.lane[l] = lane_st;
            lane_res?;
        }
        Ok(())
    }
}
fn cwbuf_lookup_ref(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    pred: &SiftColPredC,
    mcxt: Option<&HostMemCtx>,
) -> Result<(*mut CItemPointerData, u32, u64), SiftError> {
    let lf = leaf_get(index, entry, pred.col)?;
    unsafe {
        let lfr = &mut *lf.as_ptr();
        lfr.used = crate::host::sift_cache_tick();
        lfr.pinned = true;
        let res = (|| -> Result<(*mut CItemPointerData, u32, u64), SiftError> {
            leaf_fill(lfr, index, entry, schema)?;
            let rows = u64::from(lfr.n) + u64::from(lfr.nover);
            let cols = schema.cols();
            let is_str = cols[pred.col as usize].store == SIFT_COLS_STR;
            let mut tids = Vec::<CItemPointerData>::with_capacity((lfr.nover as usize) + 16);
            tids.extend_from_slice(opt_slice(lfr.over, lfr.nover as usize));
            if !lfr.bucket.is_null() {
                let mask = lfr.nbuckets - 1;
                let buckets = opt_slice(lfr.bucket, lfr.nbuckets as usize);
                let ents = opt_slice(lfr.ent, lfr.n as usize);
                let pvals = opt_slice(pred.vals, pred.nvals.max(0) as usize);
                for pv in pvals {
                    let h = leaf_hash(is_str, pv);
                    let mut e = buckets[((h as u32) & mask) as usize];
                    while e != 0 {
                        let ent = &ents[(e - 1) as usize];
                        if ent.h == h {
                            tids.push(ent.tid);
                        }
                        e = ent.next;
                    }
                }
            }
            if tids.len() > 1 {
                sift_host::sort::sort_by(&mut tids[..], &mut |&a, &b| tid_cmp(a, b));
                tids.dedup_by(|a, b| tid_cmp(*a, *b).is_eq());
            }
            let m = tids.len();
            let mcxt_p = mcxt.map_or(ptr::null_mut(), HostMemCtx::as_ptr);
            let dst = pg_alloc(mcxt_p, m.max(1) * size_of::<CItemPointerData>(), 8, false)? as *mut CItemPointerData;
            if m > 0 {
                sift_pg_base::guard::copy_opt(tids.as_ptr(), dst, m);
            }
            Ok((dst, m as u32, rows))
        })();
        match res {
            Ok(got) => {
                lfr.pinned = false;
                match cache_commit_try() {
                    Ok(true) => Ok(got),
                    Ok(false) => {
                        leaf_free(lf);
                        Ok(got)
                    }
                    Err(e) => {
                        leaf_free(lf);
                        Err(e)
                    }
                }
            }
            Err(e) => {
                leaf_free(lf);
                Err(e)
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_cwbuf_lookup(
    index: Option<&HostRel>,
    entry: &SiftSegEntryC,
    schema: *const SiftColSchema,
    pred: &SiftColPredC,
    mcxt: Option<&HostMemCtx>,
    n: &mut u32,
    rows: &mut u64,
    out: &mut *mut CItemPointerData,
) -> Result<(), SiftError> {
    let (idx, sref, cx) = unsafe {
        (
            index.ok_or_else(|| SiftError::invalid("null index"))?,
            schema.as_ref().ok_or_else(|| SiftError::invalid("null schema"))?,
            mcxt,
        )
    };
    let (dst, m, r) = cwbuf_lookup_ref(idx, entry, sref, pred, cx)?;
    *n = m;
    *rows = r;
    *out = dst;
    Ok(())
}
pub(crate) fn sift_rs_wbuf_collect_rows(
    hs: usize,
    page: &PageBytes,
    rows: &mut Vec<(usize, CItemPointerData)>,
) -> Result<(), SiftError> {
    let mut c = PageCursor::new(page, hs);
    while c.pos < c.used() {
        let (h, _, at) = c.next_rec()?;
        if (h.flags & (SIFT_COLR_CONT | SIFT_COLR_DELETED)) == 0 {
            rows.push((hs + at, h.tid));
        }
    }
    Ok(())
}
pub(crate) fn sift_rs_wbuf_flag_row(page: &mut PageBytes, off: usize) {
    let at = SIFT_PAGE_DATA_OFFSET + off + core::mem::offset_of!(SiftColRecHeadC, flags);
    let flags = u16_at(page, at) | SIFT_COLR_DELETED;
    put_u16_at(page, at, flags);
}
pub unsafe fn sift_rs_cwbuf_bulkdelete(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    cbstate: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    out: *mut i64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            wbuf_flush_for_read_impl(&*index)?;
            let hs = wbuf_hs(u16::from((*entry).format));
            sift_pg_base::guard::write_opt(
                out,
                lane_bulkdelete_try(&*index, &*entry, hs, crate::bm25::bm25::DeadRows(cb, cbstate), stats)?,
            );
            Ok(())
        })
    }
}
pub unsafe fn sift_rs_cwbuf_pages(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    n: &mut c_int,
    out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        wbuf_flush_for_read_impl(&*index)?;
        let (count, extents) = lane_extents_try(&*index, &*entry)?;
        *n = count;
        *out = extents.cast();
        Ok(())
    }
}
pub unsafe fn sift_rs_cwbuf_summary(
    index: *mut HostRel,
    entry: *const SiftSegEntryC,
    nrows: *mut u64,
    npages: *mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let (idx, eref) = (&*index, &*entry);
        wbuf_flush_for_read_impl(idx)?;
        let nr = wbuf_count_rows_impl(idx, eref, false)?;
        let np = lane_npages_try(idx, eref)?;
        sift_pg_base::guard::write_opt(nrows, nr);
        sift_pg_base::guard::write_opt(npages, 1 + np);
        Ok(())
    }
}
pub(crate) fn wbuf_verify_page_ref(
    hs: usize,
    schema: &SiftColSchema,
    page: &PageBytes,
    blk: u32,
) -> Result<(), SiftError> {
    let mut c = PageCursor::new(page, hs);
    let lhead = lane_page_head(page);
    let mut nrecs = 0u64;
    let known_flags = SIFT_COLR_DELETED | SIFT_COLR_CONT | SIFT_COLR_XMIN | SIFT_COLR_REF;
    while c.pos < c.used() {
        let (h, pay, _) = c.next_rec()?;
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
            && !((lhead.flags & SIFT_WBUFPAGE_SPANS) != 0 && c.pos == c.used());
        if check_key {
            let ph = col_page_head(page);
            let leaf = c_int::from((ph.lane.flags & SIFT_WBUFPAGE_LEAF_MASK) >> SIFT_WBUFPAGE_LEAF_SHIFT) - 1;
            let ncols = schema.ncols_raw();
            if leaf < 0 || leaf >= ncols {
                return Err(corrupt_index(format!(
                    "Write buffer block {blk} holds rows and names key leaf {leaf} of {ncols}."
                )));
            }
            let key = wbuf_payload_key(schema, leaf, h.flags, pay);
            let has_keys = (ph.lane.flags & SIFT_WBUFPAGE_KEYS) != 0;
            if key.has && (!has_keys || key.v < ph.kmin || key.v > ph.kmax) {
                let (kmin, kmax) = if has_keys { (ph.kmin, ph.kmax) } else { (0, 0) };
                return Err(corrupt_index(format!(
                    "Write buffer block {blk} holds a row with key {} and its range is {kmin} to {kmax}.",
                    key.v
                )));
            }
        }
    }
    if nrecs != u64::from(lhead.nrecs) {
        return Err(corrupt_index(format!("Write buffer block {blk} holds {nrecs} rows, its header {}.", lhead.nrecs)));
    }
    Ok(())
}
pub unsafe fn sift_rs_cwbuf_verify(
    index: &HostRel,
    entry: *const SiftSegEntryC,
    schema: *const SiftColSchema,
    out: &mut u64,
) -> Result<(), SiftError> {
    unsafe {
        let (idx, eref, sref) = (&*index.as_ptr(), &*entry, &*schema);
        wbuf_flush_for_read_impl(idx)?;
        lane_verify_try(idx, eref, wbuf_hs(u16::from(eref.format)), sref)?;
        let mut r = wbuf_open_impl(idx, eref, sref, None)?;
        let (mut live, mut row, mut deleted) = (0u64, SiftColRowC::default(), false);
        while cwbuf_next_impl(&mut r, &mut row, &mut deleted)? {
            live += u64::from(!deleted);
        }
        *out = live;
        Ok(())
    }
}
