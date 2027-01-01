use crate::common::invariant_err;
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
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_abi::bytes::{PageBytes, put_u16_at, u16_at};
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::hash_bytes_seeded;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::{McxtOps, McxtRef, PgVec};
use sift_pg_base::pg::{PgMcxtGuard, PgMemCtx};
use sift_pg_base::zero::FromZeros;
const WBUF_CACHE_LEAVES: usize = 16;
#[derive(Copy, Clone, Debug)]
struct LookupEntry {
    h: u64,
    tid: CItemPointerData,
    next: u32,
}
#[derive(Debug)]
struct LookupLeaf {
    rel: CRelFileLocator,
    seg_gen: u64,
    col: c_int,
    used: u64,
    cx: McxtRef<'static>,
    pinned: bool,
    lane: [WbufLaneC; SIFT_LANES],
    bucket: PgVec<'static, u32>,
    ent: PgVec<'static, LookupEntry>,
    over: PgVec<'static, CItemPointerData>,
}
#[derive(Default)]
struct LookupCache {
    cxt: Option<McxtRef<'static>>,
    leaves: [Option<NonNull<LookupLeaf>>; WBUF_CACHE_LEAVES],
}
sift_pg_base::pg_backend_local! {
    static LOOKUP_CACHE: RefCell<LookupCache> = RefCell::new(LookupCache::default());
}
fn leaf_free(slot: usize) {
    if let Some(lf) = LOOKUP_CACHE.with(|cell| cell.borrow_mut().leaves[slot].take()) {
        // SAFETY: the slot owned the leaf, and its context holds it.
        unsafe { sift_cache_delete_context(lf.as_ref().cx.as_ptr()) };
    }
}
/// The slot and age of the unpinned leaf used longest ago.
fn leaf_victim() -> Option<(usize, u64)> {
    LOOKUP_CACHE.with(|cell| {
        let leaves = &cell.borrow().leaves;
        // SAFETY: a filled slot owns a live leaf.
        let filled = leaves.iter().enumerate().filter_map(|(i, lf)| lf.map(|lf| (i, unsafe { lf.as_ref() })));
        filled.filter(|(_, lf)| !lf.pinned).map(|(i, lf)| (i, lf.used)).min_by_key(|&(_, used)| used)
    })
}
#[unsafe(export_name = "sift_rs_f1_wbuf_lookup_cache_oldest")]
pub extern "C" fn lookup_cache_oldest(_ctx: Option<core::ptr::NonNull<c_void>>) -> u64 {
    leaf_victim().map_or(u64::MAX, |(_, used)| used)
}
#[unsafe(export_name = "sift_rs_f1_wbuf_lookup_cache_evict")]
pub extern "C" fn lookup_cache_evict(_ctx: Option<core::ptr::NonNull<c_void>>) -> bool {
    let Some((slot, _)) = leaf_victim() else {
        return false;
    };
    leaf_free(slot);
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
fn leaf_add(lf: &mut LookupLeaf, h: u64, tid: CItemPointerData) -> Result<(), SiftError> {
    if lf.ent.len() == lf.bucket.len() {
        let grown = 64.max(lf.bucket.len() * 2);
        lf.bucket.resize(grown, 0)?;
        lf.bucket.fill(0);
        for (i, ent) in lf.ent.iter_mut().enumerate() {
            let b = ent.h as usize & (grown - 1);
            ent.next = core::mem::replace(&mut lf.bucket[b], i as u32 + 1);
        }
    }
    let b = h as usize & (lf.bucket.len() - 1);
    lf.ent.push(LookupEntry { h, tid, next: lf.bucket[b] })?;
    lf.bucket[b] = lf.ent.len() as u32;
    Ok(())
}
fn leaf_get(index: &HostRel, entry: &SiftSegEntryC, col: c_int) -> Result<(usize, NonNull<LookupLeaf>), SiftError> {
    unsafe {
        let loc = index.locator();
        let parent = match LOOKUP_CACHE.with(|cell| cell.borrow().cxt) {
            Some(cx) => cx,
            None => {
                let cx = super::batches::ensure_wbuf_cache_cxt(c"sift cache write buffer keys", cache_register_lookup)?;
                LOOKUP_CACHE.with(|cell| cell.borrow_mut().cxt = Some(cx));
                cx
            }
        };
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
                    hit = Some((i, lf));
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
                        to_drop.push(i);
                        free_slot = Some(i);
                    }
                }
            }
        });
        if let Some(lf) = hit {
            return Ok(lf);
        }
        for slot in to_drop {
            leaf_free(slot);
        }
        let slot = if let Some(s) = free_slot {
            s
        } else if let Some(l) = lru_slot {
            leaf_free(l);
            l
        } else {
            return Err(invariant_err("write buffer lookup: every cached leaf is being read"));
        };
        let cx = allocset_cache_try(parent, c"sift cache write buffer leaf")?;
        let lf = NonNull::from(
            cx.boxed(LookupLeaf {
                rel: loc,
                seg_gen: entry.r#gen,
                col,
                used: 0,
                cx,
                pinned: false,
                lane: [WbufLaneC { blk: INVALID_BLOCK_NUMBER, pos: 0 }; SIFT_LANES],
                bucket: PgVec::new_in(cx),
                ent: PgVec::new_in(cx),
                over: PgVec::new_in(cx),
            })?
            .leak(),
        );
        LOOKUP_CACHE.with(|cell| cell.borrow_mut().leaves[slot] = Some(lf));
        Ok((slot, lf))
    }
}
pub fn sift_cwbuf_lookup_forget(index: Option<&HostRel>) {
    let Some(idx) = index else { return };
    let loc = idx.locator();
    let to_drop: Vec<usize> = LOOKUP_CACHE.with(|cell| {
        let leaves = &cell.borrow().leaves;
        // SAFETY: a filled slot owns a live leaf.
        (0..leaves.len()).filter(|&i| leaves[i].is_some_and(|lf| unsafe { lf.as_ref() }.rel == loc)).collect()
    });
    for slot in to_drop {
        leaf_free(slot);
    }
}
fn leaf_fill(
    lf: &mut LookupLeaf,
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
) -> Result<(), SiftError> {
    let tmp_raw = crate::common::allocset_create(None, c"sift col write buffer lookup")?.into_raw();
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
                    lf.over.push(rec.tid)?;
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
pub(crate) fn sift_rs_cwbuf_lookup(
    index: &HostRel,
    entry: &SiftSegEntryC,
    schema: &SiftColSchema,
    pred: &SiftColPredC,
) -> Result<(Vec<CItemPointerData>, u64), SiftError> {
    let (slot, lf) = leaf_get(index, entry, pred.col)?;
    unsafe {
        let lfr = &mut *lf.as_ptr();
        lfr.used = crate::host::sift_cache_tick();
        lfr.pinned = true;
        let res = (|| -> Result<(Vec<CItemPointerData>, u64), SiftError> {
            leaf_fill(lfr, index, entry, schema)?;
            let rows = (lfr.ent.len() + lfr.over.len()) as u64;
            let cols = schema.cols();
            let is_str = cols[pred.col as usize].store == SIFT_COLS_STR;
            let mut tids = lfr.over.to_vec();
            if !lfr.bucket.is_empty() {
                let mask = lfr.bucket.len() - 1;
                let pvals = opt_slice(pred.vals, pred.nvals.max(0) as usize);
                for pv in pvals {
                    let h = leaf_hash(is_str, pv);
                    let mut e = lfr.bucket[h as usize & mask];
                    while e != 0 {
                        let ent = &lfr.ent[(e - 1) as usize];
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
            Ok((tids, rows))
        })();
        match res {
            Ok(got) => {
                lfr.pinned = false;
                match cache_commit_try() {
                    Ok(true) => Ok(got),
                    Ok(false) => {
                        leaf_free(slot);
                        Ok(got)
                    }
                    Err(e) => {
                        leaf_free(slot);
                        Err(e)
                    }
                }
            }
            Err(e) => {
                leaf_free(slot);
                Err(e)
            }
        }
    }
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
pub(crate) fn sift_rs_cwbuf_bulkdelete(
    index: &HostRel,
    entry: &SiftSegEntryC,
    dead: crate::bm25::bm25::DeadRows,
    stats: Option<&sift_abi::handles::SiftAggScanStats>,
) -> Result<i64, SiftError> {
    wbuf_flush_for_read_impl(index)?;
    let hs = wbuf_hs(u16::from(entry.format));
    unsafe { lane_bulkdelete_try(index, entry, hs, dead, stats.map(core::ptr::NonNull::from)) }
}
pub(crate) fn sift_rs_cwbuf_pages(
    index: &HostRel,
    entry: &SiftSegEntryC,
) -> Result<Vec<crate::store::types::CSiftExtent>, SiftError> {
    wbuf_flush_for_read_impl(index)?;
    lane_extents_try(index, entry)
}
pub fn sift_rs_cwbuf_summary(index: &HostRel, entry: &SiftSegEntryC) -> Result<(u64, u64), SiftError> {
    wbuf_flush_for_read_impl(index)?;
    let rows = wbuf_count_rows_impl(index, entry, false)?;
    Ok((rows, 1 + unsafe { lane_npages_try(index, entry)? }))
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
pub fn sift_rs_cwbuf_verify(index: &HostRel, entry: &SiftSegEntryC, schema: &SiftColSchema) -> Result<u64, SiftError> {
    unsafe {
        wbuf_flush_for_read_impl(index)?;
        lane_verify_try(index, entry, wbuf_hs(u16::from(entry.format)), schema)?;
        let mut r = wbuf_open_impl(index, entry, schema, None)?;
        let (mut live, mut row, mut deleted) = (0u64, SiftColRowC::default(), false);
        while cwbuf_next_impl(&mut r, &mut row, &mut deleted)? {
            live += u64::from(!deleted);
        }
        Ok(live)
    }
}
