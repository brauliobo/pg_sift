//! Safe-backed 4-bucket LRU part-pin cache (`sift_f2_l0::gbuf_algo::PinCacheTable`)
//! and single-row granule record builder replacing lines 200-730 of `src/col/f2/gbuf/pg.c`.

use crate::r3_core_ffi::cachebudget_evict::{
    sift_cache_limit_bytes, sift_cache_scan_bytes, sift_cache_tick,
};
pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_cache_retire_context;
use crate::r3_core_ffi::memtrack::sift_mem_release_os;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::FROZEN_XID;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_l0::gbuf_algo::{PinCacheKey, PinCacheTable, encode_single_row_granule_rec};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::f2d_storage_ffi::granule_abi::CStrCell;
use crate::ffi_guard;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_gp_ffi::gbuf_ffi::dv::sift_f2_pin_take_desc;
use crate::r3_f2_gp_ffi::gbuf_ffi::{
    CGbufPtr, CPinPtr, sift_cache_adopt_in_raw, sift_cache_commit, sift_cache_delete_cx_raw,
    sift_cache_resync_context,
};
use crate::r3_f2_gp_ffi::granule_abi::{SIFT_CELL_F8, SIFT_CELL_INT, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::p1_codecs_ffi::sift_r3_p1_ctx_mem_allocated;
use crate::r3_f2_gp_ffi::rowbuf_ffi::CRowBuf;
use crate::r3_f2_gp_ffi::uniq_ffi::sift_r3_uniq_top_xact_cx;
use crate::r3_f2_gp_ffi::{scope_alloc, write_opt};

#[inline]
unsafe fn desc_is_slab(d: *const CPartDesc) -> bool {
    // SAFETY: `ext_flags` is at byte offset 9 of `SiftPartDesc` (high byte of `CPartDesc::level`).
    let ext_flags = unsafe { ((*d).level >> 8) as u8 };
    (ext_flags & SIFT_PART_EXT_SLAB) != 0
}

thread_local! {
    static PIN_CACHE: RefCell<PinCacheTable<usize>> = RefCell::new(PinCacheTable::new());
}

use crate::f2d_storage_ffi::f2_root_scan_ffi::locate::{
    f2_locate_forget, f2_locate_invalidate, f2_locate_invalidate_hits,
};

use crate::f2d_storage_ffi::stor_pg::{
    sift_f2_gbuf_track_xact, sift_f2_pin_track_xact, sift_f2_pin_untrack_xact,
    sift_r3_gb_pin_build_try, sift_r3_gb_pin_cache_cx_try, sift_r3_gb_rel_key_info,
    sift_r3_gb_single_row_init_try, sift_r3_gb_stats_pin,
};
#[inline]
unsafe fn sift_f2_inval_hits(relhash: u32, hashvalue: u32) -> bool {
    unsafe { crate::f2::storage::col_delta::sift_f2_inval_hits(relhash, hashvalue) }
}

#[inline]
fn slot_from_entry(entry: *mut c_void) -> Option<usize> {
    let raw = entry as usize;
    raw.checked_sub(1)
}

#[inline]
fn entry_from_slot(slot: usize) -> *mut c_void {
    (slot + 1) as *mut c_void
}

#[inline]
unsafe fn pin_key_of(rel: *mut c_void, store: *const c_void, d: *const CPartDesc) -> PinCacheKey {
    let (mut spc, mut db, mut rnum, mut _rid, mut shash) = (0u32, 0u32, 0u32, 0u32, 0u32);
    // SAFETY: `rel` and `store` are valid non-null PG pointers.
    unsafe {
        sift_r3_gb_rel_key_info(
            rel, store, &mut spc, &mut db, &mut rnum, &mut _rid, &mut shash,
        );
        let desc = &*d;
        PinCacheKey {
            spc_oid: spc,
            db_oid: db,
            rel_number: rnum,
            part_gen: desc.part_gen,
            header_blk: desc.header_blk,
            schema_hash: shash,
        }
    }
}

unsafe fn make_pin_uncached(pin_p: *mut c_void) -> *mut c_void {
    let pin = CPinPtr(pin_p.cast());
    // SAFETY: adopts pin context into `TopTransactionContext` and tracks xact cleanup.
    unsafe {
        sift_cache_adopt_in_raw(pin.cx(), sift_r3_uniq_top_xact_cx());
        *pin.uncached_mut() = true;
        *pin.refcnt_mut() = 1;
        *pin.lru_tick_mut() = sift_cache_tick();
        sift_f2_pin_track_xact(pin_p);
    }
    pin_p
}

#[inline]
unsafe fn delete_pin_cx(pin_addr: usize) {
    let pin = CPinPtr(pin_addr as *mut u8);
    // SAFETY: `pin` is idle and removed from `PIN_CACHE`; deleting its context frees it.
    unsafe { sift_cache_delete_cx_raw(pin.cx()) };
}

/// # Safety
/// Called by `sift_cache_register` (`r3_pin_kind.oldest`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_oldest(_ctx: *mut c_void) -> u64 {
    PIN_CACHE.with(|c| c.borrow_mut().oldest_tick())
}

/// # Safety
/// Called by `sift_cache_register` (`r3_pin_kind.evict_one`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_evict_one(_ctx: *mut c_void) -> bool {
    let victim = PIN_CACHE.with(|c| c.borrow_mut().evict_one());
    if let Some(pin_addr) = victim {
        // SAFETY: `pin_addr` was evicted from `PIN_CACHE` with `refcnt == 0`.
        unsafe { delete_pin_cx(pin_addr) };
        true
    } else {
        false
    }
}

fn invalidate_rel_impl(relid: u32) {
    let (to_free, to_stale) = PIN_CACHE.with(|c| {
        c.borrow_mut().invalidate(relid, |pin_addr| {
            // SAFETY: live pin pointer stored in `PIN_CACHE`.
            unsafe { CPinPtr(pin_addr as *mut u8).refcnt() == 0 }
        })
    });
    for pin_addr in to_stale {
        // SAFETY: pin has `refcnt > 0`; marking stale defers eviction to `release`.
        unsafe { *CPinPtr(pin_addr as *mut u8).stale_mut() = true };
    }
    for pin_addr in to_free {
        // SAFETY: idle pin removed from `PIN_CACHE`.
        unsafe { delete_pin_cx(pin_addr) };
    }
}

/// # Safety
/// Called by `sift_cache_register` (`r3_pin_kind.evict_all`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_evict_all(_ctx: *mut c_void) {
    invalidate_rel_impl(0);
}

/// # Safety
/// Relcache invalidation callback (`r3_gbuf_invalidate`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_invalidate(hashvalue: u32) {
    if hashvalue == 0 {
        invalidate_rel_impl(0);
        // SAFETY: calls `f2_locate_invalidate(InvalidOid)`.
        unsafe { f2_locate_invalidate(0) };
        return;
    }
    let rels = PIN_CACHE.with(|c| {
        c.borrow().matching_rels(|rh| {
            // SAFETY: `sift_f2_inval_hits` is pure non-throwing.
            unsafe { sift_f2_inval_hits(rh, hashvalue) }
        })
    });
    for relid in rels {
        invalidate_rel_impl(relid);
    }
    // SAFETY: forwards invalidation to locate cache.
    unsafe { f2_locate_invalidate_hits(hashvalue) };
}

/// # Safety
/// Replaces `sift_f2_pin_cache_off`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_cache_off(off: bool) {
    PIN_CACHE.with(|c| c.borrow_mut().cache_off = off);
}

/// # Safety
/// Replaces `sift_f2_pin_mark_scan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_mark_scan(pin_p: *mut c_void) {
    if pin_p.is_null() {
        return;
    }
    let pin = CPinPtr(pin_p.cast());
    // SAFETY: `pin_p` is non-null; reads `uncached` and `entry`.
    let (uncached, entry) = unsafe { (pin.uncached(), pin.entry()) };
    if uncached {
        return;
    }
    if let Some(id) = slot_from_entry(entry) {
        PIN_CACHE.with(|c| c.borrow_mut().mark_scan(id));
    }
}

/// # Safety
/// Replaces `sift_f2_pin_is_cached`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_is_cached(
    rel: *mut c_void,
    store: *const c_void,
    d: *const CPartDesc,
) -> bool {
    // SAFETY: `d` is valid; checks slab flag.
    if unsafe { desc_is_slab(d) } {
        return false;
    }
    let empty = PIN_CACHE.with(|c| c.borrow().is_empty());
    if empty {
        return false;
    }
    // SAFETY: extracts `PinCacheKey` from valid `rel`, `store`, `d`.
    let key = unsafe { pin_key_of(rel, store, d) };
    PIN_CACHE.with(|c| c.borrow().contains_key(&key))
}

/// # Safety
/// Replaces `sift_f2_pin_uncache`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_uncache(pin_p: *mut c_void) {
    if pin_p.is_null() {
        return;
    }
    let pin = CPinPtr(pin_p.cast());
    // SAFETY: reads `uncached`, `entry`, `refcnt`, `cx` on valid `pin_p`.
    let (uncached, entry, is_idle, cx) =
        unsafe { (pin.uncached(), pin.entry(), pin.refcnt() == 0, pin.cx()) };
    if uncached {
        return;
    }
    let Some(id) = slot_from_entry(entry) else {
        return;
    };
    let removed = PIN_CACHE.with(|c| c.borrow_mut().uncache_slot(id, is_idle));
    if removed.is_none() {
        return;
    }
    if is_idle {
        // SAFETY: `pin` is idle and removed from cache.
        unsafe { sift_cache_delete_cx_raw(cx) };
    } else {
        // SAFETY: detaches active pin from cache and retires its context from budget.
        unsafe {
            *pin.entry_mut() = ptr::null_mut();
            *pin.uncached_mut() = true;
            sift_cache_retire_context(cx);
        }
    }
}

/// # Safety
/// Replaces `sift_f2_gbuf_forget`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_forget(rel: *mut c_void) {
    let (mut spc, mut db, mut rnum, mut relid, mut shash) = (0u32, 0u32, 0u32, 0u32, 0u32);
    // SAFETY: `rel` is a valid `Relation`; null `store` leaves `shash = 0`.
    unsafe {
        sift_r3_gb_rel_key_info(
            rel,
            ptr::null(),
            &mut spc,
            &mut db,
            &mut rnum,
            &mut relid,
            &mut shash,
        );
    }
    let (to_free, to_detach) = PIN_CACHE.with(|c| {
        c.borrow_mut().forget_rel(relid, |pin_addr| {
            // SAFETY: pin stored in `PIN_CACHE`.
            unsafe { CPinPtr(pin_addr as *mut u8).refcnt() == 0 }
        })
    });
    for pin_addr in to_detach {
        let pin = CPinPtr(pin_addr as *mut u8);
        // SAFETY: active pin detached from cache.
        unsafe {
            *pin.entry_mut() = ptr::null_mut();
            *pin.uncached_mut() = true;
        }
    }
    for pin_addr in to_free {
        // SAFETY: idle pin removed from cache.
        unsafe { delete_pin_cx(pin_addr) };
    }
    #[repr(C)]
    struct CLoc(u32, u32, u32);
    let loc = CLoc(spc, db, rnum);
    // SAFETY: forwards forget to locate cache.
    unsafe { f2_locate_forget((&raw const loc).cast()) };
}

/// # Safety
/// Replaces `sift_f2_pin_release`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_release(pin_p: *mut c_void) {
    let pin = CPinPtr(pin_p.cast());
    // SAFETY: `pin_p` is valid with `refcnt > 0`.
    unsafe {
        let rc = pin.refcnt().saturating_sub(1);
        *pin.refcnt_mut() = rc;
        if rc > 0 {
            return;
        }
        sift_cache_delete_cx_raw(*pin.dv_old());
        *pin.dv_old() = ptr::null_mut();
        if pin.uncached() {
            sift_f2_pin_untrack_xact(pin_p);
            sift_cache_delete_cx_raw(pin.cx());
            return;
        }
    }
    // SAFETY: reads `stale`, `entry`, `cx` on valid cached `pin_p`.
    let (stale, entry, cx, heavy) = unsafe {
        (
            pin.stale(),
            pin.entry(),
            pin.cx(),
            !pin.rescan().is_null() || !pin.tdir().is_null(),
        )
    };
    let Some(id) = slot_from_entry(entry) else {
        return;
    };
    let limit = sift_cache_limit_bytes();
    if stale || limit == 0 {
        let _ = PIN_CACHE.with(|c| c.borrow_mut().remove_slot(id));
        // SAFETY: idle pin removed from cache.
        unsafe { sift_cache_delete_cx_raw(cx) };
        return;
    }
    // SAFETY: queries allocated bytes, resyncs context, and advances tick.
    let (bytes, tick, scan_limit) = unsafe {
        let b = sift_r3_p1_ctx_mem_allocated(cx);
        sift_cache_resync_context(cx);
        let t = sift_cache_tick();
        *pin.lru_tick_mut() = t;
        (b, t, sift_cache_scan_bytes())
    };
    let (evicted, freed) = PIN_CACHE.with(|c| {
        let mut tbl = c.borrow_mut();
        tbl.enter_idle(id, bytes, tick, heavy);
        tbl.trim(limit, scan_limit)
    });
    for p in evicted {
        // SAFETY: idle pin evicted during trim.
        unsafe { delete_pin_cx(p) };
    }
    // SAFETY: advises OS on freed idle bytes and checks global cache budget.
    unsafe {
        sift_mem_release_os(freed);
        if !sift_cache_commit() {
            let removed = PIN_CACHE.with(|c| {
                let mut tbl = c.borrow_mut();
                if tbl.remove_slot(id).is_some() {
                    Some(cx)
                } else {
                    None
                }
            });
            if let Some(rcx) = removed
                && pin.refcnt() == 0
            {
                sift_cache_delete_cx_raw(rcx);
            }
        }
    }
}

/// # Safety
/// Direct C-ABI entrypoint replacing `sift_f2_pin_open`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_open(
    rel: *mut c_void,
    store: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, ptr::null_mut(), |pin, eb| {
            sift_r3_pin_open(rel, store, d, part_id, false, pin, eb)
        })
    }
}

/// Direct C-ABI entrypoint replacing `sift_f2_pin_open_uncached`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_pin_open_uncached`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_open_uncached(
    rel: *mut c_void,
    store: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, ptr::null_mut(), |pin, eb| {
            sift_r3_pin_open(rel, store, d, part_id, true, pin, eb)
        })
    }
}

/// Replaces `sift_f2_pin_open` and `sift_f2_pin_open_uncached`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_pin_open(
    rel: *mut c_void,
    store: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
    force_uncached: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `d` is valid.
        let is_slab = unsafe { desc_is_slab(d) };
        let cache_off = PIN_CACHE.with(|c| c.borrow().cache_off);
        let build_pin = || -> Result<(*mut c_void, u32, u32), SiftError> {
            let mut pin_p: *mut c_void = ptr::null_mut();
            let (mut rid, mut rhash) = (0u32, 0u32);
            crate::guard::host_try(|eb| {
                // SAFETY: builds pin under `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_gb_pin_build_try(
                        rel, store, d, part_id, &mut pin_p, &mut rid, &mut rhash, eb,
                    )
                }
            })?;
            Ok((pin_p, rid, rhash))
        };
        if force_uncached || cache_off || is_slab {
            let (pin_p, _, _) = build_pin()?;
            // SAFETY: adopts pin in `TopTransactionContext` and tracks xact.
            let res = unsafe { make_pin_uncached(pin_p) };
            // SAFETY: `out` is null-checked before writing.
            unsafe { write_opt(out, res) };
            return Ok(());
        }

        let mut pins_cx: *mut c_void = ptr::null_mut();
        crate::guard::host_try_uninit(|eb| {
            // SAFETY: lazily registers cache & invalidator and returns `r3_pins.cx`.
            unsafe { sift_r3_gb_pin_cache_cx_try(&mut pins_cx, eb) }
        })?;
        // SAFETY: computes lookup key from valid `rel`, `store`, `d`.
        let key = unsafe { pin_key_of(rel, store, d) };
        let hit = PIN_CACHE.with(|c| c.borrow().lookup(&key));
        // SAFETY: records pin cache hit/miss stat.
        unsafe { sift_r3_gb_stats_pin(hit.is_some()) };

        let (slot_id, pin_p, built) = if let Some((id, addr)) = hit {
            PIN_CACHE.with(|c| c.borrow_mut().leave_idle(id));
            (id, addr as *mut c_void, false)
        } else {
            let (pin_p, relid, relhash) = build_pin()?;
            let id = PIN_CACHE.with(|c| c.borrow_mut().insert(key, relid, relhash, pin_p as usize));
            let pin = CPinPtr(pin_p.cast());
            // SAFETY: stores 1-based slot ID in `pin->entry` and adopts `pin->cx` in `pins_cx`.
            unsafe {
                *pin.entry_mut() = entry_from_slot(id);
                sift_cache_adopt_in_raw(pin.cx(), pins_cx);
            }
            (id, pin_p, true)
        };

        let pin = CPinPtr(pin_p.cast());
        // SAFETY: updates refcnt/tick and reconciles part descriptor.
        unsafe {
            *pin.stale_mut() = false;
            *pin.refcnt_mut() = pin.refcnt() + 1;
            *pin.lru_tick_mut() = sift_cache_tick();
            sift_f2_pin_take_desc(pin_p, d);
        }
        // SAFETY: checks global cache budget after inserting a newly built pin.
        if built && !unsafe { sift_cache_commit() } {
            let _ = PIN_CACHE.with(|c| c.borrow_mut().remove_slot(slot_id));
            // SAFETY: detaches and converts newly built pin to uncached.
            let res = unsafe {
                *pin.entry_mut() = ptr::null_mut();
                make_pin_uncached(pin_p)
            };
            // SAFETY: `out` is null-checked before writing.
            unsafe { write_opt(out, res) };
            return Ok(());
        }
        // SAFETY: `out` is null-checked before writing.
        unsafe { write_opt(out, pin_p) };
        Ok(())
    })
}

/// # Safety
/// Direct C-ABI entrypoint replacing `sift_f2_gbuf_single_row`.
///
/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_f2_gbuf_single_row`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_single_row(
    rel: *mut c_void,
    e: *const c_void,
    l0_head: u32,
    rb: *const CRowBuf,
    r: c_int,
) -> *mut c_void {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(rel, ptr::null_mut(), |gb, eb| {
            sift_r3_gbuf_single_row(rel, e, l0_head, rb, r, gb, eb)
        })
    }
}

/// Replaces `sift_f2_gbuf_single_row` (`src/col/f2/gbuf/pg.c`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_gbuf_single_row(
    rel: *mut c_void,
    e: *const c_void,
    l0_head: u32,
    rb_ptr: *const CRowBuf,
    r: c_int,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rb_ptr` is a valid `SiftRowBuf` and `0 <= r < rb.n`.
        let rb = unsafe { &*rb_ptr };
        let row = r.max(0) as usize;
        let ncols = rb.ncols.max(0) as usize;
        // SAFETY: `rb.tid`, `rb.xmin`, `rb.cmin` hold `rb.n` elements.
        let (tid, xmin, cmin) = unsafe { (*rb.tid.add(row), *rb.xmin.add(row), *rb.cmin.add(row)) };
        let mut gb_p: *mut c_void = ptr::null_mut();
        let mut old_cx: *mut c_void = ptr::null_mut();
        crate::guard::host_try_uninit(|eb| {
            // SAFETY: allocates `pin_cx` + `pin` + `gb_cx` + `gb`, registers callbacks, switches to `gb->cx`.
            unsafe {
                sift_r3_gb_single_row_init_try(
                    rel,
                    e,
                    l0_head,
                    tid,
                    ncols as u16,
                    &mut gb_p,
                    &mut old_cx,
                    eb,
                )
            }
        })?;

        let res: Result<(), SiftError> = (|| {
            let gb = CGbufPtr(gb_p.cast());
            let tids_p = scope_alloc(8, false)?.cast::<u64>();
            let col_dec = scope_alloc(ncols.max(1), true)?.cast::<bool>();
            let col_i = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut i64>();
            let col_f = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut f64>();
            let col_s = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut CStrCell>();
            let col_tag = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut u8>();
            let col_isnull = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut bool>();

            // SAFETY: initializes allocated single-row fields inside `gb->cx`.
            unsafe {
                *tids_p = tid;
                *gb.tids() = tids_p;
                *gb.tids_sorted() = true;
                let frozen = xmin == FROZEN_XID;
                *gb.is_all_frozen_mut() = frozen;
                if !frozen {
                    *gb.is_single_xact_mut() = true;
                    *gb.single_xmin_mut() = xmin;
                    *gb.single_cmin_mut() = cmin;
                }
                *gb.col_decoded_mut() = col_dec;
                *gb.col_i_mut() = col_i;
                *gb.col_f_mut() = col_f;
                *gb.col_s_mut() = col_s;
                *gb.col_tag_mut() = col_tag;
                *gb.col_isnull_mut() = col_isnull;
            }

            let mut exc_payloads: Vec<Option<&[u8]>> = vec![None; ncols];
            for (c, slot) in exc_payloads.iter_mut().enumerate() {
                // SAFETY: checks `sift_rowbuf_is_child` (`rb.parent != null && rb.parent[c] >= 0`).
                let is_child = unsafe { !rb.parent.is_null() && *rb.parent.add(c) >= 0 };
                if is_child {
                    continue;
                }
                // SAFETY: reads column pointers for column `c` and row `row` in valid `rb`.
                unsafe {
                    let isnull_v = *(*rb.isnull.add(c)).add(row);
                    *col_dec.add(c) = true;
                    let np = scope_alloc(1, false)?.cast::<bool>();
                    *np = isnull_v;
                    *col_isnull.add(c) = np;

                    if !rb.tag.is_null() && !(*rb.tag.add(c)).is_null() {
                        let tv = *(*rb.tag.add(c)).add(row);
                        if tv != 0 {
                            let tp = scope_alloc(1, false)?.cast::<u8>();
                            *tp = tv;
                            *col_tag.add(c) = tp;
                        }
                    }

                    let kind = *rb.kinds.add(c);
                    if kind == SIFT_CELL_INT as c_int {
                        let ip = scope_alloc(8, false)?.cast::<i64>();
                        *ip = *(*rb.i.add(c)).add(row);
                        *col_i.add(c) = ip;
                    } else if kind == SIFT_CELL_F8 as c_int {
                        let fp = scope_alloc(8, false)?.cast::<f64>();
                        *fp = *(*rb.f.add(c)).add(row);
                        *col_f.add(c) = fp;
                    } else {
                        let sp = scope_alloc(core::mem::size_of::<CStrCell>(), false)?
                            .cast::<CStrCell>();
                        let slen = *(*rb.slen.add(c)).add(row);
                        if !isnull_v && slen > 0 {
                            let src = *(*rb.s.add(c)).add(row);
                            let dst = scope_alloc(slen as usize, false)?.cast::<c_char>();
                            ptr::copy_nonoverlapping(src, dst, slen as usize);
                            *sp = CStrCell {
                                p: dst,
                                len: slen,
                                isnull: false,
                                _pad: [0; 3],
                            };
                        } else {
                            *sp = CStrCell {
                                p: c"".as_ptr(),
                                len: 0,
                                isnull: isnull_v,
                                _pad: [0; 3],
                            };
                        }
                        *col_s.add(c) = sp;
                    }

                    if !rb.xpay.is_null() && !(*rb.xpay.add(c)).is_null() {
                        let xp = *(*rb.xpay.add(c)).add(row);
                        if !xp.is_null() {
                            let xlen = *(*rb.xplen.add(c)).add(row) as usize;
                            *slot = Some(opt_slice(xp.cast::<u8>(), xlen));
                        }
                    }
                }
            }

            let rec_bytes = encode_single_row_granule_rec(ncols, &exc_payloads);
            let rec_ptr = scope_alloc(rec_bytes.len(), false)?.cast::<c_char>();
            // SAFETY: copies encoded `SiftGranuleHeader` + overflow blocks into `gb->cx`.
            unsafe {
                opt_slice_mut(rec_ptr.cast::<u8>(), rec_bytes.len()).copy_from_slice(&rec_bytes);
                *gb.rec() = rec_ptr;
                ptr::write_bytes(gb.view(), 0, 1);
                let v = &mut *gb.view();
                v.rec = rec_ptr;
                v.len = rec_bytes.len() as u32;
                v.hdr = rec_ptr.cast();
                sift_f2_gbuf_track_xact(gb_p);
            }
            Ok(())
        })();

        // SAFETY: always restores caller's `MemoryContext`.
        unsafe {
            let _ = sift_r3_mcxt_switch(old_cx);
        }
        res?;
        // SAFETY: `out` is null-checked before writing.
        unsafe { write_opt(out, gb_p) };
        Ok(())
    })
}
