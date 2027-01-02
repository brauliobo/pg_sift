use crate::f2::manifest::col_delta_idx::remap::{sift_cd_remap_by_new, sift_cd_remap_supersedes};
use crate::f2::manifest::col_delta_idx::{CSiftCdRemap, CSiftCdRemapMap};
use crate::f2::manifest::col_delta_types::CSiftColDeltaTarget;
use crate::f2::storage::abi::structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::col_delta::srv_scan::remap_load_ops_impl;
use crate::f2::storage::col_delta::{
    CCdOps, CD_LA_INDEXED_DIR, cd_anchor_of, sift_cd_pg_col_delta_point_try, sift_cd_pg_part_tail_read_captured_try,
    sift_cd_pg_remap_init_try, sift_cd_pg_xid_status, sift_f2_inval_hits, sift_r3_host_alloc_exact_cx,
};
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_f2_agg::col_delta::remap_cache::{
    CdRemapCache, CdRemapEntry, CdRemapKey, RemapWriters, remap_tid_bounds, tid_bloom_bits,
};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::externs::sift_r3_host_mcxt_allocated;
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static CD_REMAP_CACHE: RefCell<CdRemapCache> = RefCell::new(CdRemapCache::new());
    static CD_REMAPS_CX: Cell<Option<&'static sift_abi::HostMemCtx>> = const { Cell::new(None) };

}
fn delete_cx(addr: usize) {
    if addr != 0 {
        unsafe { (crate::host::bindings().crt.sift_cache_delete_context)(addr as *mut sift_abi::HostMemCtx) };
    }
}
pub(crate) extern "C" fn committed_or_current_cb(_ctx: *mut c_void, xmin: u32, _cid: u32) -> bool {
    let mut is_cur = false;
    let mut did_commit = false;
    unsafe {
        sift_cd_pg_xid_status(xmin, &mut is_cur, ptr::null_mut(), &mut did_commit, ptr::null_mut(), ptr::null_mut());
    }
    is_cur || did_commit
}
fn committed_or_current_noted(w: &mut RemapWriters, xmin: u32, cid: u32) -> bool {
    if w.last != 0 && w.last == xmin {
        return w.last_visible;
    }
    let mut is_cur = false;
    let mut in_prog = false;
    let mut did_commit = false;
    let mut top = 0u32;
    let mut open_max = 0i32;
    // SAFETY: queries transaction status by xid into stack-local outputs.
    unsafe { sift_cd_pg_xid_status(xmin, &mut is_cur, &mut in_prog, &mut did_commit, &mut top, &mut open_max) };
    if is_cur {
        w.last = xmin;
        w.last_visible = true;
        w.own = true;
        return true;
    }
    if !in_prog {
        w.last = xmin;
        w.last_visible = did_commit;
        return did_commit;
    }
    let top_vis = committed_or_current_cb(ptr::null_mut(), top, cid);
    let vis = committed_or_current_cb(ptr::null_mut(), xmin, cid);
    w.last = xmin;
    w.last_visible = vis;
    w.note(top, top_vis, open_max.max(0) as usize);
    vis
}
pub(crate) extern "C" fn sift_rs_cd_remap_oldest_cb(_ctx: *mut c_void) -> u64 {
    CD_REMAP_CACHE.with(|c| c.borrow().oldest_tick())
}
pub(crate) extern "C" fn sift_rs_cd_remap_evict_one_cb(_ctx: *mut c_void) -> bool {
    let victim = CD_REMAP_CACHE.with(|c| c.borrow_mut().evict_one());
    if let Some(addr) = victim {
        delete_cx(addr);
        true
    } else {
        false
    }
}
pub(crate) extern "C" fn sift_rs_cd_remap_bytes_cb(_ctx: *mut c_void) -> usize {
    let cx = CD_REMAPS_CX.with(Cell::get);
    if let Some(cx) = cx { unsafe { (crate::host::bindings().crt.sift_cache_cx_bytes)(cx.as_ptr()) } } else { 0 }
}
pub(crate) extern "C" fn sift_rs_cd_remap_inval_cb(hashvalue: u32) {
    if CD_REMAPS_CX.with(Cell::get).is_none() {
        return;
    }
    let to_del =
        CD_REMAP_CACHE.with(|c| c.borrow_mut().invalidate(hashvalue, |rh, hv| unsafe { sift_f2_inval_hits(rh, hv) }));
    for addr in to_del {
        delete_cx(addr);
    }
}
pub(crate) use self::remap_own_end as sift_rs_cd_remap_xact_end_cb;
pub(crate) fn sift_rs_cd_remap_sub_abort_cb() {
    remap_own_end(false);
}
pub(crate) fn remap_own_end(commit: bool) {
    if CD_REMAPS_CX.with(Cell::get).is_none() {
        return;
    }
    let to_del = CD_REMAP_CACHE.with(|c| c.borrow_mut().on_xact_end(commit));
    for addr in to_del {
        delete_cx(addr);
    }
}
fn remap_context() -> Result<&'static sift_abi::HostMemCtx, SiftError> {
    if let Some(cx) = CD_REMAPS_CX.with(Cell::get) {
        return Ok(cx);
    }
    let cx = sift_cd_pg_remap_init_try()?;
    CD_REMAPS_CX.with(|c| c.set(Some(cx)));
    Ok(cx)
}
#[derive(Default)]
struct SlotHit {
    found: bool,
    has_col_delta: bool,
    cd_npages: u16,
    remap: *const CSiftCdRemapMap,
    tid_min: u64,
    tid_max: u64,
    tid_bloom: u64,
}
fn find_current(loc: &CRelFileLocator, entry: &CSiftPartitionEntry, cd_appends: u64) -> SlotHit {
    if CD_REMAPS_CX.with(Cell::get).is_none() {
        return SlotHit::default();
    }
    let key =
        CdRemapKey { spc_oid: loc.spc_oid, db_oid: loc.db_oid, rel_number: loc.rel_number, part_id: entry.part_id };
    let tick = (crate::host::bindings().crt.sift_cache_tick)();
    let Some(writers) = CD_REMAP_CACHE.with(|c| c.borrow().writers(key, entry.manifest_gen, cd_appends)) else {
        return SlotHit::default();
    };
    // The status lookup can raise an error, which skips the end of a borrow of the cache.
    if !writers.holds(|xid| committed_or_current_cb(ptr::null_mut(), xid, 0)) {
        return SlotHit::default();
    }
    CD_REMAP_CACHE.with(|c| {
        c.borrow_mut().hit(key, entry.manifest_gen, cd_appends, tick).map_or_else(SlotHit::default, |s| SlotHit {
            found: true,
            has_col_delta: s.has_col_delta,
            cd_npages: s.cd_npages,
            remap: s.remap_addr as *const CSiftCdRemapMap,
            tid_min: s.new_tid_min,
            tid_max: s.new_tid_max,
            tid_bloom: s.new_tid_bloom,
        })
    })
}
fn slot_may_contain(h: &SlotHit, tid: u64) -> bool {
    if !h.found || !h.has_col_delta || h.remap.is_null() || tid < h.tid_min || tid > h.tid_max {
        return false;
    }
    let bits = tid_bloom_bits(tid);
    (h.tid_bloom & bits) == bits
}

fn remap_store(
    loc: &CRelFileLocator,
    relhash: u32,
    entry: &CSiftPartitionEntry,
    cd_appends: u64,
    cd_npages: u16,
    build: Option<RemapBuild>,
) -> Result<(), SiftError> {
    unsafe {
        let has_col_delta = build.is_some();
        let RemapBuild { cx, writers: w, map, tid_min, tid_max, tid_bloom } = build.unwrap_or_default();
        let limit = (crate::host::bindings().crt.sift_cache_limit_bytes)();
        let bytes = if cx.is_null() { 0 } else { sift_r3_host_mcxt_allocated(cx, true) };
        let untracked = w.untracked;
        if limit == 0 || untracked {
            delete_cx(cx as usize);
            return Ok(());
        }
        let parent = remap_context()?;
        if bytes > 0 && (bytes > limit / 4 || !(crate::host::bindings().crt.sift_cache_room)(bytes)) {
            delete_cx(cx as usize);
            return Ok(());
        }
        if !cx.is_null() {
            (crate::host::bindings().crt.sift_cache_adopt_in)(cx, parent.as_ptr().cast());
        }

        let entry_val = CdRemapEntry {
            key: CdRemapKey {
                spc_oid: loc.spc_oid,
                db_oid: loc.db_oid,
                rel_number: loc.rel_number,
                part_id: entry.part_id,
            },
            relhash,
            own: w.own,
            has_col_delta,
            cd_npages,
            manifest_gen: entry.manifest_gen,
            cd_appends,
            new_tid_min: tid_min,
            new_tid_max: tid_max,
            new_tid_bloom: tid_bloom,
            cx_addr: cx as usize,
            remap_addr: map as usize,
            writers: w,
            bytes,
            tick: (crate::host::bindings().crt.sift_cache_tick)(),
        };
        let to_del = CD_REMAP_CACHE.with(|c| c.borrow_mut().store(entry_val));
        for addr in to_del {
            delete_cx(addr);
        }
        if !(crate::host::bindings().crt.sift_cache_commit)() {
            let key = CdRemapKey {
                spc_oid: loc.spc_oid,
                db_oid: loc.db_oid,
                rel_number: loc.rel_number,
                part_id: entry.part_id,
            };
            if let Some(addr) = CD_REMAP_CACHE.with(|c| c.borrow_mut().drop_key(key)) {
                delete_cx(addr);
            }
        }
        Ok(())
    }
}
fn point_lookup_raw(
    rel: &HostRel,
    part_id: u64,
    tv: &CSiftPartTailView,
    ver: u64,
    target: &mut CSiftColDeltaTarget,
    ops: &CCdOps,
) -> Result<(), SiftError> {
    sift_cd_pg_col_delta_point_try(rel, part_id, tv, ver, target, ops, None)
}
fn rel_loc_and_hash(rel: &HostRel) -> (CRelFileLocator, u32) {
    (rel.locator(), unsafe { sift_pg_base::pg::externs::sift_f2_rel_hash(rel.as_ptr()) })
}
fn read_tail_captured(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    ver: u64,
    out: &mut CSiftPartTailView,
) -> Result<(), SiftError> {
    sift_cd_pg_part_tail_read_captured_try(rel, entry, ver, out)
}
fn indexed_point_lookup(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    ver: u64,
    tid: u64,
) -> Result<CSiftCdRemap, SiftError> {
    let mut target = CSiftColDeltaTarget { part_gen: 0, granule_id: 0, row_ordinal: 0, tid };
    // SAFETY: `None` passes no xid cache context, using `committed_or_current_cb`.
    let ops = CCdOps::visibility(None);
    point_lookup_raw(rel, entry.part_id, tv, ver, &mut target, &ops)?;
    if target.part_gen == 0 {
        return Ok(CSiftCdRemap::default());
    }
    target.tid = 0;
    point_lookup_raw(rel, entry.part_id, tv, ver, &mut target, &ops)?;
    if target.tid != tid {
        return Ok(CSiftCdRemap::default());
    }
    Ok(CSiftCdRemap {
        part_gen: target.part_gen,
        granule_id: target.granule_id,
        row: target.row_ordinal,
        new_tid: tid,
        seq: 0,
    })
}
#[derive(Default)]
struct RemapBuild {
    cx: *mut sift_abi::HostMemCtx,
    writers: RemapWriters,
    map: *mut CSiftCdRemapMap,
    tid_min: u64,
    tid_max: u64,
    tid_bloom: u64,
}
fn cd_remap_build(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    ver: u64,
    rebuilt: &mut bool,
) -> Result<RemapBuild, SiftError> {
    // SAFETY: allocates a dedicated memory context for the remap and frees it on error.
    unsafe {
        *rebuilt = true;

        let cur = sift_pg_base::pg::externs::CurrentMemoryContext;
        let mut cx = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_host_alloc_exact_cx(cur, c"sift partition TID remaps".as_ptr(), &mut cx))?;
        let w_opt = match sift_pg_base::pg::mcxt::pg_own_box(cx, Some(RemapWriters::new())) {
            Ok((w, _)) => w,
            Err(e) => {
                delete_cx(cx as usize);
                return Err(e);
            }
        };
        let writers = match (*w_opt).as_mut() {
            Some(w) => w,
            None => {
                delete_cx(cx as usize);
                return Err(SiftError::invariant("missing remap writers"));
            }
        };
        let map = {
            let _g = sift_pg_base::pg::PgMcxtGuard::switch(cx);

            remap_load_ops_impl(&*cx, rel, entry, Some(tv), ver, |xmin, cid| {
                sift_pg_base::pg::pg_try_call(|| committed_or_current_noted(writers, xmin, cid))
            })
        };
        let map = match map {
            Ok(m) => m.map_or(ptr::null_mut(), |m| ptr::from_mut(m.leak())),
            Err(e) => {
                delete_cx(cx as usize);
                return Err(e);
            }
        };
        let writers = (*w_opt).take().unwrap_or_else(RemapWriters::new);
        let (mut tid_min, mut tid_max, mut tid_bloom) = (0u64, 0u64, 0u64);
        if !map.is_null() {
            let mref = &*map;
            let by_new = mref.by_new();
            if !by_new.is_empty() {
                let tids: Vec<u64> = by_new.iter().map(|r| r.new_tid).collect();
                (tid_min, tid_max, tid_bloom) = remap_tid_bounds(&tids);
            }
        }
        Ok(RemapBuild { cx, writers, map, tid_min, tid_max, tid_bloom })
    }
}
fn write_slot_tail(tail_out: Option<&mut CSiftPartTailView>, has_col_delta: bool, cd_npages: u16) {
    if let Some(out) = tail_out {
        *out = FromZeros::new_zeroed();
        out.has_col_delta = has_col_delta;
        out.col_delta.npages = cd_npages;
    }
}

fn with_remap_cache<T>(
    (rel, entry, ver): (&HostRel, &CSiftPartitionEntry, u64),
    (tail_out, rebuilt): (Option<&mut CSiftPartTailView>, &mut bool),
    (on_cached, on_empty, on_indexed, on_rebuilt): (
        impl FnOnce(&SlotHit) -> (T, bool),
        impl FnOnce() -> (T, bool),
        impl FnOnce(&CSiftPartTailView, &CRelFileLocator) -> Result<(T, bool), SiftError>,
        impl FnOnce(&RemapBuild) -> (T, bool),
    ),
) -> Result<T, SiftError> {
    unsafe {
        *rebuilt = false;
        let (loc, relhash) = rel_loc_and_hash(rel);
        let cd_appends = (crate::host::bindings().crt.sift_part_cd_appends)(&loc, entry.part_id as u32);
        let slot = find_current(&loc, entry, cd_appends);
        if slot.found {
            let (res, write_tail) = on_cached(&slot);
            if write_tail {
                write_slot_tail(tail_out, slot.has_col_delta, slot.cd_npages);
            }
            return Ok(res);
        }
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        read_tail_captured(rel, entry, ver, &mut tv)?;
        if !tv.has_col_delta {
            remap_store(&loc, relhash, entry, cd_appends, 0, None)?;
            let (res, write_tail) = on_empty();
            if write_tail && let Some(out) = tail_out {
                *out = tv;
            }
            return Ok(res);
        }
        let anchor = cd_anchor_of(&tv);
        if (anchor.flags & CD_LA_INDEXED_DIR) != 0 {
            let (res, write_tail) = on_indexed(&tv, &loc)?;
            if write_tail && let Some(out) = tail_out {
                *out = tv;
            }
            return Ok(res);
        }
        let b = cd_remap_build(rel, entry, &tv, ver, rebuilt)?;
        let (res, write_tail) = on_rebuilt(&b);
        if write_tail && let Some(out) = tail_out {
            *out = tv;
        }
        remap_store(&loc, relhash, entry, cd_appends, anchor.npages, Some(b))?;
        Ok(res)
    }
}

pub(crate) fn remap_lookup_impl(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    ver: u64,
    tid: u64,
    tail_out: Option<&mut CSiftPartTailView>,
    rebuilt: &mut bool,
) -> Result<CSiftCdRemap, SiftError> {
    unsafe {
        with_remap_cache(
            (rel, entry, ver),
            (tail_out, rebuilt),
            (
                |slot| {
                    if !slot_may_contain(slot, tid) {
                        return (CSiftCdRemap::default(), false);
                    }
                    match sift_cd_remap_by_new(slot.remap.as_ref(), tid) {
                        Some(&res) => (res, true),
                        None => (CSiftCdRemap::default(), false),
                    }
                },
                || (CSiftCdRemap::default(), false),
                |tv, loc| {
                    if CD_REMAPS_CX.with(Cell::get).is_some() {
                        let key = CdRemapKey {
                            spc_oid: loc.spc_oid,
                            db_oid: loc.db_oid,
                            rel_number: loc.rel_number,
                            part_id: entry.part_id,
                        };
                        if let Some(addr) = CD_REMAP_CACHE.with(|c| c.borrow_mut().drop_key(key)) {
                            delete_cx(addr);
                        }
                    }
                    let res = indexed_point_lookup(rel, entry, tv, ver, tid)?;
                    Ok((res, res.part_gen != 0))
                },
                |b| {
                    let res = sift_cd_remap_by_new(b.map.as_ref(), tid).copied().unwrap_or_default();
                    (res, res.part_gen != 0)
                },
            ),
        )
    }
}

pub(crate) fn remap_is_current_impl(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    part_gen: u64,
    granule_id: u32,
    row: u16,
    raw_tid: u64,
    tail_out: Option<&mut CSiftPartTailView>,
    rebuilt: &mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        with_remap_cache(
            (rel, entry, 0),
            (tail_out, rebuilt),
            (
                |slot| {
                    let current = !slot.has_col_delta
                        || slot.remap.is_null()
                        || !sift_cd_remap_supersedes(slot.remap.as_ref(), part_gen, granule_id, row, raw_tid);
                    (current, current)
                },
                || (true, true),
                |tv, _| {
                    let mut target = CSiftColDeltaTarget { part_gen, granule_id, row_ordinal: row, tid: 0 };
                    let ops = CCdOps::visibility(None);
                    sift_cd_pg_col_delta_point_try(rel, entry.part_id, tv, 0, &mut target, &ops, None)?;
                    let current = target.tid == 0 || target.tid == raw_tid;
                    Ok((current, current))
                },
                |b| {
                    let current = !sift_cd_remap_supersedes(b.map.as_ref(), part_gen, granule_id, row, raw_tid);
                    (current, current)
                },
            ),
        )
    }
}
