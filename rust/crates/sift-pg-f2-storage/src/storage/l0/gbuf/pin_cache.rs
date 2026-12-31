use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::granule::CStrCell;
use crate::f2::storage::codec::p1::sift_r3_p1_ctx_mem_allocated;
use crate::f2::storage::common::{scope_alloc, write_opt};
use crate::f2::storage::l0::gbuf::dv::sift_f2_pin_take_desc;
use crate::f2::storage::l0::gbuf::{
    CSiftF2GranuleBuf, CSiftF2PartPin, sift_cache_adopt_in_raw, sift_cache_commit, sift_cache_delete_cx_raw,
    sift_cache_resync_context,
};
use crate::f2::storage::l0::uniq::sift_r3_uniq_top_xact_cx;
use crate::guard::opt_slice_mut;
pub(crate) use crate::host::sift_cache_retire_context;
use crate::host::sift_mem_release_os;
use crate::host::{sift_cache_limit_bytes, sift_cache_scan_bytes, sift_cache_tick};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::FROZEN_XID;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::gbuf_algo::{PinCacheKey, PinCacheTable, encode_single_row_granule_rec};
use sift_f2_l0::rows::{Kind, Rows, Value};
use sift_host::SiftError;
use sift_pg_base::guard::copy_opt;
#[inline]
fn desc_is_slab(d: &CPartDesc) -> bool {
    let ext_flags = (d.level >> 8) as u8;
    (ext_flags & SIFT_PART_EXT_SLAB) != 0
}
sift_pg_base::pg_backend_local! {
    static PIN_CACHE: RefCell<PinCacheTable<usize>> = RefCell::new(PinCacheTable::new());
}
use crate::f2::storage::root::scan::locate::{f2_locate_forget, f2_locate_invalidate, f2_locate_invalidate_hits};
use crate::f2::storage::root::stor::{
    sift_f2_gbuf_track_xact, sift_f2_pin_track_xact, sift_f2_pin_untrack_xact, sift_r3_gb_pin_build_try,
    sift_r3_gb_pin_cache_cx_try, sift_r3_gb_rel_key_info, sift_r3_gb_single_row_init_try, sift_r3_gb_stats_pin,
};
#[inline]
fn sift_f2_inval_hits(relhash: u32, hashvalue: u32) -> bool {
    unsafe { crate::f2::storage::col_delta::sift_f2_inval_hits(relhash, hashvalue) }
}
#[inline]
fn slot_from_entry(entry: *mut c_void) -> Option<usize> {
    let raw = entry as usize;
    raw.checked_sub(1)
}
#[inline]
fn entry_from_slot(slot: usize) -> *mut c_void {
    ((slot + 1) as *mut u8).cast()
}
#[inline]
unsafe fn pin_key_of(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    d: *const CPartDesc,
) -> PinCacheKey {
    let (mut spc, mut db, mut rnum, mut _rid, mut shash) = (0u32, 0u32, 0u32, 0u32, 0u32);
    unsafe {
        sift_r3_gb_rel_key_info(rel, store, &mut spc, &mut db, &mut rnum, &mut _rid, &mut shash);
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
    unsafe {
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        sift_cache_adopt_in_raw(pin.cx.cast(), sift_r3_uniq_top_xact_cx());
        pin.uncached.set(true);
        pin.refcnt.set(1);
        pin.lru_tick.set(sift_cache_tick());
        sift_f2_pin_track_xact(pin_p);
    }
    pin_p
}
#[inline]
fn delete_pin_cx(pin_addr: usize) {
    unsafe {
        let pin = &*(pin_addr as *mut CSiftF2PartPin);
        sift_cache_delete_cx_raw(pin.cx.cast());
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_oldest(_ctx: *mut c_void) -> u64 {
    PIN_CACHE.with(|c| c.borrow_mut().oldest_tick())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_evict_one(_ctx: *mut c_void) -> bool {
    let victim = PIN_CACHE.with(|c| c.borrow_mut().evict_one());
    if let Some(pin_addr) = victim {
        delete_pin_cx(pin_addr);
        true
    } else {
        false
    }
}
fn invalidate_rel_impl(relid: u32) {
    unsafe {
        let (to_free, to_stale) = PIN_CACHE.with(|c| {
            c.borrow_mut().invalidate(relid, |pin_addr| (*(pin_addr as *const CSiftF2PartPin)).refcnt.get() == 0)
        });
        for pin_addr in to_stale {
            (*(pin_addr as *const CSiftF2PartPin)).stale.set(true);
        }
        for pin_addr in to_free {
            delete_pin_cx(pin_addr);
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_evict_all(_ctx: *mut c_void) {
    invalidate_rel_impl(0);
}
pub unsafe extern "C" fn sift_r3_pin_cache_invalidate(hashvalue: u32) {
    unsafe {
        if hashvalue == 0 {
            invalidate_rel_impl(0);
            f2_locate_invalidate(0);
            return;
        }
        let rels = PIN_CACHE.with(|c| c.borrow().matching_rels(|rh| sift_f2_inval_hits(rh, hashvalue)));
        for relid in rels {
            invalidate_rel_impl(relid);
        }
        f2_locate_invalidate_hits(hashvalue);
    }
}
pub fn sift_f2_pin_cache_off(off: bool) {
    PIN_CACHE.with(|c| c.borrow_mut().cache_off = off);
}
pub unsafe fn sift_f2_pin_mark_scan(pin_p: *mut c_void) {
    if pin_p.is_null() {
        return;
    }
    let pin = unsafe { &*pin_p.cast::<CSiftF2PartPin>() };
    let (uncached, entry) = (pin.uncached.get(), pin.entry.get());
    if uncached {
        return;
    }
    if let Some(id) = slot_from_entry(entry) {
        PIN_CACHE.with(|c| c.borrow_mut().mark_scan(id));
    }
}
pub unsafe fn sift_f2_pin_is_cached(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    d: *const CPartDesc,
) -> bool {
    unsafe {
        if desc_is_slab(&*(d)) {
            return false;
        }
        let empty = PIN_CACHE.with(|c| c.borrow().is_empty());
        if empty {
            return false;
        }
        let key = pin_key_of(rel, store, d);
        PIN_CACHE.with(|c| c.borrow().contains_key(&key))
    }
}
pub unsafe extern "C" fn sift_f2_pin_uncache(pin_p: *mut sift_abi::handles::SiftF2PartPin) {
    unsafe {
        if pin_p.is_null() {
            return;
        }
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        let (uncached, entry, is_idle, cx) = (pin.uncached.get(), pin.entry.get(), pin.refcnt.get() == 0, pin.cx);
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
            sift_cache_delete_cx_raw(cx.cast());
        } else {
            pin.entry.set(ptr::null_mut());
            pin.uncached.set(true);
            sift_cache_retire_context(cx.cast());
        }
    }
}
pub unsafe fn sift_f2_gbuf_forget(rel: *mut HostRel) {
    unsafe {
        let (mut spc, mut db, mut rnum, mut relid, mut shash) = (0u32, 0u32, 0u32, 0u32, 0u32);
        sift_r3_gb_rel_key_info(rel, ptr::null(), &mut spc, &mut db, &mut rnum, &mut relid, &mut shash);
        let (to_free, to_detach) = PIN_CACHE.with(|c| {
            c.borrow_mut().forget_rel(relid, |pin_addr| (*(pin_addr as *const CSiftF2PartPin)).refcnt.get() == 0)
        });
        for pin_addr in to_detach {
            let pin = &*(pin_addr as *mut CSiftF2PartPin);
            pin.entry.set(ptr::null_mut());
            pin.uncached.set(true);
        }
        for pin_addr in to_free {
            delete_pin_cx(pin_addr);
        }
        #[repr(C)]
        struct CLoc(u32, u32, u32);
        let loc = CLoc(spc, db, rnum);
        f2_locate_forget((&raw const loc).cast());
    }
}
pub unsafe extern "C" fn sift_f2_pin_release(pin_p: *mut sift_abi::handles::SiftF2PartPin) {
    unsafe {
        let pin = &*pin_p.cast::<CSiftF2PartPin>();
        let rc = pin.refcnt.get().saturating_sub(1);
        pin.refcnt.set(rc);
        if rc > 0 {
            return;
        }
        sift_cache_delete_cx_raw(pin.dv_old.get().cast());
        pin.dv_old.set(ptr::null_mut());
        if pin.uncached.get() {
            sift_f2_pin_untrack_xact(pin_p.cast());
            sift_cache_delete_cx_raw(pin.cx.cast());
            return;
        }
        let (stale, entry, cx, heavy) =
            (pin.stale.get(), pin.entry.get(), pin.cx, !pin.rescan.is_null() || !pin.tdir.is_null());
        let Some(id) = slot_from_entry(entry) else {
            return;
        };
        let limit = sift_cache_limit_bytes();
        if stale || limit == 0 {
            let _ = PIN_CACHE.with(|c| c.borrow_mut().remove_slot(id));
            sift_cache_delete_cx_raw(cx.cast());
            return;
        }
        let (bytes, tick, scan_limit) = {
            let b = sift_r3_p1_ctx_mem_allocated(cx.cast());
            sift_cache_resync_context(cx.cast());
            let t = sift_cache_tick();
            pin.lru_tick.set(t);
            (b, t, sift_cache_scan_bytes())
        };
        let (evicted, freed) = PIN_CACHE.with(|c| {
            let mut tbl = c.borrow_mut();
            tbl.enter_idle(id, bytes, tick, heavy);
            tbl.trim(limit, scan_limit)
        });
        for p in evicted {
            delete_pin_cx(p);
        }
        sift_mem_release_os(freed);
        if !sift_cache_commit() {
            let removed = PIN_CACHE.with(|c| {
                let mut tbl = c.borrow_mut();
                if tbl.remove_slot(id).is_some() { Some(cx) } else { None }
            });
            if let Some(rcx) = removed
                && pin.refcnt.get() == 0
            {
                sift_cache_delete_cx_raw(rcx.cast());
            }
        }
    }
}
pub unsafe extern "C" fn sift_f2_pin_open(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    d: *const CPartDesc,
    part_id: u32,
) -> *mut c_void {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(rel, ptr::null_mut(), |pin, eb| {
            sift_r3_pin_open(rel, store, d, part_id, false, pin, eb)
        })
    }
}
pub unsafe fn sift_r3_pin_open(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    d: *const CPartDesc,
    part_id: u32,
    force_uncached: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let is_slab = desc_is_slab(&*(d));
            let cache_off = PIN_CACHE.with(|c| c.borrow().cache_off);
            let build_pin = || -> Result<(*mut c_void, u32, u32), SiftError> {
                let mut pin_p = ptr::null_mut();
                let (mut rid, mut rhash) = (0u32, 0u32);
                sift_r3_gb_pin_build_try(rel, store, d, part_id, &mut pin_p, &mut rid, &mut rhash)?;
                Ok((pin_p, rid, rhash))
            };
            if force_uncached || cache_off || is_slab {
                let (pin_p, _, _) = build_pin()?;
                let res = make_pin_uncached(pin_p);
                write_opt(out, res);
                return Ok(());
            }
            let mut pins_cx = ptr::null_mut();
            sift_r3_gb_pin_cache_cx_try(&mut pins_cx)?;
            let key = pin_key_of(rel, store, d);
            let hit = PIN_CACHE.with(|c| c.borrow().lookup(&key));
            sift_r3_gb_stats_pin(hit.is_some());
            let (slot_id, pin_p, built) = if let Some((id, addr)) = hit {
                PIN_CACHE.with(|c| c.borrow_mut().leave_idle(id));
                (id, addr as *mut u8, false)
            } else {
                let (pin_p, relid, relhash) = build_pin()?;
                let id = PIN_CACHE.with(|c| c.borrow_mut().insert(key, relid, relhash, pin_p as usize));
                let pin = &*pin_p.cast::<CSiftF2PartPin>();

                pin.entry.set(entry_from_slot(id));
                sift_cache_adopt_in_raw(pin.cx.cast(), pins_cx);

                (id, pin_p.cast(), true)
            };
            let pin = &*pin_p.cast::<CSiftF2PartPin>();
            pin.stale.set(false);
            pin.refcnt.set(pin.refcnt.get() + 1);
            pin.lru_tick.set(sift_cache_tick());
            sift_f2_pin_take_desc(pin_p.cast(), d);
            if built && !sift_cache_commit() {
                let _ = PIN_CACHE.with(|c| c.borrow_mut().remove_slot(slot_id));
                let res = {
                    pin.entry.set(ptr::null_mut());
                    make_pin_uncached(pin_p.cast())
                };
                write_opt(out, res);
                return Ok(());
            }
            write_opt(out, pin_p.cast());
            Ok(())
        })
    }
}
/// Row `row` of `rows` as a granule buffer of its own.
///
/// # Safety
/// `rel` must be open, and `e` the entry of the partition whose slab at `l0_head` holds the row.
pub unsafe fn sift_r3_gbuf_single_row(
    rel: *mut HostRel,
    e: *const c_void,
    l0_head: u32,
    rows: &Rows,
    row: usize,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let layout = rows.layout();
        let ncols = layout.ncols();
        let (tid, xmin, cmin) = (rows.tids()[row], rows.xmins()[row], rows.cmins()[row]);
        let (mut gb_p, mut gb_cx) = (ptr::null_mut(), ptr::null_mut());
        sift_r3_gb_single_row_init_try(rel, e, l0_head, tid, ncols as u16, &mut gb_p, &mut gb_cx)?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(gb_cx);
        let res: Result<(), SiftError> = (|| {
            let gb = &mut *gb_p.cast::<CSiftF2GranuleBuf>();
            let tids_p = scope_alloc(8, false)?.cast::<u64>();
            let col_dec = scope_alloc(ncols.max(1), true)?.cast::<bool>();
            let col_i = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut i64>();
            let col_f = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut f64>();
            let col_s = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut CStrCell>();
            let col_tag = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut u8>();
            let col_isnull = scope_alloc(ncols.max(1) * 8, true)?.cast::<*mut bool>();
            *tids_p = tid;
            gb.tids.set(tids_p);
            gb.tids_sorted.set(true);
            let frozen = xmin == FROZEN_XID;
            gb.is_all_frozen = frozen;
            if !frozen {
                gb.is_single_xact = true;
                gb.single_xmin = xmin;
                gb.single_cmin = cmin;
            }
            gb.col_decoded = col_dec;
            gb.col_i = col_i;
            gb.col_f = col_f;
            gb.col_s = col_s;
            gb.col_tag = col_tag;
            gb.col_isnull = col_isnull;
            let mut exc_payloads: Vec<Option<&[u8]>> = vec![None; ncols];
            for &c in layout.top() {
                let cell = rows.cell(c, row);
                *col_dec.add(c) = true;
                let isnull = scope_alloc(1, false)?.cast::<bool>();
                *isnull = cell.value.is_none();
                *col_isnull.add(c) = isnull;
                if cell.tag != 0 {
                    let tag = scope_alloc(1, false)?.cast::<u8>();
                    *tag = cell.tag;
                    *col_tag.add(c) = tag;
                }
                match layout.kinds()[c] {
                    Kind::Int => {
                        let value = scope_alloc(8, false)?.cast::<i64>();
                        *value = cell.int().unwrap_or(0);
                        *col_i.add(c) = value;
                    }
                    Kind::Float => {
                        let value = scope_alloc(8, false)?.cast::<f64>();
                        *value = if let Some(Value::Float(value)) = cell.value { value } else { 0.0 };
                        *col_f.add(c) = value;
                    }
                    Kind::Text => {
                        let value = scope_alloc(size_of::<CStrCell>(), false)?.cast::<CStrCell>();
                        *value = CStrCell { p: c"".as_ptr(), len: 0, isnull: cell.value.is_none() };
                        if let Some(Value::Text(text)) = cell.value.filter(|text| text != &Value::Text(&[])) {
                            let bytes = scope_alloc(text.len(), false)?.cast::<c_char>();
                            copy_opt(text.as_ptr().cast(), bytes, text.len());
                            (*value).p = bytes;
                            (*value).len = text.len() as u32;
                        }
                        *col_s.add(c) = value;
                    }
                }
                if !cell.payload.is_empty() {
                    exc_payloads[c] = Some(cell.payload);
                }
            }
            let rec_bytes = encode_single_row_granule_rec(ncols, &exc_payloads);
            let rec_ptr = scope_alloc(rec_bytes.len(), false)?.cast::<c_char>();
            opt_slice_mut(rec_ptr.cast::<u8>(), rec_bytes.len()).copy_from_slice(&rec_bytes);
            gb.rec.set(rec_ptr);
            gb.view = sift_pg_base::zero::FromZeros::new_zeroed();
            let v = &mut gb.view;
            v.rec = rec_ptr;
            v.len = rec_bytes.len() as u32;
            v.hdr = rec_ptr.cast();
            sift_f2_gbuf_track_xact(gb_p);
            Ok(())
        })();
        drop(_mcxt);
        res?;
        Ok(gb_p)
    }
}
