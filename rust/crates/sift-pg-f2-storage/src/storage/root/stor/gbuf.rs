use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::granule::CStrCell;
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::build::du::{WriteDeletes, res_to_status};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::granule::core::sift_rs_granule_open_part;
use crate::f2::storage::granule::part::read_exports::{
    sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc, sift_r3_part_read_vers,
};
use crate::f2::storage::granule::part::{CLazyGranule, part_ngranules};
use crate::f2::storage::l0::gbuf::gbuf::{
    sift_f2_gbuf_bytes, sift_f2_gbuf_ref, sift_f2_gbuf_tids, sift_f2_gbuf_unref,
};
use crate::f2::storage::l0::gbuf::pin_cache::{sift_f2_pin_mark_scan, sift_f2_pin_release};
use crate::f2::storage::l0::gbuf::slice::sift_f2_gbuf_init_sliced;
use crate::f2::storage::part::base::part_ncols;
use crate::f2::storage::root::stor::hooks::sift_f2d_rel_locator;
use crate::f2::storage::root::stor::{
    ColumnProjection, PartitionTier, StorageMetadata, StoreLayout, stor_globals,
    stor_mcxt_alloc_zero, stor_mcxt_create, stor_mcxt_reg_cb, stor_rel_info, stor_store_info,
};
use crate::host::{
    DListHead, DListNode, sift_cache_delete_context, sift_cache_tick, sift_mem_release_os,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::handles::{SiftF2GranuleBuf, SiftF2PartPin};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
const PIN_SZ: usize = 720;
const GBUF_SZ: usize = 416;
const SIFT_CACHE_CLS_PIN: c_int = 1;
use crate::f2::storage::abi::consts::{
    SIFT_COL_TID_IDX, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT,
};
const PIN_REF: usize = 28;
const PIN_UNCACHED: usize = 33;
const PIN_LRU_TICK: usize = 40;
const PIN_CX: usize = 48;
const PIN_SUBID: usize = 104;
const PIN_ON_XACT: usize = 108;
const PIN_EXT_HOLDS: usize = 112;
const PIN_GONE: usize = 120;
const PIN_HOLDS: usize = 144;
const PIN_PART: usize = 160;
const PIN_DESC: usize = 168;
const PIN_GDIR: usize = 480;
const PIN_COL_MAP: usize = 512;
const PIN_TID_MIN: usize = 520;
const PIN_TID_MAX: usize = 528;
const PIN_DV_CURRENT: usize = 536;
const PIN_DV_BLK: usize = 540;
const GB_REF: usize = 8;
const GB_CX: usize = 16;
const GB_STORE: usize = 24;
const GB_PIN: usize = 32;
const GB_PIN_SLOT: usize = 40;
const GB_GID: usize = 72;
const GB_NROWS: usize = 76;
const GB_NCOLS: usize = 78;
const GB_REC: usize = 80;
const GB_VIEW: usize = 112;
const GB_GDESC: usize = 176;
const GB_VERS: usize = 248;
const GB_SXMIN: usize = 256;
const GB_SCMIN: usize = 260;
const GB_SINGLE_XACT: usize = 264;
const GB_ALL_FROZEN: usize = 265;
const GB_COL_DEC: usize = 272;
const GB_COL_I: usize = 280;
const GB_COL_F: usize = 288;
const GB_COL_S: usize = 296;
const GB_COL_TAG: usize = 304;
const GB_COL_ISNULL: usize = 312;
const GB_LAZY: usize = 336;
const GB_SUBID: usize = 400;
const GB_ON_XACT: usize = 404;
const GB_EXT_HOLDS: usize = 408;
#[repr(C)]
pub(crate) struct CGbufPinSlot {
    pub pin: *mut u8,
    pub slot: *mut *mut u8,
    pub node: DListNode,
}
sift_pg_base::pg_backend_local! {
    static XACT_GBUFS: RefCell<Vec<*mut u8>> = const { RefCell::new(Vec::new()) };
    static XACT_PINS: RefCell<Vec<*mut u8>> = const { RefCell::new(Vec::new()) };
}
#[inline]
unsafe fn dlist_init_h(h: *mut DListHead) {
    unsafe {
        let hd = ptr::addr_of_mut!((*h).head);
        (*hd).next = hd;
        (*hd).prev = hd;
    }
}
#[inline]
unsafe fn dlist_push_tail_h(h: *mut DListHead, n: *mut DListNode) {
    unsafe {
        let hd = ptr::addr_of_mut!((*h).head);
        if (*hd).next.is_null() {
            dlist_init_h(h);
        }
        let tail = (*hd).prev;
        (*n).next = hd;
        (*n).prev = tail;
        (*tail).next = n;
        (*hd).prev = n;
    }
}
#[inline]
unsafe fn dlist_del_n(n: *mut DListNode) {
    unsafe {
        let (p, nx) = ((*n).prev, (*n).next);
        if !p.is_null() {
            (*p).next = nx;
        }
        if !nx.is_null() {
            (*nx).prev = p;
        }
        (*n).prev = ptr::null_mut();
        (*n).next = ptr::null_mut();
    }
}
pub(crate) unsafe fn pin_slot_attach(pin: *mut u8, s: *mut CGbufPinSlot, slot: *mut *mut u8) {
    unsafe {
        if !slot.is_null() {
            *slot = pin;
        }
        (*s).pin = pin;
        (*s).slot = slot;
        if pin.is_null() {
            return;
        }
        dlist_push_tail_h(pin.add(PIN_HOLDS).cast(), ptr::addr_of_mut!((*s).node));
    }
}
pub(crate) unsafe fn pin_slot_detach(s: *mut CGbufPinSlot) {
    unsafe {
        if (*s).pin.is_null() {
            return;
        }
        dlist_del_n(ptr::addr_of_mut!((*s).node));
        if !(*s).slot.is_null() {
            *(*s).slot = ptr::null_mut();
        }
        (*s).pin = ptr::null_mut();
        (*s).slot = ptr::null_mut();
    }
}
#[inline]
unsafe fn resowner_op(obj: *mut c_void, is_gbuf: bool, kind: i32) {
    let mut r = StorageMetadata {
        result_code: kind,
        ..StorageMetadata::new(10, i32::from(is_gbuf), obj.cast())
    };
    unsafe { r.inspect() };
}
/* ---- Direct C-ABI ResourceOwner & SubXact callbacks/exports ---- */
pub unsafe extern "C" fn sift_r3_pin_hold_gone_cb(pin: *mut sift_abi::handles::SiftF2PartPin) {
    unsafe {
        {
            let _p = pin.byte_add(PIN_EXT_HOLDS).cast::<i32>();
            _p.write_unaligned(_p.read_unaligned() - (1));
        }
        sift_f2_pin_release(pin.cast());
    }
}
pub unsafe extern "C" fn sift_r3_gbuf_hold_gone_cb(gb: *mut c_void) {
    unsafe {
        {
            let _p = gb.byte_add(GB_EXT_HOLDS).cast::<i32>();
            _p.write_unaligned(_p.read_unaligned() - (1));
        }
        sift_f2_gbuf_unref(gb);
    }
}
pub unsafe extern "C" fn sift_f2_pin_hold(pin: *mut SiftF2PartPin) -> *mut SiftF2PartPin {
    unsafe {
        resowner_op(pin.cast(), false, 2);
        {
            let _p = pin.byte_add(PIN_EXT_HOLDS).cast::<i32>();
            _p.write_unaligned(_p.read_unaligned() + (1));
        }
        resowner_op(pin.cast(), false, 0);
    }
    pin
}
pub unsafe fn sift_f2_pin_hold_ref(pin: *mut sift_abi::handles::SiftF2PartPin) -> *mut c_void {
    unsafe {
        resowner_op(pin.cast(), false, 2);
        {
            let _p = pin.byte_add(PIN_REF).cast::<u32>();
            _p.write_unaligned(_p.read_unaligned() + (1));
        }
        sift_f2_pin_hold(pin).cast()
    }
}
pub unsafe fn sift_f2_pin_disown(pin: *mut c_void) {
    unsafe {
        {
            let _p = pin.byte_add(PIN_EXT_HOLDS).cast::<i32>();
            _p.write_unaligned(_p.read_unaligned() - (1));
        }
        resowner_op(pin, false, 1);
    }
}
pub unsafe extern "C" fn sift_f2_pin_unhold(pin: *mut SiftF2PartPin) {
    unsafe {
        sift_f2_pin_disown(pin.cast());
        sift_f2_pin_release(pin.cast());
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_hold(gb: *mut SiftF2GranuleBuf) -> *mut SiftF2GranuleBuf {
    unsafe {
        resowner_op(gb.cast(), true, 2);
        {
            let _p = gb.byte_add(GB_EXT_HOLDS).cast::<i32>();
            _p.write_unaligned(_p.read_unaligned() + (1));
        }
        resowner_op(gb.cast(), true, 0);
    }
    gb
}
pub unsafe extern "C" fn sift_f2_gbuf_hold_ref(gb: *mut SiftF2GranuleBuf) -> *mut SiftF2GranuleBuf {
    unsafe {
        resowner_op(gb.cast(), true, 2);
        let g = sift_f2_gbuf_ref(gb.cast());
        sift_f2_gbuf_hold(g.cast())
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_unhold(gb: *mut SiftF2GranuleBuf) {
    unsafe {
        {
            let _p = gb.byte_add(GB_EXT_HOLDS).cast::<i32>();
            _p.write_unaligned(_p.read_unaligned() - (1));
        }
        resowner_op(gb.cast(), true, 1);
        sift_f2_gbuf_unref(gb.cast());
    }
}
pub unsafe extern "C" fn sift_r3_gbuf_on_xact_end() {
    unsafe {
        XACT_GBUFS.with(|v| {
            for gb in v.borrow_mut().drain(..) {
                *gb.add(GB_ON_XACT).cast::<bool>() = false;
            }
        });
        XACT_PINS.with(|v| {
            for pin in v.borrow_mut().drain(..) {
                *pin.add(PIN_ON_XACT).cast::<bool>() = false;
            }
        });
    }
}
unsafe fn subxact_filter_entry(
    p: *mut u8,
    sub_off: usize,
    ext_off: usize,
    on_off: usize,
    is_commit: bool,
    my_sub: u32,
    par_sub: u32,
) -> bool {
    unsafe {
        let sub = p.add(sub_off).cast::<u32>();
        if { *sub } < my_sub {
            return true;
        }
        if is_commit {
            *sub = par_sub;
            return true;
        }
        if { p.add(ext_off).cast::<i32>().read_unaligned() } != 0 {
            return true;
        }
        *p.add(on_off).cast::<bool>() = false;
        false
    }
}
unsafe fn subxact_drain_list(
    list: &mut Vec<*mut u8>,
    sub_off: usize,
    ext_off: usize,
    on_off: usize,
    is_commit: bool,
    my_sub: u32,
    par_sub: u32,
) -> Vec<*mut u8> {
    let mut dropped = Vec::new();
    list.retain(|&p| {
        let keep = unsafe {
            subxact_filter_entry(p, sub_off, ext_off, on_off, is_commit, my_sub, par_sub)
        };
        if !keep {
            dropped.push(p);
        }
        keep
    });
    dropped
}
pub unsafe extern "C" fn sift_r3_gbuf_on_subxact(is_commit: bool, my_sub: u32, par_sub: u32) {
    unsafe {
        let to_drop_gb: Vec<(*mut c_void, usize)> = XACT_GBUFS.with(|v| {
            {
                subxact_drain_list(
                    &mut v.borrow_mut(),
                    GB_SUBID,
                    GB_EXT_HOLDS,
                    GB_ON_XACT,
                    is_commit,
                    my_sub,
                    par_sub,
                )
            }
            .into_iter()
            .map(|gb| {
                (
                    *gb.add(GB_CX).cast::<*mut c_void>(),
                    sift_f2_gbuf_bytes(gb.cast()),
                )
            })
            .collect()
        });
        for (cx, bytes) in to_drop_gb {
            {
                sift_cache_delete_context(cx.cast());
                sift_mem_release_os(bytes);
            }
        }
        let to_drop_pin: Vec<*mut c_void> = XACT_PINS.with(|v| {
            {
                subxact_drain_list(
                    &mut v.borrow_mut(),
                    PIN_SUBID,
                    PIN_EXT_HOLDS,
                    PIN_ON_XACT,
                    is_commit,
                    my_sub,
                    par_sub,
                )
            }
            .into_iter()
            .map(|pin| *pin.add(PIN_CX).cast::<*mut c_void>())
            .collect()
        });
        for cx in to_drop_pin {
            sift_cache_delete_context(cx.cast());
        }
    }
}
fn ensure_xact_hooks() {
    let mut r = StorageMetadata {
        kind: 10,
        ..Default::default()
    };
    r.result_code = 3;
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2_gbuf_track_xact(gb: *mut c_void) {
    unsafe {
        ensure_xact_hooks();
        let p = gb.cast::<u8>();
        p.add(GB_SUBID)
            .cast::<u32>()
            .write_unaligned(stor_globals().block);
        if !*p.add(GB_ON_XACT).cast::<bool>() {
            *p.add(GB_ON_XACT).cast::<bool>() = true;
            XACT_GBUFS.with(|v| v.borrow_mut().push(p));
        }
    }
}
pub unsafe fn sift_f2_gbuf_untrack_xact(gb: *mut c_void) {
    unsafe {
        let p = gb.cast::<u8>();
        if *p.add(GB_ON_XACT).cast::<bool>() {
            *p.add(GB_ON_XACT).cast::<bool>() = false;
            XACT_GBUFS.with(|v| v.borrow_mut().retain(|&x| x != p));
        }
    }
}
pub unsafe fn sift_f2_pin_track_xact(pin: *mut c_void) {
    unsafe {
        ensure_xact_hooks();
        let p = pin.cast::<u8>();
        p.add(PIN_SUBID)
            .cast::<u32>()
            .write_unaligned(stor_globals().block);
        if !*p.add(PIN_ON_XACT).cast::<bool>() {
            *p.add(PIN_ON_XACT).cast::<bool>() = true;
            XACT_PINS.with(|v| v.borrow_mut().push(p));
        }
    }
}
pub unsafe fn sift_f2_pin_untrack_xact(pin: *mut c_void) {
    unsafe {
        let p = pin.cast::<u8>();
        if *p.add(PIN_ON_XACT).cast::<bool>() {
            *p.add(PIN_ON_XACT).cast::<bool>() = false;
            XACT_PINS.with(|v| v.borrow_mut().retain(|&x| x != p));
        }
    }
}
pub(crate) unsafe fn sift_r3_pin_gone_cb(arg: *mut c_void) {
    let pin = arg.cast::<u8>();
    unsafe {
        sift_f2_pin_untrack_xact(arg);
        let head = ptr::addr_of_mut!((*pin.add(PIN_HOLDS).cast::<DListHead>()).head);
        let mut cur = (*head).next;
        while !cur.is_null() && cur != head {
            let next = (*cur).next;
            let slot = cur.byte_sub(16).cast::<CGbufPinSlot>();
            pin_slot_detach(slot);
            cur = next;
        }
    }
}
pub(crate) unsafe fn sift_r3_gbuf_gone_cb(arg: *mut c_void) {
    let gb = arg.cast::<u8>();
    unsafe {
        sift_f2_gbuf_untrack_xact(arg);
        let pin = *gb.add(GB_PIN).cast::<*mut u8>();
        if !pin.is_null() {
            pin_slot_detach(gb.add(GB_PIN_SLOT).cast());
            {
                let _p = pin.add(PIN_EXT_HOLDS).cast::<i32>();
                _p.write_unaligned(_p.read_unaligned() - (1));
            }
            sift_f2_pin_release(pin.cast());
        }
    }
}
/* ---- Rust-only gbuf_ffi hooks ---- */
pub unsafe fn sift_r3_gb_pin_cache_cx_try(
    cx_out: *mut *mut sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|__eb| {
        let err: *mut sift_abi::SiftErrBuf = __eb;
        let mut r = ColumnProjection::default();
        let st = unsafe { r.buffer(err) };
        if st == SiftStatus::Ok {
            unsafe { *cx_out = r.relation.cast() };
        }
        st
    })
}

pub unsafe fn sift_r3_gb_pin_build_try(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    d: *const CPartDesc,
    part_id: u32,
    pin_out: *mut *mut c_void,
    relid_out: *mut u32,
    relhash_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|__eb| {
        let err: *mut sift_abi::SiftErrBuf = __eb;
        unsafe {
            let res = (|| -> Result<(*mut c_void, u32, u32), SiftError> {
                let old = sift_r3_mcxt_current();
                let cx = stor_mcxt_create(old, c"sift cache f2 part pin".as_ptr(), 2)?;
                sift_r3_mcxt_switch(cx);
                let build = (|| -> Result<*mut c_void, SiftError> {
                    let pin = { stor_mcxt_alloc_zero(cx, PIN_SZ)? }.cast::<u8>();
                    let _g = stor_globals();
                    {
                        dlist_init_h(pin.add(PIN_HOLDS).cast());
                        stor_mcxt_reg_cb(
                            cx,
                            (sift_r3_pin_gone_cb as *mut u8).cast(),
                            pin.cast(),
                            pin.add(PIN_GONE).cast(),
                        )?;
                        sift_f2d_rel_locator(rel, pin.cast());
                        pin.add(16).cast::<u64>().write_unaligned((*d).part_gen);
                        pin.add(24).cast::<u32>().write_unaligned(part_id);
                        *pin.add(PIN_CX).cast::<*mut c_void>() = cx.cast();
                    }
                    let mut vr = ColumnProjection {
                        index: store.cast(),
                        predicate: d.cast_mut().cast(),
                        oid: part_id,
                        ..ColumnProjection::new(9, 0, rel.cast())
                    };
                    vr.buffer_result()?;
                    let part = vr.predicate;
                    {
                        *pin.add(PIN_PART).cast::<*mut c_void>() = part;
                        *part.byte_add(104).cast::<*mut u8>() = pin;
                    }
                    let mut gr = WriteDeletes {
                        kind: 12,
                        relation: rel.cast(),
                        snapshot: part.cast(),
                        ..Default::default()
                    };
                    gr.delete_result()?;
                    let gdir = gr.snapshot.cast::<CGranuleDesc>();
                    *pin.add(PIN_GDIR).cast::<*mut CGranuleDesc>() = gdir;
                    let s0 = stor_store_info(store, 0);
                    if s0.ordinal != 0 {
                        let mut cmr = PartitionTier {
                            partition: store.cast(),
                            data: part.cast(),
                            ..PartitionTier::new(3, 0, rel.cast())
                        };
                        cmr.target = cx.cast();
                        cmr.partition_result()?;
                        *pin.add(PIN_COL_MAP).cast::<*mut c_void>() =
                            core::ptr::with_exposed_provenance_mut(cmr.value as usize);
                    }
                    let ng = part_ngranules(part.cast());
                    let mut tmin = u64::MAX;
                    let mut tmax = 0u64;
                    for gd in sift_pg_base::guard::opt_slice(gdir, ng as usize) {
                        tmin = tmin.min(gd.tid_min);
                        tmax = tmax.max(gd.tid_max);
                    }
                    {
                        pin.add(PIN_TID_MIN).cast::<u64>().write_unaligned(tmin);
                        pin.add(PIN_TID_MAX).cast::<u64>().write_unaligned(tmax);
                        *pin.add(PIN_DESC).cast::<CPartDesc>() = *d;
                        pin.add(PIN_DV_BLK)
                            .cast::<u32>()
                            .write_unaligned(INVALID_BLOCK_NUMBER);
                    }
                    Ok(pin.cast())
                })();
                sift_r3_mcxt_switch(old);
                let pin = build?;
                let ri = stor_rel_info(rel, ptr::null_mut());
                Ok((pin, ri.block, ri.part_id))
            })();
            let (v, st) = res_to_status(res, err);
            if let Some((pin, rid, rhash)) = v {
                {
                    *pin_out = pin;
                    *relid_out = rid;
                    *relhash_out = rhash;
                }
            }
            st
        }
    })
}
pub unsafe fn sift_r3_gb_rel_key_info(
    rel: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    spc_out: &mut u32,
    db_out: &mut u32,
    relnum_out: &mut u32,
    relid_out: &mut u32,
    shash_out: &mut u32,
) {
    unsafe {
        let mut loc = CRelFileLocator {
            spc_oid: 0,
            db_oid: 0,
            rel_number: 0,
        };
        let ri = stor_rel_info(rel, (&raw mut loc).cast());
        let shash = if store.is_null() {
            0
        } else {
            stor_store_info(store, 0).oid
        };
        *spc_out = loc.spc_oid;
        *db_out = loc.db_oid;
        *relnum_out = loc.rel_number;
        *relid_out = ri.block;
        *shash_out = shash;
    }
}
pub unsafe fn sift_r3_gb_stats_pin(hit: bool) {
    let mut r = StoreLayout {
        kind: 8,
        mode: 11,
        result_code: SIFT_CACHE_CLS_PIN,
        count: i32::from(hit),
        ..Default::default()
    };
    unsafe { r.inspect() };
}

pub unsafe fn sift_r3_gb_single_row_init_try(
    rel: *mut HostRel,
    e: *const c_void,
    l0_head: u32,
    tid: u64,
    ncols: u16,
    gb_out: &mut *mut c_void,
    old_cx_out: &mut *mut sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|__eb| {
        let err: *mut sift_abi::SiftErrBuf = __eb;
        unsafe {
            let res = (|| -> Result<(*mut c_void, *mut c_void), SiftError> {
                let g = stor_globals();
                let top = g.relation;
                let pin_cx = stor_mcxt_create(top.cast(), c"sift cache f2 part pin".as_ptr(), 2)?;
                let pin = { stor_mcxt_alloc_zero(pin_cx, PIN_SZ)? }.cast::<u8>();
                let cx = stor_mcxt_create(top.cast(), c"sift f2 granule".as_ptr(), 0)?;
                let old = sift_r3_mcxt_current();
                sift_r3_mcxt_switch(cx);
                let gb = { stor_mcxt_alloc_zero(cx, GBUF_SZ)? }.cast::<u8>();
                let part_id = { *(e.cast::<u64>()) } as u32;
                {
                    sift_f2d_rel_locator(rel, pin.cast());
                    pin.add(24).cast::<u32>().write_unaligned(part_id);
                    pin.add(PIN_REF).cast::<u32>().write_unaligned(1);
                    pin.add(PIN_EXT_HOLDS).cast::<i32>().write_unaligned(1);
                    *pin.add(PIN_UNCACHED).cast::<bool>() = true;
                    pin.add(PIN_LRU_TICK)
                        .cast::<u64>()
                        .write_unaligned(sift_cache_tick());
                    *pin.add(PIN_CX).cast::<*mut c_void>() = pin_cx.cast();
                    dlist_init_h(pin.add(PIN_HOLDS).cast());
                    stor_mcxt_reg_cb(
                        pin_cx,
                        (sift_r3_pin_gone_cb as *mut u8).cast(),
                        pin.cast(),
                        pin.add(PIN_GONE).cast(),
                    )?;
                    let desc = pin.add(PIN_DESC);
                    desc.add(12).cast::<u32>().write_unaligned(l0_head);
                    *desc.add(9) = SIFT_PART_EXT_SLAB;
                    desc.add(16)
                        .cast::<u32>()
                        .write_unaligned(INVALID_BLOCK_NUMBER);
                    pin.add(PIN_DV_BLK)
                        .cast::<u32>()
                        .write_unaligned(INVALID_BLOCK_NUMBER);
                    *pin.add(PIN_DV_CURRENT).cast::<bool>() = true;
                    pin.add(PIN_TID_MIN).cast::<u64>().write_unaligned(tid);
                    pin.add(PIN_TID_MAX).cast::<u64>().write_unaligned(tid);
                    gb.add(GB_REF).cast::<u32>().write_unaligned(1);
                    *gb.add(GB_CX).cast::<*mut c_void>() = cx.cast();
                    pin_slot_attach(pin, gb.add(GB_PIN_SLOT).cast(), gb.add(GB_PIN).cast());
                    stor_mcxt_reg_cb(
                        cx,
                        (sift_r3_gbuf_gone_cb as *mut u8).cast(),
                        gb.cast(),
                        ptr::null_mut(),
                    )?;
                    gb.add(GB_GID).cast::<u32>().write_unaligned(0);
                    gb.add(GB_NROWS).cast::<u16>().write_unaligned(1);
                    gb.add(GB_NCOLS).cast::<u16>().write_unaligned(ncols);
                }
                Ok((gb.cast(), old.cast()))
            })();
            let (v, st) = res_to_status(res, err);
            if let Some((gb, old)) = v {
                *gb_out = gb;
                *old_cx_out = old.cast();
            }
            st
        }
    })
}
pub unsafe fn sift_r3_gb_count_dv_full_load() {
    let mut r = StoreLayout {
        kind: 6,
        mode: 6,
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_gb_count_dv_v2_neg_hit() {
    let mut r = StoreLayout {
        kind: 6,
        mode: 6,
        result_code: 1,
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_r3_gb_patch_try(
    patch: unsafe extern "C" fn(*mut c_void, c_int),
    gb: *mut c_void,
    phys: c_int,
) -> Result<(), SiftError> {
    let mut r = ColumnProjection {
        index: gb.cast(),
        ..ColumnProjection::new(1, phys, (patch as *mut u8).cast())
    };
    unsafe { r.buffer_result() }
}
pub unsafe fn sift_r3_gb_lru_hold(hold: *mut c_void) {
    let mut r = StoreLayout {
        kind: 8,
        mode: 13,
        store: hold.cast(),
        ..Default::default()
    };
    unsafe { r.inspect() };
}
/* ---- Direct C-ABI granule buffer loaders (replaces gbuf_make + sift_f2_gbuf_load*) ---- */

unsafe fn gbuf_make_inner(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin_ptr: *mut c_void,
    g: u32,
    parent: *mut sift_abi::HostMemCtx,
    lazy: bool,
    want: *const bool,
    load_chunks: bool,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let name = if lazy {
            c"sift cache f2 granule".as_ptr()
        } else {
            c"sift f2 granule".as_ptr()
        };
        let cx = stor_mcxt_create(parent, name, 1)?;
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(cx);
        let res = (|| -> Result<*mut c_void, SiftError> {
            let gb = { stor_mcxt_alloc_zero(cx, GBUF_SZ)? }.cast::<u8>();
            let pin = pin_ptr.cast::<u8>();
            let glob = stor_globals();
            {
                gb.add(GB_REF).cast::<u32>().write_unaligned(1);
                *gb.add(GB_CX).cast::<*mut c_void>() = cx.cast();
                *gb.add(GB_STORE).cast::<*mut c_void>() =
                    if lazy { ptr::null_mut() } else { store.cast() };
                pin_slot_attach(pin, gb.add(GB_PIN_SLOT).cast(), gb.add(GB_PIN).cast());
                {
                    let _p = pin.add(PIN_REF).cast::<u32>();
                    _p.write_unaligned(_p.read_unaligned() + (1));
                }
                {
                    let _p = pin.add(PIN_EXT_HOLDS).cast::<i32>();
                    _p.write_unaligned(_p.read_unaligned() + (1));
                }
                stor_mcxt_reg_cb(
                    cx,
                    (sift_r3_gbuf_gone_cb as *mut u8).cast(),
                    gb.cast(),
                    ptr::null_mut(),
                )?;
                gb.add(GB_GID).cast::<u32>().write_unaligned(g);
            }
            let part = {
                *pin.add(PIN_PART)
                    .cast::<*mut sift_pg_col::host::types::CSiftPart>()
            };
            let gdir = *pin.add(PIN_GDIR).cast::<*const CGranuleDesc>();
            if lazy {
                let lg =
                    { stor_mcxt_alloc_zero(cx, size_of::<CLazyGranule>())? }.cast::<CLazyGranule>();
                *gb.add(GB_LAZY).cast::<*mut CLazyGranule>() = lg;
                { sift_r3_lazy_granule_open_desc(rel, part, g, gdir.add(g as usize), lg) }?;
                {
                    let gd: CGranuleDesc = ptr::read((&raw const (*lg).gd));
                    *gb.add(GB_GDESC).cast::<CGranuleDesc>() = gd;
                    *gb.add(GB_REC).cast::<*mut c_char>() = (*lg).rec;
                    sift_rs_granule_open_part(
                        rel,
                        part,
                        (*lg).rec,
                        gd.data_len,
                        gb.add(GB_GDESC).cast(),
                        gb.add(GB_VIEW).cast(),
                    )?;
                }
            } else {
                {
                    *gb.add(GB_GDESC).cast::<CGranuleDesc>() = *gdir.add(g as usize);
                    sift_f2_gbuf_init_sliced(rel, gb.cast(), want, load_chunks);
                }
            }
            let gdesc = *gb.add(GB_GDESC).cast::<CGranuleDesc>();
            let ncols = part_ncols(part);
            let all_frozen = (gdesc.flags & SIFT_GDESC_ALL_FROZEN) != 0;
            let single_xact = (gdesc.flags & SIFT_GDESC_SINGLE_XACT) != 0;
            {
                gb.add(GB_NROWS).cast::<u16>().write_unaligned(gdesc.nrows);
                gb.add(GB_NCOLS).cast::<u16>().write_unaligned(ncols);
                *gb.add(GB_ALL_FROZEN).cast::<bool>() = all_frozen;
                *gb.add(GB_SINGLE_XACT).cast::<bool>() = single_xact;
            }
            if single_xact {
                {
                    gb.add(GB_SXMIN)
                        .cast::<u32>()
                        .write_unaligned(gdesc.min_xid as u32);
                    gb.add(GB_SCMIN)
                        .cast::<u32>()
                        .write_unaligned(gdesc.single_cmin);
                }
            } else if !all_frozen {
                let mut vers = ptr::null_mut();
                { sift_r3_part_read_vers(rel, part, gdir, g, &mut vers) }?;
                *gb.add(GB_VERS).cast::<*mut c_void>() = vers.cast();
            }
            let vers_null = (*gb.add(GB_VERS).cast::<*mut c_void>()).is_null();
            {
                *gb.add(GB_ALL_FROZEN).cast::<bool>() = all_frozen || (!single_xact && vers_null);
                let nc = usize::from(ncols);
                let slots = [
                    (GB_COL_DEC, nc),
                    (GB_COL_I, nc * size_of::<*mut i64>()),
                    (GB_COL_F, nc * size_of::<*mut f64>()),
                    (GB_COL_S, nc * size_of::<*mut CStrCell>()),
                    (GB_COL_TAG, nc * size_of::<*mut u8>()),
                    (GB_COL_ISNULL, nc * size_of::<*mut bool>()),
                ];
                for (off, sz) in slots {
                    *gb.add(off).cast::<*mut c_void>() = stor_mcxt_alloc_zero(cx, sz)?;
                }
                if parent == glob.relation.cast() {
                    sift_f2_gbuf_track_xact(gb.cast());
                }
            }
            Ok(gb.cast())
        })();
        sift_r3_mcxt_switch(old);
        res
    }
}
pub unsafe fn sift_f2_gbuf_load_cols(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut c_void,
    g: u32,
    want: *const bool,
) -> *mut c_void {
    unsafe {
        sift_f2_pin_mark_scan(pin);
        let top = stor_globals().relation;
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(
                gbuf_make_inner(rel, store, pin, g, top.cast(), false, want, true),
                eb,
            );
            if let Some(p) = v {
                *out = p;
            }
            st
        })
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_load(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut SiftF2PartPin,
    g: u32,
) -> *mut SiftF2GranuleBuf {
    unsafe { sift_f2_gbuf_load_cols(rel, store, pin.cast(), g, ptr::null()).cast() }
}
pub unsafe extern "C" fn sift_f2_gbuf_open_sliced(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut SiftF2PartPin,
    g: u32,
    parent: *mut sift_abi::HostMemCtx,
) -> *mut SiftF2GranuleBuf {
    unsafe {
        sift_f2_pin_mark_scan(pin.cast());
        let p = if parent.is_null() {
            stor_globals().relation
        } else {
            parent.cast()
        };
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(
                gbuf_make_inner(
                    rel,
                    store,
                    pin.cast(),
                    g,
                    p.cast(),
                    false,
                    ptr::null(),
                    false,
                ),
                eb,
            );
            if let Some(gb) = v {
                *out = gb.cast();
            }
            st
        })
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_load_lazy(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut SiftF2PartPin,
    g: u32,
    parent: *mut sift_abi::HostMemCtx,
) -> *mut SiftF2GranuleBuf {
    unsafe {
        let gb = pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(
                gbuf_make_inner(rel, store, pin.cast(), g, parent, true, ptr::null(), false),
                eb,
            );
            if let Some(p) = v {
                *out = p;
            }
            st
        });
        let lg = *gb.byte_add(GB_LAZY).cast::<*mut CLazyGranule>();
        let tid_chunk = SIFT_COL_TID_IDX;
        let mut bytes: u64 = 0;
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_r3_lazy_granule_load(rel, lg, &tid_chunk, 1, &mut bytes)
        });
        let _ = sift_f2_gbuf_tids(gb);
        gb.cast()
    }
}
