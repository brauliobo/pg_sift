//! Bounded per-backend column delta TID remap cache orchestration
//! (replaces `src/host_pg/f2_coldelta_pg_remap.c`).

use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::mem::zeroed;
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::col_delta::remap_cache::{
    CdRemapCache, CdRemapEntry, CdRemapKey, RemapWriters, remap_tid_bounds, tid_bloom_bits,
};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaTarget;
use crate::f2_storage::col_delta::srv_scan::remap_load_ops_impl;
use crate::f2_storage::col_delta::{
    CCdOps, CD_LA_INDEXED_DIR, McxtGuard, cd_anchor_of, run_pg_out, sift_cd_pg_col_delta_point_try,
    sift_cd_pg_mcxt_op, sift_cd_pg_part_tail_read_captured_try, sift_cd_pg_rel_info,
    sift_cd_pg_remap_init_try, sift_cd_pg_xid_status, sift_col_delta_ops_make, sift_f2_inval_hits,
    sift_host_mcxt_register_cb, sift_part_cd_appends, sift_r3_host_alloc_exact_cx,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::err_from_buf;
use crate::r3_core_ffi::cachebudget::sift_r3_host_mcxt_allocated;
use crate::r3_core_ffi::cachebudget_evict::{
    sift_cache_cx_bytes, sift_cache_limit_bytes, sift_cache_tick,
};
use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
use crate::r3_f2_fm_ffi::col_delta_idx::remap::{sift_cd_remap_by_new, sift_cd_remap_supersedes};
use crate::r3_f2_fm_ffi::col_delta_idx::{CSiftCdRemap, CSiftCdRemapMap};
use crate::r3_f2_gp_ffi::gbuf_ffi::{sift_cache_adopt_in, sift_cache_commit, sift_cache_room};
use crate::r3_f2_pc_ffi::pg_alloc_in;

thread_local! {
    static CD_REMAP_CACHE: RefCell<CdRemapCache> = RefCell::new(CdRemapCache::new());
    static CD_REMAPS_CX: Cell<usize> = const { Cell::new(0) };
    static CD_REMAPS_INITED: Cell<bool> = const { Cell::new(false) };
}

fn delete_cx(addr: usize) {
    if addr != 0 {
        // SAFETY: `addr` is a PG `MemoryContext` owned by `CD_REMAP_CACHE`.
        unsafe { sift_cache_delete_context(addr as *mut c_void) };
    }
}

pub(crate) unsafe extern "C" fn committed_or_current_cb(
    _ctx: *mut c_void,
    xmin: u32,
    _cid: u32,
) -> bool {
    let mut is_cur = false;
    let mut did_commit = false;
    // SAFETY: reads PG transaction commit status.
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
    // SAFETY: `ctx` points to live `RemapWriters` owned by `cd_remap_build`.
    let w = unsafe { &mut *ctx.cast::<RemapWriters>() };
    if w.last != 0 && w.last == xmin {
        return w.last_visible;
    }
    let mut is_cur = false;
    let mut in_prog = false;
    let mut did_commit = false;
    let mut top = 0u32;
    let mut open_max = 0i32;
    // SAFETY: reads PG transaction status.
    unsafe {
        sift_cd_pg_xid_status(
            xmin,
            &mut is_cur,
            &mut in_prog,
            &mut did_commit,
            &mut top,
            &mut open_max,
        );
    }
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
    // SAFETY: checks topmost and subxid commit state.
    let top_vis = unsafe { committed_or_current_cb(ptr::null_mut(), top, cid) };
    // SAFETY: checks subxid commit state.
    let vis = unsafe { committed_or_current_cb(ptr::null_mut(), xmin, cid) };
    w.last = xmin;
    w.last_visible = vis;
    w.note(top, top_vis, open_max.max(0) as usize);
    vis
}

/// # Safety
/// Cachebudget callback registered in `src/host_pg/f2_coldelta_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_remap_oldest_cb(_ctx: *mut c_void) -> u64 {
    CD_REMAP_CACHE.with(|c| c.borrow().oldest_tick())
}

/// # Safety
/// Cachebudget callback registered in `src/host_pg/f2_coldelta_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_remap_evict_one_cb(_ctx: *mut c_void) -> bool {
    let victim = CD_REMAP_CACHE.with(|c| c.borrow_mut().evict_one());
    if let Some(addr) = victim {
        delete_cx(addr);
        true
    } else {
        false
    }
}

/// # Safety
/// Cachebudget callback registered in `src/host_pg/f2_coldelta_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_remap_bytes_cb(_ctx: *mut c_void) -> usize {
    let cx = CD_REMAPS_CX.with(Cell::get);
    if cx != 0 {
        // SAFETY: `cx` is the live root remap `MemoryContext`.
        unsafe { sift_cache_cx_bytes(cx as *mut c_void) }
    } else {
        0
    }
}

/// # Safety
/// Relcache invalidation callback registered in `src/host_pg/f2_coldelta_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_remap_inval_cb(hashvalue: u32) {
    if !CD_REMAPS_INITED.with(Cell::get) {
        return;
    }
    let to_del = CD_REMAP_CACHE.with(|c| {
        c.borrow_mut().invalidate(hashvalue, |rh, hv| {
            // SAFETY: non-throwing relhash matcher.
            unsafe { sift_f2_inval_hits(rh, hv) }
        })
    });
    for addr in to_del {
        delete_cx(addr);
    }
}

/// # Safety
/// Xact callback registered in `src/host_pg/f2_coldelta_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_remap_xact_end_cb(commit: bool) {
    remap_own_end(commit);
}

/// # Safety
/// Subxact callback registered in `src/host_pg/f2_coldelta_pg.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cd_remap_sub_abort_cb() {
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

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_remap_drop_own`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_remap_drop_own() {
    remap_own_end(false);
}

fn ensure_remap_inited() -> Result<(), SiftError> {
    if CD_REMAPS_INITED.with(Cell::get) {
        return Ok(());
    }
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: creates root cache context and registers PG callbacks under `SIFT_HOST_TRY`.
    let st = unsafe { sift_cd_pg_remap_init_try(&mut cx, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    CD_REMAPS_CX.with(|c| c.set(cx as usize));
    CD_REMAPS_INITED.with(|c| c.set(true));
    Ok(())
}

struct SlotHit {
    found: bool,
    has_col_delta: bool,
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
        match cache.find_current(key, entry.manifest_gen, cd_appends, tick, |xid| {
            // SAFETY: non-throwing transaction status check.
            unsafe { committed_or_current_cb(ptr::null_mut(), xid, 0) }
        }) {
            Some(s) => SlotHit {
                found: true,
                has_col_delta: s.has_col_delta,
                remap: s.remap_addr as *const CSiftCdRemapMap,
                tid_min: s.new_tid_min,
                tid_max: s.new_tid_max,
                tid_bloom: s.new_tid_bloom,
            },
            None => SlotHit {
                found: false,
                has_col_delta: false,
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

#[allow(clippy::too_many_arguments)]
unsafe fn remap_store(
    loc: &CRelFileLocator,
    relhash: u32,
    entry: &CSiftPartitionEntry,
    cd_appends: u64,
    has_col_delta: bool,
    cx: *mut c_void,
    map: *mut CSiftCdRemapMap,
    writers: Option<RemapWriters>,
    tid_min: u64,
    tid_max: u64,
    tid_bloom: u64,
) -> Result<(), SiftError> {
    let limit = sift_cache_limit_bytes();
    // SAFETY: `cx` is null or a valid PG `MemoryContext`.
    let bytes = if cx.is_null() {
        0
    } else {
        unsafe { sift_r3_host_mcxt_allocated(cx, true) }
    };
    let untracked = writers.as_ref().is_some_and(|w| w.untracked);
    if limit == 0 || untracked {
        delete_cx(cx as usize);
        return Ok(());
    }
    ensure_remap_inited()?;
    // SAFETY: `sift_cache_room` checks budget and evicts as needed.
    if bytes > 0 && (bytes > limit / 4 || !unsafe { sift_cache_room(bytes) }) {
        delete_cx(cx as usize);
        return Ok(());
    }
    if !cx.is_null() {
        let parent = CD_REMAPS_CX.with(Cell::get) as *mut c_void;
        // SAFETY: adopts `cx` into the root remap cache context.
        unsafe { sift_cache_adopt_in(cx.cast(), parent.cast()) };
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
    // SAFETY: commits budget accounting; drops entry on failure.
    if !unsafe { sift_cache_commit() } {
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

fn point_lookup_raw(
    rel: *mut c_void,
    part_id: u64,
    tv: *const CSiftPartTailView,
    ver: u64,
    target: &mut CSiftColDeltaTarget,
    ops: &CCdOps,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: calls `sift_col_delta_point` under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_cd_pg_col_delta_point_try(rel, part_id, tv, ver, target, ops, ptr::null_mut(), &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

fn rel_loc_and_hash(rel: *mut c_void) -> (CRelFileLocator, u32) {
    let mut loc = CRelFileLocator::default();
    let mut relhash = 0u32;
    // SAFETY: reads relation locator and hash.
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
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    ver: u64,
    out: *mut CSiftPartTailView,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: reads captured tail view under `SIFT_HOST_TRY`.
    let st = unsafe { sift_cd_pg_part_tail_read_captured_try(rel, entry, ver, out, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

fn store_empty_remap(
    loc: &CRelFileLocator,
    relhash: u32,
    e: &CSiftPartitionEntry,
    cd_appends: u64,
) -> Result<(), SiftError> {
    // SAFETY: stores negative cache entry.
    unsafe {
        remap_store(
            loc,
            relhash,
            e,
            cd_appends,
            false,
            ptr::null_mut(),
            ptr::null_mut(),
            None,
            0,
            0,
            0,
        )
    }
}

fn store_built_remap(
    loc: &CRelFileLocator,
    relhash: u32,
    e: &CSiftPartitionEntry,
    cd_appends: u64,
    b: RemapBuild,
) -> Result<(), SiftError> {
    // SAFETY: adopts built remap context into cache.
    unsafe {
        remap_store(
            loc,
            relhash,
            e,
            cd_appends,
            true,
            b.cx,
            b.map,
            Some(b.writers),
            b.tid_min,
            b.tid_max,
            b.tid_bloom,
        )
    }
}

unsafe fn indexed_point_lookup(
    rel: *mut c_void,
    entry: &CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    ver: u64,
    tid: u64,
) -> Result<CSiftCdRemap, SiftError> {
    let mut target = CSiftColDeltaTarget {
        part_gen: 0,
        granule_id: 0,
        row_ordinal: 0,
        tid,
    };
    // SAFETY: `CCdOps` initialized by `sift_col_delta_ops_make`.
    let mut ops: CCdOps = unsafe { zeroed() };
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
    cx: *mut c_void,
    writers: RemapWriters,
    map: *mut CSiftCdRemapMap,
    tid_min: u64,
    tid_max: u64,
    tid_bloom: u64,
}

unsafe extern "C" fn writers_abort_cb(arg: *mut c_void) {
    // SAFETY: `arg` points to a `*mut RemapWriters` slot inside the context.
    let slot = unsafe { &mut *arg.cast::<*mut RemapWriters>() };
    if !slot.is_null() {
        // SAFETY: frees boxed `RemapWriters` if context resets on error.
        unsafe { drop(Box::from_raw(*slot)) };
        *slot = ptr::null_mut();
    }
}

unsafe fn cd_remap_build(
    rel: *mut c_void,
    entry: &CSiftPartitionEntry,
    tv: &CSiftPartTailView,
    ver: u64,
    rebuilt: *mut bool,
) -> Result<RemapBuild, SiftError> {
    if !rebuilt.is_null() {
        // SAFETY: `rebuilt` is writable.
        unsafe { *rebuilt = true };
    }
    // SAFETY: gets `CurrentMemoryContext`.
    let cur = unsafe { sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
    let mut cx = ptr::null_mut();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates child AllocSet context under `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_r3_host_alloc_exact_cx(cur, c"sift partition TID remaps".as_ptr(), &mut cx, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let slot = pg_alloc_in(cx, core::mem::size_of::<*mut RemapWriters>(), true)?
        .cast::<*mut RemapWriters>();
    let w_raw = Box::into_raw(Box::new(RemapWriters::new()));
    // SAFETY: stores raw pointer so reset callback frees it if `remap_load_ops_impl` fails.
    unsafe { *slot = w_raw };
    let mut cb_eb = SiftErrBuf::zeroed();
    // SAFETY: registers reset callback on `cx`.
    let cst =
        unsafe { sift_host_mcxt_register_cb(cx.cast(), writers_abort_cb, slot.cast(), &mut cb_eb) };
    if cst != SiftStatus::Ok {
        // SAFETY: frees `w_raw` and `cx` on error.
        unsafe {
            *slot = ptr::null_mut();
            drop(Box::from_raw(w_raw));
        }
        delete_cx(cx as usize);
        return Err(err_from_buf(cst, &cb_eb));
    }
    let map = {
        // SAFETY: switches into `cx` and restores on drop.
        let _g = unsafe { McxtGuard::switch_to(cx) };
        // SAFETY: `CCdOps` initialized by `sift_col_delta_ops_make`.
        let mut ops: CCdOps = unsafe { zeroed() };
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
    // SAFETY: disarms reset callback and reclaims `RemapWriters` into Rust value.
    let writers = unsafe {
        *slot = ptr::null_mut();
        *Box::from_raw(w_raw)
    };
    let (mut tid_min, mut tid_max, mut tid_bloom) = (0u64, 0u64, 0u64);
    if !map.is_null() {
        // SAFETY: `map` is valid `CSiftCdRemapMap`.
        let mref = unsafe { &*map };
        if mref.n > 0 {
            let n = mref.n as usize;
            let mut tids = Vec::with_capacity(n);
            for i in 0..n {
                // SAFETY: `by_new` has `n` entries.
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
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    ver: u64,
    tid: u64,
    tail_out: *mut CSiftPartTailView,
    rebuilt: *mut bool,
) -> Result<CSiftCdRemap, SiftError> {
    if !rebuilt.is_null() {
        // SAFETY: `rebuilt` is writable.
        unsafe { *rebuilt = false };
    }
    // SAFETY: `entry` is valid.
    let e = unsafe { &*entry };
    let (loc, relhash) = rel_loc_and_hash(rel);
    // SAFETY: reads partition column-delta append counter.
    let cd_appends = unsafe { sift_part_cd_appends(&loc, e.part_id as u32) };
    let slot = find_current(&loc, e, cd_appends);
    if slot.found {
        if !slot_may_contain(&slot, tid) {
            return Ok(CSiftCdRemap::default());
        }
        // SAFETY: `slot.remap` is valid while cached.
        let hit = unsafe { sift_cd_remap_by_new(slot.remap, tid) };
        if hit.is_null() {
            return Ok(CSiftCdRemap::default());
        }
        // SAFETY: `hit` is valid `CSiftCdRemap`.
        let res = unsafe { *hit };
        if !tail_out.is_null() {
            read_tail_captured(rel, entry, ver, tail_out)?;
        }
        return Ok(res);
    }
    // SAFETY: `CSiftPartTailView` is POD.
    let mut tv: CSiftPartTailView = unsafe { zeroed() };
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
        let res = unsafe { indexed_point_lookup(rel, e, &tv, ver, tid)? };
        if res.part_gen != 0 && !tail_out.is_null() {
            // SAFETY: `tail_out` is writable.
            unsafe { *tail_out = tv };
        }
        return Ok(res);
    }
    let b = unsafe { cd_remap_build(rel, e, &tv, ver, rebuilt)? };
    // SAFETY: `b.map` is null or valid `CSiftCdRemapMap`.
    let hit = unsafe { sift_cd_remap_by_new(b.map, tid) };
    // SAFETY: `hit` is non-null when found.
    let res = if hit.is_null() {
        CSiftCdRemap::default()
    } else {
        unsafe { *hit }
    };
    if res.part_gen != 0 && !tail_out.is_null() {
        // SAFETY: `tail_out` is writable.
        unsafe { *tail_out = tv };
    }
    store_built_remap(&loc, relhash, e, cd_appends, b)?;
    Ok(res)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn remap_is_current_impl(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    part_gen: u64,
    granule_id: u32,
    row: u16,
    raw_tid: u64,
    tail_out: *mut CSiftPartTailView,
    rebuilt: *mut bool,
) -> Result<bool, SiftError> {
    if !rebuilt.is_null() {
        // SAFETY: `rebuilt` is writable.
        unsafe { *rebuilt = false };
    }
    // SAFETY: `entry` is valid.
    let e = unsafe { &*entry };
    let (loc, relhash) = rel_loc_and_hash(rel);
    // SAFETY: reads partition column-delta append counter.
    let cd_appends = unsafe { sift_part_cd_appends(&loc, e.part_id as u32) };
    let slot = find_current(&loc, e, cd_appends);
    if slot.found {
        let current = !slot.has_col_delta
            || slot.remap.is_null()
            // SAFETY: `slot.remap` is valid while cached.
            || !unsafe { sift_cd_remap_supersedes(slot.remap, part_gen, granule_id, row, raw_tid) };
        if current && !tail_out.is_null() {
            read_tail_captured(rel, entry, 0, tail_out)?;
        }
        return Ok(current);
    }
    // SAFETY: `CSiftPartTailView` is POD.
    let mut tv: CSiftPartTailView = unsafe { zeroed() };
    read_tail_captured(rel, entry, 0, &mut tv)?;
    if !tv.has_col_delta {
        store_empty_remap(&loc, relhash, e, cd_appends)?;
        if !tail_out.is_null() {
            // SAFETY: `tail_out` is writable.
            unsafe { *tail_out = tv };
        }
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
        // SAFETY: `CCdOps` initialized by `sift_col_delta_ops_make`.
        let mut ops: CCdOps = unsafe { zeroed() };
        unsafe { sift_col_delta_ops_make(&mut ops, ptr::null_mut(), committed_or_current_cb) };
        let mut peb = SiftErrBuf::zeroed();
        // SAFETY: calls `sift_col_delta_point` under `SIFT_HOST_TRY`.
        let pst = unsafe {
            sift_cd_pg_col_delta_point_try(
                rel,
                e.part_id,
                &tv,
                0,
                &mut target,
                &ops,
                ptr::null_mut(),
                &mut peb,
            )
        };
        if pst != SiftStatus::Ok {
            return Err(err_from_buf(pst, &peb));
        }
        let current = target.tid == 0 || target.tid == raw_tid;
        if current && !tail_out.is_null() {
            // SAFETY: `tail_out` is writable.
            unsafe { *tail_out = tv };
        }
        return Ok(current);
    }
    let b = unsafe { cd_remap_build(rel, e, &tv, 0, rebuilt)? };
    // SAFETY: `b.map` is null or valid `CSiftCdRemapMap`.
    let current = !unsafe { sift_cd_remap_supersedes(b.map, part_gen, granule_id, row, raw_tid) };
    if current && !tail_out.is_null() {
        // SAFETY: `tail_out` is writable.
        unsafe { *tail_out = tv };
    }
    store_built_remap(&loc, relhash, e, cd_appends, b)?;
    Ok(current)
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_remap_lookup`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_remap_lookup(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    ver: u64,
    tid: u64,
    tail_out: *mut CSiftPartTailView,
    rebuilt: *mut bool,
) -> CSiftCdRemap {
    run_pg_out(rel, CSiftCdRemap::default(), || {
        // SAFETY: caller guarantees valid pointers.
        unsafe { remap_lookup_impl(rel, entry, ver, tid, tail_out, rebuilt) }
    })
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_cdi_remap_is_current`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdi_remap_is_current(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    part_gen: u64,
    granule_id: u32,
    row: u16,
    raw_tid: u64,
    tail_out: *mut CSiftPartTailView,
    rebuilt: *mut bool,
) -> bool {
    run_pg_out(rel, false, || {
        // SAFETY: caller guarantees valid pointers.
        unsafe {
            remap_is_current_impl(
                rel, entry, part_gen, granule_id, row, raw_tid, tail_out, rebuilt,
            )
        }
    })
}
