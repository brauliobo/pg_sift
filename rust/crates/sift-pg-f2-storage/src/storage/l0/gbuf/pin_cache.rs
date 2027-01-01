use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::granule::CStrCell;
use crate::f2::storage::codec::p1::sift_r3_p1_ctx_mem_allocated;
use crate::f2::storage::common::scope_alloc;
use crate::f2::storage::l0::gbuf::dv::sift_f2_pin_take_desc;
use crate::f2::storage::l0::gbuf::{
    CSiftF2GranuleBuf, CSiftF2PartPin, sift_cache_adopt_in_raw, sift_cache_delete_cx_raw,
};
use crate::f2::storage::l0::uniq::sift_r3_uniq_top_xact_cx;
use crate::guard::opt_slice_mut;

use core::ffi::{c_char, c_void};
use core::ptr;
use core::ptr::NonNull;
use sift_abi::HostRel;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::FROZEN_XID;
use sift_f2_l0::gbuf_algo::{PinCacheKey, PinCacheTable, encode_single_row_granule_rec};
use sift_f2_l0::rows::{Kind, Rows, Value};
use sift_host::SiftError;
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::guard::copy_opt;
use sift_pg_base::pg::RelFields as _;
#[inline]
fn desc_is_slab(d: &CPartDesc) -> bool {
    (d.ext_flags & SIFT_PART_EXT_SLAB) != 0
}
sift_pg_base::pg_backend_local! {
    static PIN_CACHE: StateCell<PinCacheTable<usize>> = StateCell::new(PinCacheTable::new());
}
use crate::f2::storage::col_delta::sift_f2_inval_hits;
use crate::f2::storage::root::scan::locate::{f2_locate_forget, f2_locate_invalidate, f2_locate_invalidate_hits};
use crate::f2::storage::root::stor::{
    sift_f2_gbuf_track_xact, sift_f2_pin_track_xact, sift_f2_pin_untrack_xact, sift_r3_gb_pin_build_try,
    sift_r3_gb_single_row_init_try, sift_r3_gb_stats_pin, with_pin_cache,
};
#[inline]
fn pin_key_of(rel: &HostRel, store: Option<&sift_pg_table::types::CSiftF2Store>, desc: &CPartDesc) -> PinCacheKey {
    let loc = rel.locator();
    PinCacheKey {
        spc_oid: loc.spc_oid,
        db_oid: loc.db_oid,
        rel_number: loc.rel_number,
        part_gen: desc.part_gen,
        header_blk: desc.header_blk,
        schema_hash: store.map_or(0, |s| s.schema_hash),
    }
}
unsafe fn make_pin_uncached(pin: &CSiftF2PartPin) {
    unsafe {
        sift_cache_adopt_in_raw(&*pin.cx.cast(), &*sift_r3_uniq_top_xact_cx());
        pin.uncached.set(true);
        pin.refcnt.set(1);
        pin.lru_tick.set((crate::host::bindings().crt.sift_cache_tick)());
        sift_f2_pin_track_xact(&*ptr::from_ref(pin).cast());
    }
}
#[inline]
fn delete_pin_cx(pin_addr: usize) {
    unsafe {
        let pin = &*(pin_addr as *mut CSiftF2PartPin);
        sift_cache_delete_cx_raw(pin.cx.cast::<sift_abi::HostMemCtx>().as_ref());
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_oldest(_ctx: *mut c_void) -> u64 {
    PIN_CACHE.with_data(|s| s.oldest_tick())
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_cache_evict_one(_ctx: *mut c_void) -> bool {
    let victim = PIN_CACHE.with_data(|s| s.evict_one());
    if let Some(pin_addr) = victim {
        delete_pin_cx(pin_addr);
        true
    } else {
        false
    }
}
fn invalidate_rel_impl(relid: u32) {
    unsafe {
        let (to_free, to_stale) = PIN_CACHE
            .with_data(|s| s.invalidate(relid, |pin_addr| (*(pin_addr as *const CSiftF2PartPin)).refcnt.get() == 0));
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
        let rels = PIN_CACHE.with_data(|s| s.matching_rels(|rh| sift_f2_inval_hits(rh, hashvalue)));
        for relid in rels {
            invalidate_rel_impl(relid);
        }
        f2_locate_invalidate_hits(hashvalue);
    }
}
pub fn sift_f2_pin_cache_off(off: bool) {
    PIN_CACHE.with_data(|s| s.cache_off = off);
}
pub fn sift_f2_pin_mark_scan(pin: &CSiftF2PartPin) {
    let (uncached, entry) = (pin.uncached.get(), pin.entry.get());
    if uncached {
        return;
    }
    if let Some(id) = entry.checked_sub(1) {
        PIN_CACHE.with_data(|s| s.mark_scan(id));
    }
}
pub fn sift_f2_pin_is_cached(rel: &HostRel, store: Option<&sift_pg_table::types::CSiftF2Store>, d: &CPartDesc) -> bool {
    if desc_is_slab(d) {
        return false;
    }
    let key = pin_key_of(rel, store, d);
    PIN_CACHE.with_data(|c| c.contains_key(&key))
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
        let Some(id) = entry.checked_sub(1) else {
            return;
        };
        let removed = PIN_CACHE.with_data(|s| s.uncache_slot(id, is_idle));
        if removed.is_none() {
            return;
        }
        if is_idle {
            sift_cache_delete_cx_raw(cx.cast::<sift_abi::HostMemCtx>().as_ref());
        } else {
            pin.entry.set(0);
            pin.uncached.set(true);
            (crate::host::bindings().crt.sift_cache_retire_context)(cx.cast());
        }
    }
}
pub fn sift_f2_gbuf_forget(rel: &HostRel) {
    unsafe {
        let loc = rel.locator();
        let relid = rel.oid();
        let (to_free, to_detach) = PIN_CACHE
            .with_data(|c| c.forget_rel(relid, |pin_addr| (*(pin_addr as *const CSiftF2PartPin)).refcnt.get() == 0));
        for pin_addr in to_detach {
            let pin = &*(pin_addr as *mut CSiftF2PartPin);
            pin.entry.set(0);
            pin.uncached.set(true);
        }
        for pin_addr in to_free {
            delete_pin_cx(pin_addr);
        }
        f2_locate_forget(Some(&loc));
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
        sift_cache_delete_cx_raw(pin.dv_old.get().cast::<sift_abi::HostMemCtx>().as_ref());
        pin.dv_old.set(ptr::null_mut());
        if pin.uncached.get() {
            sift_f2_pin_untrack_xact(&*pin_p.cast());
            sift_cache_delete_cx_raw(pin.cx.cast::<sift_abi::HostMemCtx>().as_ref());
            return;
        }
        let (stale, entry, cx, heavy) =
            (pin.stale.get(), pin.entry.get(), pin.cx, !pin.rescan.is_null() || !pin.tdir.is_null());
        let Some(id) = entry.checked_sub(1) else {
            return;
        };
        let limit = (crate::host::bindings().crt.sift_cache_limit_bytes)();
        if stale || limit == 0 {
            let _ = PIN_CACHE.with_data(|s| s.remove_slot(id));
            sift_cache_delete_cx_raw(cx.cast::<sift_abi::HostMemCtx>().as_ref());
            return;
        }
        let (bytes, tick, scan_limit) = {
            let b = sift_r3_p1_ctx_mem_allocated(&*cx.cast());
            (crate::host::bindings().crt.sift_cache_resync_context)(cx.cast());
            let t = (crate::host::bindings().crt.sift_cache_tick)();
            pin.lru_tick.set(t);
            (b, t, (crate::host::bindings().crt.sift_cache_scan_bytes)())
        };
        let (evicted, freed) = PIN_CACHE.with_data(|tbl| {
            tbl.enter_idle(id, bytes, tick, heavy);
            tbl.trim(limit, scan_limit)
        });
        for p in evicted {
            delete_pin_cx(p);
        }
        (crate::host::bindings().crt.sift_mem_release_os)(freed);
        if !(crate::host::bindings().crt.sift_cache_commit)() {
            let removed = PIN_CACHE.with_data(|tbl| if tbl.remove_slot(id).is_some() { Some(cx) } else { None });
            if let Some(rcx) = removed
                && pin.refcnt.get() == 0
            {
                sift_cache_delete_cx_raw(rcx.cast::<sift_abi::HostMemCtx>().as_ref());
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
        sift_pg_base::pg::frame::pg_result_out(rel, ptr::null_mut(), |out| {
            let store = store.as_ref().ok_or_else(|| SiftError::invariant("part pin requires an open store"))?;
            *out = sift_r3_pin_open(&*rel, store, &*d, part_id, false)?.as_ptr().cast();
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_pin_open(
    rel: &HostRel,
    store: &sift_pg_table::types::CSiftF2Store,
    d: &CPartDesc,
    part_id: u32,
    force_uncached: bool,
) -> Result<NonNull<CSiftF2PartPin>, SiftError> {
    unsafe {
        let build_pin = || sift_r3_gb_pin_build_try(rel, store, d, part_id);
        if force_uncached || PIN_CACHE.with_data(|s| s.cache_off) || desc_is_slab(d) {
            let (pin, _, _) = build_pin()?;
            make_pin_uncached(pin);
            return Ok(NonNull::from(pin));
        }
        with_pin_cache(|pins_cx| {
            let key = pin_key_of(rel, Some(store), d);
            let hit = PIN_CACHE.with_data(|c| c.lookup(&key));
            sift_r3_gb_stats_pin(hit.is_some());
            let (slot_id, pin_p, built) = if let Some((id, addr)) = hit {
                PIN_CACHE.with_data(|c| c.leave_idle(id));
                (id, addr as *mut u8, false)
            } else {
                let (pin, relid, relhash) = build_pin()?;
                let pin_p = ptr::from_ref(pin).cast_mut();
                let id = PIN_CACHE.with_data(|c| c.insert(key, relid, relhash, pin_p as usize));
                pin.entry.set(id + 1);
                sift_cache_adopt_in_raw(&*pin.cx.cast(), &*pins_cx.as_ptr());

                (id, pin_p.cast(), true)
            };
            let pin = &*pin_p.cast::<CSiftF2PartPin>();
            pin.stale.set(false);
            pin.refcnt.set(pin.refcnt.get() + 1);
            pin.lru_tick.set((crate::host::bindings().crt.sift_cache_tick)());
            sift_f2_pin_take_desc(pin, d);
            if built && !(crate::host::bindings().crt.sift_cache_commit)() {
                let _ = PIN_CACHE.with_data(|c| c.remove_slot(slot_id));
                pin.entry.set(0);
                make_pin_uncached(pin);
            }
            Ok(NonNull::from(pin))
        })
    }
}
/// Row `row` of `rows` as a granule buffer of its own.
///
/// # Safety
/// `rel` must be open, and `part_id` the ID of the partition whose slab at `l0_head` holds the row.
pub unsafe fn sift_r3_gbuf_single_row<'a>(
    rel: &'a HostRel,
    part_id: u32,
    l0_head: u32,
    rows: &Rows,
    row: usize,
) -> Result<&'a mut CSiftF2GranuleBuf, SiftError> {
    unsafe {
        let layout = rows.layout();
        let ncols = layout.ncols();
        let (tid, xmin, cmin) = (rows.tids()[row], rows.xmins()[row], rows.cmins()[row]);
        let (gb, _mcxt) = sift_r3_gb_single_row_init_try(rel, part_id, l0_head, tid, ncols as u16)?;
        let res: Result<(), SiftError> = (|| {
            let tids_p = scope_alloc(8, false)?.leak().as_mut_ptr().cast::<u64>();
            let col_dec = scope_alloc(ncols.max(1), true)?.leak().as_mut_ptr().cast::<bool>();
            let col_i = scope_alloc(ncols.max(1) * 8, true)?.leak().as_mut_ptr().cast::<*mut i64>();
            let col_f = scope_alloc(ncols.max(1) * 8, true)?.leak().as_mut_ptr().cast::<*mut f64>();
            let col_s = scope_alloc(ncols.max(1) * 8, true)?.leak().as_mut_ptr().cast::<*mut CStrCell>();
            let col_tag = scope_alloc(ncols.max(1) * 8, true)?.leak().as_mut_ptr().cast::<*mut u8>();
            let col_isnull = scope_alloc(ncols.max(1) * 8, true)?.leak().as_mut_ptr().cast::<*mut bool>();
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
                let isnull = scope_alloc(1, false)?.leak().as_mut_ptr().cast::<bool>();
                *isnull = cell.value.is_none();
                *col_isnull.add(c) = isnull;
                if cell.tag != 0 {
                    let tag = scope_alloc(1, false)?.leak().as_mut_ptr().cast::<u8>();
                    *tag = cell.tag;
                    *col_tag.add(c) = tag;
                }
                match layout.kinds()[c] {
                    Kind::Int => {
                        let value = scope_alloc(8, false)?.leak().as_mut_ptr().cast::<i64>();
                        *value = cell.int().unwrap_or(0);
                        *col_i.add(c) = value;
                    }
                    Kind::Float => {
                        let value = scope_alloc(8, false)?.leak().as_mut_ptr().cast::<f64>();
                        *value = if let Some(Value::Float(value)) = cell.value { value } else { 0.0 };
                        *col_f.add(c) = value;
                    }
                    Kind::Text => {
                        let value = scope_alloc(size_of::<CStrCell>(), false)?.leak().as_mut_ptr().cast::<CStrCell>();
                        *value = CStrCell { p: c"".as_ptr(), len: 0, isnull: cell.value.is_none() };
                        if let Some(Value::Text(text)) = cell.value.filter(|text| text != &Value::Text(&[])) {
                            let bytes = scope_alloc(text.len(), false)?.leak().as_mut_ptr().cast::<c_char>();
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
            let rec_ptr = scope_alloc(rec_bytes.len(), false)?.leak().as_mut_ptr().cast::<c_char>();
            opt_slice_mut(rec_ptr.cast::<u8>(), rec_bytes.len()).copy_from_slice(&rec_bytes);
            gb.rec.set(rec_ptr);
            gb.view = sift_pg_base::zero::FromZeros::new_zeroed();
            let v = &mut gb.view;
            v.rec = rec_ptr;
            v.len = rec_bytes.len() as u32;
            v.hdr = rec_ptr.cast();
            sift_f2_gbuf_track_xact(&*ptr::from_mut(gb).cast());
            Ok(())
        })();
        drop(_mcxt);
        res?;
        Ok(gb)
    }
}
