//! Pure-Rust gbuf ResourceOwner / SubXact tracking, pin builder, and granule loader,
//! replacing `src/host_pg/f2_storage_pg_gbuf.c`.

use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{CGranuleDesc, CPartDesc, CRelFileLocator};
use crate::f2d_storage_ffi::granule_abi::{CGranuleView, CStrCell};
use crate::f2d_storage_ffi::granule_core_ffi::sift_rs_granule_open_part;
use crate::f2d_storage_ffi::stor_pg::hooks::sift_f2d_rel_locator;
use crate::f2d_storage_ffi::stor_pg::{
    SiftF2StorReq, st_fast, st_op, st_op_res, stor_globals, stor_mcxt_alloc_zero, stor_mcxt_create,
    stor_mcxt_reg_cb, stor_rel_info, stor_store_info,
};
use crate::flip7_core_root::cache_lru::{DListHead, DListNode};
use crate::guard::host_try;
use crate::r3_core_ffi::cachebudget_evict::sift_cache_tick;
use crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context;
use crate::r3_core_ffi::memtrack::sift_mem_release_os;
use crate::r3_f2_gp_ffi::du_pg::{SiftF2DuReq, du_op_res, res_to_status};
use crate::r3_f2_gp_ffi::f2_part_ffi::part_ncols;
use crate::r3_f2_gp_ffi::gbuf_ffi::gbuf::{
    sift_f2_gbuf_bytes, sift_f2_gbuf_ref, sift_f2_gbuf_tids, sift_f2_gbuf_unref,
};
use crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::{sift_f2_pin_mark_scan, sift_f2_pin_release};
use crate::r3_f2_gp_ffi::gbuf_ffi::slice::sift_f2_gbuf_init_sliced;
use crate::r3_f2_gp_ffi::granule_abi::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::r3_f2_gp_ffi::granule_part_ffi::read_exports::{
    sift_r3_lazy_granule_load, sift_r3_lazy_granule_open_desc, sift_r3_part_read_vers,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::{CLazyGranule, part_ngranules};
use crate::r3_f2_pc_ffi::pg_rs_call_out;

const PIN_SZ: usize = 720;
const GBUF_SZ: usize = 416;
const SIFT_CACHE_CLS_PIN: c_int = 1;
const SIFT_GDESC_ALL_FROZEN: u16 = 1 << 0;
const SIFT_GDESC_SINGLE_XACT: u16 = 16;
const SIFT_COL_TID_IDX: c_int = 0;

// Verified `SiftF2PartPin` offsets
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

// Verified `SiftF2GranuleBuf` offsets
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
pub(crate) struct CPinSlot {
    pub pin: *mut u8,
    pub slot: *mut *mut u8,
    pub node: DListNode,
}

thread_local! {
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
        let p = (*n).prev;
        let nx = (*n).next;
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

pub(crate) unsafe fn pin_slot_attach(pin: *mut u8, s: *mut CPinSlot, slot: *mut *mut u8) {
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

pub(crate) unsafe fn pin_slot_detach(s: *mut CPinSlot) {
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
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 10;
    r.i32s[1] = i32::from(is_gbuf);
    r.i32s[2] = kind;
    r.p[0] = obj;
    unsafe { st_fast(1, &mut r) };
}

/* ---- Direct C-ABI ResourceOwner & SubXact callbacks/exports ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_hold_gone_cb(pin: *mut c_void) {
    unsafe {
        *pin.cast::<u8>().add(PIN_EXT_HOLDS).cast::<i32>() -= 1;
        sift_f2_pin_release(pin);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_gbuf_hold_gone_cb(gb: *mut c_void) {
    unsafe {
        *gb.cast::<u8>().add(GB_EXT_HOLDS).cast::<i32>() -= 1;
        sift_f2_gbuf_unref(gb);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_hold(pin: *mut c_void) -> *mut c_void {
    unsafe {
        resowner_op(pin, false, 2);
        *pin.cast::<u8>().add(PIN_EXT_HOLDS).cast::<i32>() += 1;
        resowner_op(pin, false, 0);
    }
    pin
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_hold_ref(pin: *mut c_void) -> *mut c_void {
    unsafe {
        resowner_op(pin, false, 2);
        *pin.cast::<u8>().add(PIN_REF).cast::<u32>() += 1;
        sift_f2_pin_hold(pin)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_disown(pin: *mut c_void) {
    unsafe {
        *pin.cast::<u8>().add(PIN_EXT_HOLDS).cast::<i32>() -= 1;
        resowner_op(pin, false, 1);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_unhold(pin: *mut c_void) {
    unsafe {
        sift_f2_pin_disown(pin);
        sift_f2_pin_release(pin);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_hold(gb: *mut c_void) -> *mut c_void {
    unsafe {
        resowner_op(gb, true, 2);
        *gb.cast::<u8>().add(GB_EXT_HOLDS).cast::<i32>() += 1;
        resowner_op(gb, true, 0);
    }
    gb
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_hold_ref(gb: *mut c_void) -> *mut c_void {
    unsafe {
        resowner_op(gb, true, 2);
        let g = sift_f2_gbuf_ref(gb);
        sift_f2_gbuf_hold(g)
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_unhold(gb: *mut c_void) {
    unsafe {
        *gb.cast::<u8>().add(GB_EXT_HOLDS).cast::<i32>() -= 1;
        resowner_op(gb, true, 1);
        sift_f2_gbuf_unref(gb);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_gbuf_on_xact_end() {
    XACT_GBUFS.with(|v| {
        for gb in v.borrow_mut().drain(..) {
            unsafe { *gb.add(GB_ON_XACT).cast::<bool>() = false };
        }
    });
    XACT_PINS.with(|v| {
        for pin in v.borrow_mut().drain(..) {
            unsafe { *pin.add(PIN_ON_XACT).cast::<bool>() = false };
        }
    });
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
    let sub = unsafe { p.add(sub_off).cast::<u32>() };
    if unsafe { *sub } < my_sub {
        return true;
    }
    if is_commit {
        unsafe { *sub = par_sub };
        return true;
    }
    if unsafe { *p.add(ext_off).cast::<i32>() } != 0 {
        return true;
    }
    unsafe { *p.add(on_off).cast::<bool>() = false };
    false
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_gbuf_on_subxact(is_commit: bool, my_sub: u32, par_sub: u32) {
    let to_drop_gb: Vec<(*mut c_void, usize)> = XACT_GBUFS.with(|v| {
        unsafe {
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
        .map(|gb| unsafe {
            (
                *gb.add(GB_CX).cast::<*mut c_void>(),
                sift_f2_gbuf_bytes(gb.cast()),
            )
        })
        .collect()
    });
    for (cx, bytes) in to_drop_gb {
        unsafe {
            sift_cache_delete_context(cx);
            sift_mem_release_os(bytes);
        }
    }
    let to_drop_pin: Vec<*mut c_void> = XACT_PINS.with(|v| {
        unsafe {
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
        .map(|pin| unsafe { *pin.add(PIN_CX).cast::<*mut c_void>() })
        .collect()
    });
    for cx in to_drop_pin {
        unsafe { sift_cache_delete_context(cx) };
    }
}

unsafe fn ensure_xact_hooks() {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 10;
    r.i32s[2] = 3;
    unsafe { st_fast(1, &mut r) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_track_xact(gb: *mut c_void) {
    unsafe {
        ensure_xact_hooks();
        let p = gb.cast::<u8>();
        *p.add(GB_SUBID).cast::<u32>() = stor_globals().u32s[1];
        if !*p.add(GB_ON_XACT).cast::<bool>() {
            *p.add(GB_ON_XACT).cast::<bool>() = true;
            XACT_GBUFS.with(|v| v.borrow_mut().push(p));
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_untrack_xact(gb: *mut c_void) {
    let p = gb.cast::<u8>();
    if unsafe { *p.add(GB_ON_XACT).cast::<bool>() } {
        unsafe { *p.add(GB_ON_XACT).cast::<bool>() = false };
        XACT_GBUFS.with(|v| v.borrow_mut().retain(|&x| x != p));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_track_xact(pin: *mut c_void) {
    unsafe {
        ensure_xact_hooks();
        let p = pin.cast::<u8>();
        *p.add(PIN_SUBID).cast::<u32>() = stor_globals().u32s[1];
        if !*p.add(PIN_ON_XACT).cast::<bool>() {
            *p.add(PIN_ON_XACT).cast::<bool>() = true;
            XACT_PINS.with(|v| v.borrow_mut().push(p));
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_pin_untrack_xact(pin: *mut c_void) {
    let p = pin.cast::<u8>();
    if unsafe { *p.add(PIN_ON_XACT).cast::<bool>() } {
        unsafe { *p.add(PIN_ON_XACT).cast::<bool>() = false };
        XACT_PINS.with(|v| v.borrow_mut().retain(|&x| x != p));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pin_gone_cb(arg: *mut c_void) {
    let pin = arg.cast::<u8>();
    unsafe {
        sift_f2_pin_untrack_xact(arg);
        let head = ptr::addr_of_mut!((*pin.add(PIN_HOLDS).cast::<DListHead>()).head);
        let mut cur = (*head).next;
        while !cur.is_null() && cur != head {
            let next = (*cur).next;
            let slot = cur.cast::<u8>().sub(16).cast::<CPinSlot>();
            pin_slot_detach(slot);
            cur = next;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_gbuf_gone_cb(arg: *mut c_void) {
    let gb = arg.cast::<u8>();
    unsafe {
        sift_f2_gbuf_untrack_xact(arg);
        let pin = *gb.add(GB_PIN).cast::<*mut u8>();
        if !pin.is_null() {
            pin_slot_detach(gb.add(GB_PIN_SLOT).cast());
            *pin.add(PIN_EXT_HOLDS).cast::<i32>() -= 1;
            sift_f2_pin_release(pin.cast());
        }
    }
}

/* ---- Rust-only gbuf_ffi hooks ---- */

pub unsafe fn sift_r3_gb_pin_cache_cx_try(
    cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 0;
    let st = unsafe { st_op(6, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *cx_out = r.p[0] };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_gb_pin_build_try(
    rel: *mut c_void,
    store: *mut c_void,
    d: *const CPartDesc,
    part_id: u32,
    pin_out: *mut *mut c_void,
    relid_out: *mut u32,
    relhash_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(*mut c_void, u32, u32), SiftError> {
        let old = unsafe { sift_r3_mcxt_current() };
        let cx = unsafe { stor_mcxt_create(old, c"sift cache f2 part pin".as_ptr(), 2)? };
        unsafe { sift_r3_mcxt_switch(cx) };
        let build = (|| -> Result<*mut c_void, SiftError> {
            let pin = unsafe { stor_mcxt_alloc_zero(cx, PIN_SZ)? }.cast::<u8>();
            let g = unsafe { stor_globals() };
            unsafe {
                dlist_init_h(pin.add(PIN_HOLDS).cast());
                stor_mcxt_reg_cb(
                    cx,
                    sift_r3_pin_gone_cb as *mut c_void,
                    pin.cast(),
                    pin.add(PIN_GONE).cast(),
                )?;
                sift_f2d_rel_locator(rel, pin.cast());
                *pin.add(16).cast::<u64>() = (*d).part_gen;
                *pin.add(24).cast::<u32>() = part_id;
                *pin.add(PIN_CX).cast::<*mut c_void>() = cx;
            }
            let mut vr = SiftF2StorReq::default();
            vr.i32s[0] = 9;
            vr.p[0] = rel;
            vr.p[1] = store;
            vr.p[2] = d.cast_mut().cast();
            vr.u32s[0] = part_id;
            unsafe { st_op_res(6, &mut vr)? };
            let part = vr.p[2];
            unsafe {
                *pin.add(PIN_PART).cast::<*mut c_void>() = part;
                // SiftPart.pin is at offset 104
                *part.cast::<u8>().add(104).cast::<*mut u8>() = pin;
            }
            let mut gr = SiftF2DuReq::default();
            gr.i32s[0] = 12;
            gr.p[0] = rel;
            gr.p[1] = part;
            unsafe { du_op_res(1, &mut gr)? };
            let gdir = gr.p[1].cast::<CGranuleDesc>();
            unsafe { *pin.add(PIN_GDIR).cast::<*mut CGranuleDesc>() = gdir };
            let s0 = unsafe { stor_store_info(store, 0) };
            if s0.i32s[5] != 0 {
                let mut cmr = SiftF2StorReq::default();
                cmr.i32s[0] = 3;
                cmr.p[0] = rel;
                cmr.p[1] = store;
                cmr.p[2] = part;
                cmr.p[4] = cx;
                unsafe { st_op_res(3, &mut cmr)? };
                unsafe {
                    *pin.add(PIN_COL_MAP).cast::<*mut c_void>() =
                        cmr.u64s[0] as usize as *mut c_void
                };
            }
            let ng = unsafe { part_ngranules(part) };
            let mut tmin = u64::MAX;
            let mut tmax = 0u64;
            for g in 0..ng as usize {
                let gd = unsafe { &*gdir.add(g) };
                tmin = tmin.min(gd.tid_min);
                tmax = tmax.max(gd.tid_max);
            }
            unsafe {
                *pin.add(PIN_TID_MIN).cast::<u64>() = tmin;
                *pin.add(PIN_TID_MAX).cast::<u64>() = tmax;
                *pin.add(PIN_DESC).cast::<CPartDesc>() = *d;
                *pin.add(PIN_DV_BLK).cast::<u32>() = INVALID_BLOCK_NUMBER;
            }
            Ok(pin.cast())
        })();
        unsafe { sift_r3_mcxt_switch(old) };
        let pin = build?;
        let ri = unsafe { stor_rel_info(rel, ptr::null_mut()) };
        Ok((pin, ri.u32s[1], ri.u32s[2]))
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some((pin, rid, rhash)) = v {
        unsafe {
            *pin_out = pin;
            *relid_out = rid;
            *relhash_out = rhash;
        }
    }
    st
}

pub unsafe fn sift_r3_gb_rel_key_info(
    rel: *mut c_void,
    store: *const c_void,
    spc_out: *mut u32,
    db_out: *mut u32,
    relnum_out: *mut u32,
    relid_out: *mut u32,
    shash_out: *mut u32,
) {
    let mut loc = CRelFileLocator {
        spc_oid: 0,
        db_oid: 0,
        rel_number: 0,
    };
    let ri = unsafe { stor_rel_info(rel, (&raw mut loc).cast()) };
    let shash = if store.is_null() {
        0
    } else {
        unsafe { stor_store_info(store, 0).u32s[0] }
    };
    unsafe {
        *spc_out = loc.spc_oid;
        *db_out = loc.db_oid;
        *relnum_out = loc.rel_number;
        *relid_out = ri.u32s[1];
        *shash_out = shash;
    }
}

pub unsafe fn sift_r3_gb_stats_pin(hit: bool) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 11;
    r.i32s[2] = SIFT_CACHE_CLS_PIN;
    r.i32s[3] = i32::from(hit);
    unsafe { st_fast(2, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_gb_single_row_init_try(
    rel: *mut c_void,
    e: *const c_void,
    l0_head: u32,
    tid: u64,
    ncols: u16,
    gb_out: *mut *mut c_void,
    old_cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(*mut c_void, *mut c_void), SiftError> {
        let g = unsafe { stor_globals() };
        let top = g.p[0];
        let pin_cx = unsafe { stor_mcxt_create(top, c"sift cache f2 part pin".as_ptr(), 2)? };
        let pin = unsafe { stor_mcxt_alloc_zero(pin_cx, PIN_SZ)? }.cast::<u8>();
        let cx = unsafe { stor_mcxt_create(top, c"sift f2 granule".as_ptr(), 0)? };
        let old = unsafe { sift_r3_mcxt_current() };
        unsafe { sift_r3_mcxt_switch(cx) };
        let gb = unsafe { stor_mcxt_alloc_zero(cx, GBUF_SZ)? }.cast::<u8>();
        let part_id = unsafe { *(e.cast::<u64>()) } as u32;
        unsafe {
            sift_f2d_rel_locator(rel, pin.cast());
            *pin.add(24).cast::<u32>() = part_id;
            *pin.add(PIN_REF).cast::<u32>() = 1;
            *pin.add(PIN_EXT_HOLDS).cast::<i32>() = 1;
            *pin.add(PIN_UNCACHED).cast::<bool>() = true;
            *pin.add(PIN_LRU_TICK).cast::<u64>() = sift_cache_tick();
            *pin.add(PIN_CX).cast::<*mut c_void>() = pin_cx;
            dlist_init_h(pin.add(PIN_HOLDS).cast());
            stor_mcxt_reg_cb(
                pin_cx,
                sift_r3_pin_gone_cb as *mut c_void,
                pin.cast(),
                pin.add(PIN_GONE).cast(),
            )?;
            let desc = pin.add(PIN_DESC);
            *desc.add(12).cast::<u32>() = l0_head;
            *desc.add(9) = SIFT_PART_EXT_SLAB;
            *desc.add(16).cast::<u32>() = INVALID_BLOCK_NUMBER;
            *pin.add(PIN_DV_BLK).cast::<u32>() = INVALID_BLOCK_NUMBER;
            *pin.add(PIN_DV_CURRENT).cast::<bool>() = true;
            *pin.add(PIN_TID_MIN).cast::<u64>() = tid;
            *pin.add(PIN_TID_MAX).cast::<u64>() = tid;
            *gb.add(GB_REF).cast::<u32>() = 1;
            *gb.add(GB_CX).cast::<*mut c_void>() = cx;
            pin_slot_attach(pin, gb.add(GB_PIN_SLOT).cast(), gb.add(GB_PIN).cast());
            stor_mcxt_reg_cb(
                cx,
                sift_r3_gbuf_gone_cb as *mut c_void,
                gb.cast(),
                ptr::null_mut(),
            )?;
            *gb.add(GB_GID).cast::<u32>() = 0;
            *gb.add(GB_NROWS).cast::<u16>() = 1;
            *gb.add(GB_NCOLS).cast::<u16>() = ncols;
        }
        Ok((gb.cast(), old))
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some((gb, old)) = v {
        unsafe {
            *gb_out = gb;
            *old_cx_out = old;
        }
    }
    st
}

pub unsafe fn sift_r3_gb_count_dv_full_load() {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 6;
    r.i32s[2] = 0;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_gb_count_dv_v2_neg_hit() {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 6;
    r.i32s[1] = 6;
    r.i32s[2] = 1;
    unsafe { st_fast(2, &mut r) };
}

pub unsafe fn sift_r3_gb_patch_try(
    patch: unsafe extern "C" fn(*mut c_void, c_int),
    gb: *mut c_void,
    phys: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 1;
    r.i32s[1] = phys;
    r.p[0] = patch as *mut c_void;
    r.p[1] = gb;
    unsafe { st_op(6, &mut r, err) }
}

pub unsafe fn sift_r3_gb_lru_hold(hold: *mut c_void) {
    let mut r = SiftF2StorReq::default();
    r.i32s[0] = 8;
    r.i32s[1] = 13;
    r.p[0] = hold;
    unsafe { st_fast(2, &mut r) };
}

/* ---- Direct C-ABI granule buffer loaders (replaces r3_gbuf_make + sift_f2_gbuf_load*) ---- */

#[allow(clippy::too_many_arguments)]
unsafe fn gbuf_make_inner(
    rel: *mut c_void,
    store: *mut c_void,
    pin_ptr: *mut c_void,
    g: u32,
    parent: *mut c_void,
    lazy: bool,
    want: *const bool,
    load_chunks: bool,
) -> Result<*mut c_void, SiftError> {
    let name = if lazy {
        c"sift cache f2 granule".as_ptr()
    } else {
        c"sift f2 granule".as_ptr()
    };
    let cx = unsafe { stor_mcxt_create(parent, name, 1)? };
    let old = unsafe { sift_r3_mcxt_current() };
    unsafe { sift_r3_mcxt_switch(cx) };
    let res = (|| -> Result<*mut c_void, SiftError> {
        let gb = unsafe { stor_mcxt_alloc_zero(cx, GBUF_SZ)? }.cast::<u8>();
        let pin = pin_ptr.cast::<u8>();
        let glob = unsafe { stor_globals() };
        unsafe {
            *gb.add(GB_REF).cast::<u32>() = 1;
            *gb.add(GB_CX).cast::<*mut c_void>() = cx;
            *gb.add(GB_STORE).cast::<*mut c_void>() = if lazy { ptr::null_mut() } else { store };
            pin_slot_attach(pin, gb.add(GB_PIN_SLOT).cast(), gb.add(GB_PIN).cast());
            *pin.add(PIN_REF).cast::<u32>() += 1;
            *pin.add(PIN_EXT_HOLDS).cast::<i32>() += 1;
            stor_mcxt_reg_cb(
                cx,
                sift_r3_gbuf_gone_cb as *mut c_void,
                gb.cast(),
                ptr::null_mut(),
            )?;
            *gb.add(GB_GID).cast::<u32>() = g;
        }
        let part = unsafe { *pin.add(PIN_PART).cast::<*mut c_void>() };
        let gdir = unsafe { *pin.add(PIN_GDIR).cast::<*const CGranuleDesc>() };
        if lazy {
            let lg = unsafe { stor_mcxt_alloc_zero(cx, size_of::<CLazyGranule>())? }
                .cast::<CLazyGranule>();
            unsafe { *gb.add(GB_LAZY).cast::<*mut CLazyGranule>() = lg };
            host_try(|eb| unsafe {
                sift_r3_lazy_granule_open_desc(rel, part, g, gdir.add(g as usize).cast(), lg, eb)
            })?;
            unsafe {
                let gd: CGranuleDesc = ptr::read((&raw const (*lg).gd).cast());
                *gb.add(GB_GDESC).cast::<CGranuleDesc>() = gd;
                *gb.add(GB_REC).cast::<*mut c_char>() = (*lg).rec;
                host_try(|eb| {
                    sift_rs_granule_open_part(
                        rel,
                        part.cast(),
                        (*lg).rec,
                        gd.data_len,
                        gb.add(GB_GDESC).cast(),
                        gb.add(GB_VIEW).cast(),
                        eb,
                    )
                })?;
            }
        } else {
            unsafe {
                *gb.add(GB_GDESC).cast::<CGranuleDesc>() = *gdir.add(g as usize);
                sift_f2_gbuf_init_sliced(rel, gb.cast(), want, load_chunks);
            }
        }
        let gdesc = unsafe { *gb.add(GB_GDESC).cast::<CGranuleDesc>() };
        let ncols = part_ncols(part);
        let all_frozen = (gdesc.flags & SIFT_GDESC_ALL_FROZEN) != 0;
        let single_xact = (gdesc.flags & SIFT_GDESC_SINGLE_XACT) != 0;
        unsafe {
            *gb.add(GB_NROWS).cast::<u16>() = gdesc.nrows;
            *gb.add(GB_NCOLS).cast::<u16>() = ncols;
            *gb.add(GB_ALL_FROZEN).cast::<bool>() = all_frozen;
            *gb.add(GB_SINGLE_XACT).cast::<bool>() = single_xact;
        }
        if single_xact {
            unsafe {
                *gb.add(GB_SXMIN).cast::<u32>() = gdesc.min_xid as u32;
                *gb.add(GB_SCMIN).cast::<u32>() = gdesc.single_cmin;
            }
        } else if !all_frozen {
            let mut vers = ptr::null_mut();
            host_try(|eb| unsafe {
                sift_r3_part_read_vers(rel, part, gdir.cast(), g, &mut vers, eb)
            })?;
            unsafe { *gb.add(GB_VERS).cast::<*mut c_void>() = vers.cast() };
        }
        let vers_null = unsafe { (*gb.add(GB_VERS).cast::<*mut c_void>()).is_null() };
        unsafe {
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
            if parent == glob.p[0] {
                sift_f2_gbuf_track_xact(gb.cast());
            }
        }
        Ok(gb.cast())
    })();
    unsafe { sift_r3_mcxt_switch(old) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_load_cols(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
    want: *const bool,
) -> *mut c_void {
    unsafe {
        sift_f2_pin_mark_scan(pin);
        let top = stor_globals().p[0];
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(
                gbuf_make_inner(rel, store, pin, g, top, false, want, true),
                eb,
            );
            if let Some(p) = v {
                *out = p;
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_load(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
) -> *mut c_void {
    unsafe { sift_f2_gbuf_load_cols(rel, store, pin, g, ptr::null()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_open_sliced(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
    parent: *mut c_void,
) -> *mut c_void {
    unsafe {
        sift_f2_pin_mark_scan(pin);
        let p = if parent.is_null() {
            stor_globals().p[0]
        } else {
            parent
        };
        pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(
                gbuf_make_inner(rel, store, pin, g, p, false, ptr::null(), false),
                eb,
            );
            if let Some(gb) = v {
                *out = gb;
            }
            st
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_gbuf_load_lazy(
    rel: *mut c_void,
    store: *mut c_void,
    pin: *mut c_void,
    g: u32,
    parent: *mut c_void,
) -> *mut c_void {
    unsafe {
        let gb = pg_rs_call_out(rel, ptr::null_mut(), |out, eb| {
            let (v, st) = res_to_status(
                gbuf_make_inner(rel, store, pin, g, parent, true, ptr::null(), false),
                eb,
            );
            if let Some(p) = v {
                *out = p;
            }
            st
        });
        let lg = *gb.cast::<u8>().add(GB_LAZY).cast::<*mut CLazyGranule>();
        let tid_chunk = SIFT_COL_TID_IDX;
        let mut bytes: u64 = 0;
        crate::r3_f2_pc_ffi::pg_rs_call(rel, |eb| {
            sift_r3_lazy_granule_load(rel, lg, &tid_chunk, 1, &mut bytes, eb)
        });
        let _ = sift_f2_gbuf_tids(gb);
        gb
    }
}
