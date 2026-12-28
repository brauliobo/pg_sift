use crate::f2::manifest::col_delta_idx::remap::{sift_cd_remap_by_new, sift_cd_remap_supersedes};
use crate::f2::manifest::col_delta_idx::{CSiftCdRemap, CSiftCdRemapMap};
use crate::f2::manifest::col_delta_types::CSiftColDeltaTarget;
use crate::f2::storage::abi::structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::col_delta::srv_scan::remap_load_ops_impl;
use crate::f2::storage::col_delta::{
    CCdOps, CD_LA_INDEXED_DIR, McxtRestoreGuard, SiftCdPgColDeltaPointTryArgs, cd_anchor_of,
    run_pg_out, sift_cd_pg_col_delta_point_try, sift_cd_pg_mcxt_op,
    sift_cd_pg_part_tail_read_captured_try, sift_cd_pg_rel_info, sift_cd_pg_remap_init_try,
    sift_cd_pg_xid_status, sift_col_delta_ops_make, sift_f2_inval_hits, sift_host_mcxt_register_cb,
    sift_part_cd_appends, sift_r3_host_alloc_exact_cx,
};
use crate::f2::storage::common::{err_from_buf, pg_alloc_in};
use crate::f2::storage::l0::gbuf::{sift_cache_adopt_in, sift_cache_commit, sift_cache_room};
use crate::host::sift_cache_delete_context;
use crate::host::{sift_cache_cx_bytes, sift_cache_limit_bytes, sift_cache_tick};
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_agg::col_delta::remap_cache::{
    CdRemapCache, CdRemapEntry, CdRemapKey, RemapWriters, remap_tid_bounds, tid_bloom_bits,
};
use sift_host::SiftError;
use sift_pg_base::pg::externs::sift_r3_host_mcxt_allocated;
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static CD_REMAP_CACHE: RefCell<CdRemapCache> = RefCell::new(CdRemapCache::new());
    static CD_REMAPS_CX: Cell<usize> = const { Cell::new(0) };
    static CD_REMAPS_INITED: Cell<bool> = const { Cell::new(false) };
}
fn delete_cx(addr: usize) {
    if addr != 0 {
        unsafe { sift_cache_delete_context(addr as *mut sift_abi::HostMemCtx) };
    }
}
pub(crate) unsafe extern "C" fn committed_or_current_cb(
    _ctx: *mut c_void,
    xmin: u32,
    _cid: u32,
) -> bool {
    let mut is_cur = false;
    let mut did_commit = false;
    unsafe {
        sift_cd_pg_xid_status(
            xmin,
            &mut is_cur,
            ptr::null_mut(),
            &mut did_commit,
            ptr::null_mut(),
            ptr::null_mut(),
        );
    }
    is_cur || did_commit
}
unsafe extern "C" fn committed_or_current_noted_cb(ctx: *mut c_void, xmin: u32, cid: u32) -> bool {
    unsafe {
        let w = &mut *ctx.cast::<RemapWriters>();
        if w.last != 0 && w.last == xmin {
            return w.last_visible;
        }
        let mut is_cur = false;
        let mut in_prog = false;
        let mut did_commit = false;
        let mut top = 0u32;
        let mut open_max = 0i32;
        sift_cd_pg_xid_status(
            xmin,
            &mut is_cur,
            &mut in_prog,
            &mut did_commit,
            &mut top,
            &mut open_max,
        );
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
}
pub(crate) unsafe extern "C" fn sift_rs_cd_remap_oldest_cb(_ctx: *mut c_void) -> u64 {
    CD_REMAP_CACHE.with(|c| c.borrow().oldest_tick())
}
pub(crate) unsafe extern "C" fn sift_rs_cd_remap_evict_one_cb(_ctx: *mut c_void) -> bool {
    let victim = CD_REMAP_CACHE.with(|c| c.borrow_mut().evict_one());
    if let Some(addr) = victim {
        delete_cx(addr);
        true
    } else {
        false
    }
}
pub(crate) unsafe extern "C" fn sift_rs_cd_remap_bytes_cb(_ctx: *mut c_void) -> usize {
    let cx = CD_REMAPS_CX.with(Cell::get);
    if cx != 0 {
        unsafe { sift_cache_cx_bytes(cx as *mut sift_abi::HostMemCtx) }
    } else {
        0
    }
}
pub(crate) unsafe extern "C" fn sift_rs_cd_remap_inval_cb(hashvalue: u32) {
    if !CD_REMAPS_INITED.with(Cell::get) {
        return;
    }
    let to_del = CD_REMAP_CACHE.with(|c| {
        c.borrow_mut()
            .invalidate(hashvalue, |rh, hv| unsafe { sift_f2_inval_hits(rh, hv) })
    });
    for addr in to_del {
        delete_cx(addr);
    }
}
pub(crate) use self::remap_own_end as sift_rs_cd_remap_xact_end_cb;
pub(crate) fn sift_rs_cd_remap_sub_abort_cb() {
    remap_own_end(false);
}
pub(crate) fn remap_own_end(commit: bool) {
    if !CD_REMAPS_INITED.with(Cell::get) {
        return;
    }
    let to_del = CD_REMAP_CACHE.with(|c| c.borrow_mut().on_xact_end(commit));
    for addr in to_del {
        delete_cx(addr);
    }
}
fn ensure_remap_inited() -> Result<(), SiftError> {
    if CD_REMAPS_INITED.with(Cell::get) {
        return Ok(());
    }
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_cd_pg_remap_init_try(&mut cx, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    CD_REMAPS_CX.with(|c| c.set(cx as usize));
    CD_REMAPS_INITED.with(|c| c.set(true));
    Ok(())
}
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
    if !CD_REMAPS_INITED.with(Cell::get) {
        return SlotHit {
            found: false,
            has_col_delta: false,
            cd_npages: 0,
            remap: ptr::null(),
            tid_min: 0,
            tid_max: 0,
            tid_bloom: 0,
        };
    }
    let key = CdRemapKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
        part_id: entry.part_id,
    };
    let tick = sift_cache_tick();
    CD_REMAP_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        match cache.find_current(key, entry.manifest_gen, cd_appends, tick, |xid| unsafe {
            committed_or_current_cb(ptr::null_mut(), xid, 0)
        }) {
            Some(s) => SlotHit {
                found: true,
                has_col_delta: s.has_col_delta,
                cd_npages: s.cd_npages,
                remap: s.remap_addr as *const CSiftCdRemapMap,
                tid_min: s.new_tid_min,
                tid_max: s.new_tid_max,
                tid_bloom: s.new_tid_bloom,
            },
            None => SlotHit {
                found: false,
                has_col_delta: false,
                cd_npages: 0,
                remap: ptr::null(),
                tid_min: 0,
                tid_max: 0,
                tid_bloom: 0,
            },
        }
    })
}
fn slot_may_contain(h: &SlotHit, tid: u64) -> bool {
    if !h.found || !h.has_col_delta || h.remap.is_null() || tid < h.tid_min || tid > h.tid_max {
        return false;
    }
    let bits = tid_bloom_bits(tid);
    (h.tid_bloom & bits) == bits
}
struct RemapStoreArgs<'a0, 'a1> {
    loc: &'a0 CRelFileLocator,
    relhash: u32,
    entry: &'a1 CSiftPartitionEntry,
    cd_appends: u64,
    has_col_delta: bool,
    cd_npages: u16,
    cx: *mut sift_abi::HostMemCtx,
    map: *mut CSiftCdRemapMap,
    writers: Option<RemapWriters>,
    tid_min: u64,
    tid_max: u64,
    tid_bloom: u64,
}
unsafe fn remap_store(
    RemapStoreArgs {
        loc,
        relhash,
        entry,
        cd_appends,
        has_col_delta,
        cd_npages,
        cx,
        map,
        writers,
        tid_min,
        tid_max,
        tid_bloom,
    }: RemapStoreArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        let limit = sift_cache_limit_bytes();
        let bytes = if cx.is_null() {
            0
        } else {
            sift_r3_host_mcxt_allocated(cx, true)
        };
        let untracked = writers.as_ref().is_some_and(|w| w.untracked);
        if limit == 0 || untracked {
            delete_cx(cx as usize);
            return Ok(());
        }
        ensure_remap_inited()?;
        if bytes > 0 && (bytes > limit / 4 || !sift_cache_room(bytes)) {
            delete_cx(cx as usize);
            return Ok(());
        }
        if !cx.is_null() {
            let parent = CD_REMAPS_CX.with(Cell::get) as *mut c_void;
            sift_cache_adopt_in(cx, parent.cast());
        }
        let w = writers.unwrap_or_default();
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
            tick: sift_cache_tick(),
        };
        let to_del = CD_REMAP_CACHE.with(|c| c.borrow_mut().store(entry_val));
        for addr in to_del {
            delete_cx(addr);
        }
        if !sift_cache_commit() {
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
    rel: *mut HostRel,
    part_id: u64,
    tv: *const CSiftPartTailView,
    ver: u64,
    target: &mut CSiftColDeltaTarget,
    ops: &CCdOps,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_cd_pg_col_delta_point_try(SiftCdPgColDeltaPointTryArgs {
            rel,
            part_id,
            tv,
            ver,
            target,
            ops,
            collector: ptr::null_mut(),
            err: &mut eb,
        })
    };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}
fn rel_loc_and_hash(rel: *mut HostRel) -> (CRelFileLocator, u32) {
    let mut loc = CRelFileLocator::default();
    let mut relhash = 0u32;
    unsafe {
        sift_cd_pg_rel_info(
            rel,
            &mut loc,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut relhash,
            ptr::null_mut(),
        );
    }
    (loc, relhash)
}
fn read_tail_captured(
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    ver: u64,
    out: *mut CSiftPartTailView,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::default();
    let st = unsafe { sift_cd_pg_part_tail_read_captured_try(rel, entry, ver, out, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    Ok(())
}
fn store_empty_remap(
    loc: &CRelFileLocator,
    relhash: u32,
    e: &CSiftPartitionEntry,
    cd_appends: u64,
) -> Result<(), SiftError> {
    unsafe {
        remap_store(RemapStoreArgs {
            loc,
            relhash,
            entry: e,
            cd_appends,
            has_col_delta: false,
            cd_npages: 0,
            cx: ptr::null_mut(),
            map: ptr::null_mut(),
            writers: None,
            tid_min: 0,
            tid_max: 0,
            tid_bloom: 0,
        })
    }
}
fn store_built_remap(
    loc: &CRelFileLocator,
    relhash: u32,
    e: &CSiftPartitionEntry,
    cd_appends: u64,
    cd_npages: u16,
    b: RemapBuild,
) -> Result<(), SiftError> {
    unsafe {
        remap_store(RemapStoreArgs {
            loc,
            relhash,
            entry: e,
            cd_appends,
            has_col_delta: true,
            cd_npages,
            cx: b.cx,
            map: b.map,
            writers: Some(b.writers),
            tid_min: b.tid_min,
            tid_max: b.tid_max,
            tid_bloom: b.tid_bloom,
        })
    }
}
unsafe fn indexed_point_lookup(
    rel: *mut HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    ver: u64,
    tid: u64,
) -> Result<CSiftCdRemap, SiftError> {
    let mut target = CSiftColDeltaTarget {
        part_gen: 0,
        granule_id: 0,
        row_ordinal: 0,
        tid,
    };
    let mut ops: CCdOps = FromZeros::new_zeroed();
    unsafe { sift_col_delta_ops_make(&mut ops, ptr::null_mut(), committed_or_current_cb) };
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
struct RemapBuild {
    cx: *mut sift_abi::HostMemCtx,
    writers: RemapWriters,
    map: *mut CSiftCdRemapMap,
    tid_min: u64,
    tid_max: u64,
    tid_bloom: u64,
}
unsafe extern "C" fn writers_abort_cb(arg: *mut c_void) {
    let slot = unsafe { &mut *arg.cast::<*mut RemapWriters>() };
    if !slot.is_null() {
        unsafe { drop(Box::from_raw(*slot)) };
        *slot = ptr::null_mut();
    }
}
unsafe fn cd_remap_build(
    rel: *mut HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    ver: u64,
    rebuilt: &mut bool,
) -> Result<RemapBuild, SiftError> {
    *rebuilt = true;

    let cur = unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        sift_r3_host_alloc_exact_cx(cur, c"sift partition TID remaps".as_ptr(), &mut cx, &mut eb)
    };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    let slot = pg_alloc_in(cx, core::mem::size_of::<*mut RemapWriters>(), true)?
        .cast::<*mut RemapWriters>();
    let w_raw = Box::into_raw(Box::new(RemapWriters::new()));
    unsafe { *slot = w_raw };
    let mut cb_eb = SiftErrBuf::default();
    let cst = unsafe { sift_host_mcxt_register_cb(cx, writers_abort_cb, slot.cast(), &mut cb_eb) };
    if cst != SiftStatus::Ok {
        unsafe {
            *slot = ptr::null_mut();
            drop(Box::from_raw(w_raw));
        }
        delete_cx(cx as usize);
        return Err(err_from_buf(cst, &cb_eb));
    }
    let map = {
        let _g = unsafe { McxtRestoreGuard::switch_to(cx) };
        let mut ops: CCdOps = FromZeros::new_zeroed();
        unsafe { sift_col_delta_ops_make(&mut ops, w_raw.cast(), committed_or_current_noted_cb) };
        unsafe { remap_load_ops_impl(rel, entry, tv, ver, &ops) }
    };
    let map = match map {
        Ok(m) => m,
        Err(e) => {
            delete_cx(cx as usize);
            return Err(e);
        }
    };
    let writers = unsafe {
        *slot = ptr::null_mut();
        *Box::from_raw(w_raw)
    };
    let (mut tid_min, mut tid_max, mut tid_bloom) = (0u64, 0u64, 0u64);
    if !map.is_null() {
        let mref = unsafe { &*map };
        if mref.n > 0 {
            let n = mref.n as usize;
            let mut tids = Vec::with_capacity(n);
            for i in 0..n {
                tids.push(unsafe { (*mref.by_new.add(i)).new_tid });
            }
            (tid_min, tid_max, tid_bloom) = remap_tid_bounds(&tids);
        }
    }
    Ok(RemapBuild {
        cx,
        writers,
        map,
        tid_min,
        tid_max,
        tid_bloom,
    })
}
pub(crate) unsafe fn remap_lookup_impl(
    rel: *mut HostRel,
    entry: &CSiftPartitionEntry,
    ver: u64,
    tid: u64,
    tail_out: *mut CSiftPartTailView,
    rebuilt: &mut bool,
) -> Result<CSiftCdRemap, SiftError> {
    unsafe {
        *rebuilt = false;
        let e = &*entry;
        let (loc, relhash) = rel_loc_and_hash(rel);
        let cd_appends = sift_part_cd_appends(&loc, e.part_id as u32);
        let slot = find_current(&loc, e, cd_appends);
        if slot.found {
            if !slot_may_contain(&slot, tid) {
                return Ok(CSiftCdRemap::default());
            }
            let hit = sift_cd_remap_by_new(slot.remap, tid);
            if hit.is_null() {
                return Ok(CSiftCdRemap::default());
            }
            let res = *hit;
            if !tail_out.is_null() {
                *tail_out = FromZeros::new_zeroed();
                (*tail_out).has_col_delta = slot.has_col_delta;
                (*tail_out).col_delta.npages = slot.cd_npages;
            }
            return Ok(res);
        }
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        read_tail_captured(rel, entry, ver, &mut tv)?;
        if !tv.has_col_delta {
            store_empty_remap(&loc, relhash, e, cd_appends)?;
            return Ok(CSiftCdRemap::default());
        }
        let anchor = cd_anchor_of(&tv);
        if (anchor.flags & CD_LA_INDEXED_DIR) != 0 {
            if CD_REMAPS_INITED.with(Cell::get) {
                let key = CdRemapKey {
                    spc_oid: loc.spc_oid,
                    db_oid: loc.db_oid,
                    rel_number: loc.rel_number,
                    part_id: e.part_id,
                };
                if let Some(addr) = CD_REMAP_CACHE.with(|c| c.borrow_mut().drop_key(key)) {
                    delete_cx(addr);
                }
            }
            let res = indexed_point_lookup(rel, e, &tv, ver, tid)?;
            if res.part_gen != 0 && !tail_out.is_null() {
                *tail_out = tv;
            }
            return Ok(res);
        }
        let b = cd_remap_build(rel, e, &tv, ver, rebuilt)?;
        let hit = sift_cd_remap_by_new(b.map, tid);
        let res = if hit.is_null() {
            CSiftCdRemap::default()
        } else {
            *hit
        };
        if res.part_gen != 0 && !tail_out.is_null() {
            *tail_out = tv;
        }
        store_built_remap(&loc, relhash, e, cd_appends, anchor.npages, b)?;
        Ok(res)
    }
}
pub(crate) struct RemapIsCurrentImplArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) entry: *const CSiftPartitionEntry,
    pub(crate) part_gen: u64,
    pub(crate) granule_id: u32,
    pub(crate) row: u16,
    pub(crate) raw_tid: u64,
    pub(crate) tail_out: *mut CSiftPartTailView,
    pub(crate) rebuilt: &'a0 mut bool,
}
pub(crate) unsafe fn remap_is_current_impl(
    RemapIsCurrentImplArgs {
        rel,
        entry,
        part_gen,
        granule_id,
        row,
        raw_tid,
        tail_out,
        rebuilt,
    }: RemapIsCurrentImplArgs<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        *rebuilt = false;
        let e = &*entry;
        let (loc, relhash) = rel_loc_and_hash(rel);
        let cd_appends = sift_part_cd_appends(&loc, e.part_id as u32);
        let slot = find_current(&loc, e, cd_appends);
        if slot.found {
            let current = !slot.has_col_delta
                || slot.remap.is_null()
                || !sift_cd_remap_supersedes(slot.remap, part_gen, granule_id, row, raw_tid);
            if current && !tail_out.is_null() {
                *tail_out = FromZeros::new_zeroed();
                (*tail_out).has_col_delta = slot.has_col_delta;
                (*tail_out).col_delta.npages = slot.cd_npages;
            }
            return Ok(current);
        }
        let mut tv: CSiftPartTailView = FromZeros::new_zeroed();
        read_tail_captured(rel, entry, 0, &mut tv)?;
        if !tv.has_col_delta {
            store_empty_remap(&loc, relhash, e, cd_appends)?;
            sift_pg_base::guard::write_opt(tail_out, tv);
            return Ok(true);
        }
        let anchor = cd_anchor_of(&tv);
        if (anchor.flags & CD_LA_INDEXED_DIR) != 0 {
            let mut target = CSiftColDeltaTarget {
                part_gen,
                granule_id,
                row_ordinal: row,
                tid: 0,
            };
            let mut ops: CCdOps = FromZeros::new_zeroed();
            sift_col_delta_ops_make(&mut ops, ptr::null_mut(), committed_or_current_cb);
            let mut peb = SiftErrBuf::default();
            let pst = sift_cd_pg_col_delta_point_try(SiftCdPgColDeltaPointTryArgs {
                rel,
                part_id: e.part_id,
                tv: &tv,
                ver: 0,
                target: &mut target,
                ops: &ops,
                collector: ptr::null_mut(),
                err: &mut peb,
            });
            sift_pg_base::pg::error::check_status(pst, &peb)?;
            let current = target.tid == 0 || target.tid == raw_tid;
            if current && !tail_out.is_null() {
                *tail_out = tv;
            }
            return Ok(current);
        }
        let b = cd_remap_build(rel, e, &tv, 0, rebuilt)?;
        let current = !sift_cd_remap_supersedes(b.map, part_gen, granule_id, row, raw_tid);
        if current && !tail_out.is_null() {
            *tail_out = tv;
        }
        store_built_remap(&loc, relhash, e, cd_appends, anchor.npages, b)?;
        Ok(current)
    }
}
pub(crate) struct SiftCdiRemapIsCurrentArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) entry: *const CSiftPartitionEntry,
    pub(crate) part_gen: u64,
    pub(crate) granule_id: u32,
    pub(crate) row: u16,
    pub(crate) raw_tid: u64,
    pub(crate) tail_out: *mut CSiftPartTailView,
    pub(crate) rebuilt: &'a0 mut bool,
}
pub(crate) unsafe fn sift_cdi_remap_is_current(
    SiftCdiRemapIsCurrentArgs {
        rel,
        entry,
        part_gen,
        granule_id,
        row,
        raw_tid,
        tail_out,
        rebuilt,
    }: SiftCdiRemapIsCurrentArgs<'_>,
) -> bool {
    run_pg_out(rel, false, || unsafe {
        remap_is_current_impl(RemapIsCurrentImplArgs {
            rel,
            entry,
            part_gen,
            granule_id,
            row,
            raw_tid,
            tail_out,
            rebuilt,
        })
    })
}
