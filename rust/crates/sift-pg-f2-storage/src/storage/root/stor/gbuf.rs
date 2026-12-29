use crate::f2::storage::abi::base::{CGranuleDesc, CPartDesc, CRelFileLocator};
use crate::f2::storage::abi::consts::{
    SIFT_COL_TID_IDX, SIFT_GDESC_ALL_FROZEN, SIFT_GDESC_SINGLE_XACT,
};
use crate::f2::storage::abi::granule::{CGranuleView, CStrCell};
use crate::f2::storage::abi::granule_gp::{sift_r3_mcxt_current, sift_r3_mcxt_switch};
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPart};
use crate::f2::storage::build::du::WriteDeletes;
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
    ColumnProjection, PartitionTier, StorageMetadata, StoreLayout, pg_rs_call_result, stor_globals,
    stor_mcxt_alloc_zero, stor_mcxt_create, stor_mcxt_reg_cb, stor_rel_info, stor_store_info,
};
use crate::host::{
    DListHead, DListNode, sift_cache_delete_context, sift_cache_tick, sift_mem_release_os,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::format::SIFT_PART_EXT_SLAB;
use sift_abi::handles::{SiftF2GranuleBuf, SiftF2PartPin};
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;

const SIFT_CACHE_CLS_PIN: c_int = 1;

#[repr(C)]
pub(crate) struct CGbufPinSlot {
    pub pin: *mut u8,
    pub slot: *mut *mut u8,
    pub node: DListNode,
}

#[repr(C)]
struct GbufFull {
    _pad0: u64,
    refcnt: u32,
    _pad1: u32,
    cx: *mut HostMemCtx,
    store: *mut c_void,
    pin: *mut CSiftF2PartPin,
    pin_slot: CGbufPinSlot,
    gid: u32,
    nrows: u16,
    ncols: u16,
    rec: *mut c_char,
    _pad2: [u8; 24],
    view: CGranuleView,
    gdesc: CGranuleDesc,
    _tids: *mut u64,
    vers: *mut c_void,
    sxmin: u32,
    scmin: u32,
    single_xact: bool,
    all_frozen: bool,
    _pad3: [u8; 6],
    col_dec: *mut bool,
    col_i: *mut *mut i64,
    col_f: *mut *mut f64,
    col_s: *mut *mut CStrCell,
    col_tag: *mut *mut u8,
    col_isnull: *mut *mut bool,
    _patch: [*mut c_void; 2],
    lazy: *mut CLazyGranule,
    _pad4: [u8; 56],
    subid: u32,
    on_xact: bool,
    _pad5: [u8; 3],
    ext_holds: i32,
    _pad6: u32,
}

const _: () = {
    assert!(size_of::<CSiftF2PartPin>() == 720);
    assert!(offset_of!(CSiftPart, pin) == 104);
    assert!(size_of::<GbufFull>() == 416);
    assert!(offset_of!(GbufFull, refcnt) == 8);
    assert!(offset_of!(GbufFull, cx) == 16);
    assert!(offset_of!(GbufFull, store) == 24);
    assert!(offset_of!(GbufFull, pin) == 32);
    assert!(offset_of!(GbufFull, pin_slot) == 40);
    assert!(offset_of!(GbufFull, gid) == 72);
    assert!(offset_of!(GbufFull, nrows) == 76);
    assert!(offset_of!(GbufFull, ncols) == 78);
    assert!(offset_of!(GbufFull, rec) == 80);
    assert!(offset_of!(GbufFull, view) == 112);
    assert!(offset_of!(GbufFull, gdesc) == 176);
    assert!(offset_of!(GbufFull, vers) == 248);
    assert!(offset_of!(GbufFull, sxmin) == 256);
    assert!(offset_of!(GbufFull, scmin) == 260);
    assert!(offset_of!(GbufFull, single_xact) == 264);
    assert!(offset_of!(GbufFull, all_frozen) == 265);
    assert!(offset_of!(GbufFull, col_dec) == 272);
    assert!(offset_of!(GbufFull, col_isnull) == 312);
    assert!(offset_of!(GbufFull, lazy) == 336);
    assert!(offset_of!(GbufFull, subid) == 400);
    assert!(offset_of!(GbufFull, on_xact) == 404);
    assert!(offset_of!(GbufFull, ext_holds) == 408);
};

sift_pg_base::pg_backend_local! {
    static XACT_GBUFS: RefCell<Vec<*mut GbufFull>> = const { RefCell::new(Vec::new()) };
    static XACT_PINS: RefCell<Vec<*mut CSiftF2PartPin>> = const { RefCell::new(Vec::new()) };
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
        sift_pg_base::guard::write_opt(slot, pin);
        (*s).pin = pin;
        (*s).slot = slot;
        if pin.is_null() {
            return;
        }
        let p = pin.cast::<CSiftF2PartPin>();
        dlist_push_tail_h(
            ptr::addr_of_mut!((*p).holds).cast(),
            ptr::addr_of_mut!((*s).node),
        );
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
pub unsafe extern "C" fn sift_r3_pin_hold_gone_cb(pin: *mut SiftF2PartPin) {
    unsafe {
        (*pin.cast::<CSiftF2PartPin>()).ext_holds -= 1;
        sift_f2_pin_release(pin.cast());
    }
}
pub unsafe extern "C" fn sift_r3_gbuf_hold_gone_cb(gb: *mut c_void) {
    unsafe {
        (*gb.cast::<GbufFull>()).ext_holds -= 1;
        sift_f2_gbuf_unref(gb);
    }
}
pub unsafe extern "C" fn sift_f2_pin_hold(pin: *mut SiftF2PartPin) -> *mut SiftF2PartPin {
    unsafe {
        resowner_op(pin.cast(), false, 2);
        (*pin.cast::<CSiftF2PartPin>()).ext_holds += 1;
        resowner_op(pin.cast(), false, 0);
    }
    pin
}
pub unsafe fn sift_f2_pin_hold_ref(pin: *mut SiftF2PartPin) -> *mut c_void {
    unsafe {
        resowner_op(pin.cast(), false, 2);
        (*pin.cast::<CSiftF2PartPin>()).refcnt += 1;
        sift_f2_pin_hold(pin).cast()
    }
}
pub unsafe fn sift_f2_pin_disown(pin: *mut c_void) {
    unsafe {
        (*pin.cast::<CSiftF2PartPin>()).ext_holds -= 1;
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
        (*gb.cast::<GbufFull>()).ext_holds += 1;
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
        (*gb.cast::<GbufFull>()).ext_holds -= 1;
        resowner_op(gb.cast(), true, 1);
        sift_f2_gbuf_unref(gb.cast());
    }
}
pub unsafe extern "C" fn sift_r3_gbuf_on_xact_end() {
    unsafe {
        XACT_GBUFS.with(|v| {
            for gb in v.borrow_mut().drain(..) {
                (*gb).on_xact = false;
            }
        });
        XACT_PINS.with(|v| {
            for pin in v.borrow_mut().drain(..) {
                (*pin).on_xact_list = false;
            }
        });
    }
}
unsafe fn subxact_drain<T>(
    list: &mut Vec<*mut T>,
    is_commit: bool,
    my_sub: u32,
    par_sub: u32,
    mut fields: impl FnMut(&mut T) -> (&mut u32, i32, &mut bool),
) -> Vec<*mut T> {
    let mut dropped = Vec::new();
    list.retain(|&p| {
        let (sub, ext, on) = fields(unsafe { &mut *p });
        if *sub < my_sub {
            return true;
        }
        if is_commit {
            *sub = par_sub;
            return true;
        }
        if ext != 0 {
            return true;
        }
        *on = false;
        dropped.push(p);
        false
    });
    dropped
}
pub unsafe extern "C" fn sift_r3_gbuf_on_subxact(is_commit: bool, my_sub: u32, par_sub: u32) {
    unsafe {
        let to_drop_gb: Vec<(*mut HostMemCtx, usize)> = XACT_GBUFS.with(|v| {
            subxact_drain(&mut v.borrow_mut(), is_commit, my_sub, par_sub, |g| {
                (&mut g.subid, g.ext_holds, &mut g.on_xact)
            })
            .into_iter()
            .map(|gb| ((*gb).cx, sift_f2_gbuf_bytes(gb.cast())))
            .collect()
        });
        for (cx, bytes) in to_drop_gb {
            sift_cache_delete_context(cx);
            sift_mem_release_os(bytes);
        }
        let to_drop_pin: Vec<*mut HostMemCtx> = XACT_PINS.with(|v| {
            subxact_drain(&mut v.borrow_mut(), is_commit, my_sub, par_sub, |p| {
                (&mut p.subid, p.ext_holds, &mut p.on_xact_list)
            })
            .into_iter()
            .map(|pin| (*pin).cx)
            .collect()
        });
        for cx in to_drop_pin {
            sift_cache_delete_context(cx);
        }
    }
}
fn ensure_xact_hooks() {
    let mut r = StorageMetadata {
        kind: 10,
        result_code: 3,
        ..Default::default()
    };
    unsafe { r.inspect() };
}
pub unsafe fn sift_f2_gbuf_track_xact(gb: *mut c_void) {
    unsafe {
        ensure_xact_hooks();
        let p = gb.cast::<GbufFull>();
        (*p).subid = stor_globals().block;
        if !(*p).on_xact {
            (*p).on_xact = true;
            XACT_GBUFS.with(|v| v.borrow_mut().push(p));
        }
    }
}
pub unsafe fn sift_f2_gbuf_untrack_xact(gb: *mut c_void) {
    unsafe {
        let p = gb.cast::<GbufFull>();
        if (*p).on_xact {
            (*p).on_xact = false;
            XACT_GBUFS.with(|v| v.borrow_mut().retain(|&x| x != p));
        }
    }
}
pub unsafe fn sift_f2_pin_track_xact(pin: *mut c_void) {
    unsafe {
        ensure_xact_hooks();
        let p = pin.cast::<CSiftF2PartPin>();
        (*p).subid = stor_globals().block;
        if !(*p).on_xact_list {
            (*p).on_xact_list = true;
            XACT_PINS.with(|v| v.borrow_mut().push(p));
        }
    }
}
pub unsafe fn sift_f2_pin_untrack_xact(pin: *mut c_void) {
    unsafe {
        let p = pin.cast::<CSiftF2PartPin>();
        if (*p).on_xact_list {
            (*p).on_xact_list = false;
            XACT_PINS.with(|v| v.borrow_mut().retain(|&x| x != p));
        }
    }
}
pub(crate) unsafe fn sift_r3_pin_gone_cb(arg: *mut c_void) {
    let pin = arg.cast::<CSiftF2PartPin>();
    unsafe {
        sift_f2_pin_untrack_xact(arg);
        let head = ptr::addr_of_mut!((*ptr::addr_of_mut!((*pin).holds).cast::<DListHead>()).head);
        let mut cur = (*head).next;
        while !cur.is_null() && cur != head {
            let next = (*cur).next;
            let slot = cur
                .byte_sub(offset_of!(CGbufPinSlot, node))
                .cast::<CGbufPinSlot>();
            pin_slot_detach(slot);
            cur = next;
        }
    }
}
pub(crate) unsafe fn sift_r3_gbuf_gone_cb(arg: *mut c_void) {
    let gb = arg.cast::<GbufFull>();
    unsafe {
        sift_f2_gbuf_untrack_xact(arg);
        let pin = (*gb).pin;
        if !pin.is_null() {
            pin_slot_detach(ptr::addr_of_mut!((*gb).pin_slot));
            (*pin).ext_holds -= 1;
            sift_f2_pin_release(pin.cast());
        }
    }
}
/* ---- Rust-only gbuf_ffi hooks ---- */
pub unsafe fn sift_r3_gb_pin_cache_cx_try(cx_out: *mut *mut HostMemCtx) -> Result<(), SiftError> {
    let mut r = ColumnProjection::default();
    unsafe { r.buffer_result()? };
    unsafe { *cx_out = r.relation.cast() };
    Ok(())
}

pub unsafe fn sift_r3_gb_pin_build_try(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    d: *const CPartDesc,
    part_id: u32,
    pin_out: *mut *mut c_void,
    relid_out: *mut u32,
    relhash_out: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        let old = sift_r3_mcxt_current();
        let cx = stor_mcxt_create(old, c"sift cache f2 part pin".as_ptr(), 2)?;
        sift_r3_mcxt_switch(cx);
        let build = (|| -> Result<*mut CSiftF2PartPin, SiftError> {
            let pin =
                stor_mcxt_alloc_zero(cx, size_of::<CSiftF2PartPin>())?.cast::<CSiftF2PartPin>();
            let _g = stor_globals();
            dlist_init_h(ptr::addr_of_mut!((*pin).holds).cast());
            stor_mcxt_reg_cb(
                cx,
                (sift_r3_pin_gone_cb as *mut u8).cast(),
                pin.cast(),
                ptr::addr_of_mut!((*pin).gone).cast(),
            )?;
            sift_f2d_rel_locator(rel, ptr::addr_of_mut!((*pin).locator));
            (*pin).part_gen = (*d).part_gen;
            (*pin).part_id = part_id;
            (*pin).cx = cx;
            let mut vr = ColumnProjection {
                index: store.cast(),
                predicate: d.cast_mut().cast(),
                oid: part_id,
                ..ColumnProjection::new(9, 0, rel.cast())
            };
            vr.buffer_result()?;
            let part = vr.predicate.cast::<CSiftPart>();
            (*pin).part = part;
            (*part).pin = pin;
            let mut gr = WriteDeletes {
                kind: 12,
                relation: rel.cast(),
                snapshot: part.cast(),
                ..Default::default()
            };
            gr.delete_result()?;
            let gdir = gr.snapshot.cast::<CGranuleDesc>();
            (*pin).gdir = gdir;
            let s0 = stor_store_info(store, 0);
            if s0.ordinal != 0 {
                let mut cmr = PartitionTier {
                    partition: store.cast(),
                    data: part.cast(),
                    target: cx.cast(),
                    ..PartitionTier::new(3, 0, rel.cast())
                };
                cmr.partition_result()?;
                (*pin).col_map = core::ptr::with_exposed_provenance_mut(cmr.value as usize);
            }
            let ng = part_ngranules(part.cast());
            let mut tmin = u64::MAX;
            let mut tmax = 0u64;
            for gd in sift_pg_base::guard::opt_slice(gdir, ng as usize) {
                tmin = tmin.min(gd.tid_min);
                tmax = tmax.max(gd.tid_max);
            }
            (*pin).tid_min = tmin;
            (*pin).tid_max = tmax;
            (*pin).desc = *d;
            (*pin).dv_blk = INVALID_BLOCK_NUMBER;
            Ok(pin)
        })();
        sift_r3_mcxt_switch(old);
        let pin = build?;
        let ri = stor_rel_info(rel, ptr::null_mut());
        *pin_out = pin.cast();
        *relid_out = ri.block;
        *relhash_out = ri.part_id;
        Ok(())
    }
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
        let mut loc = CRelFileLocator::default();
        let ri = stor_rel_info(rel, (&raw mut loc).cast());
        *spc_out = loc.spc_oid;
        *db_out = loc.db_oid;
        *relnum_out = loc.rel_number;
        *relid_out = ri.block;
        *shash_out = if store.is_null() {
            0
        } else {
            stor_store_info(store, 0).oid
        };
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
    old_cx_out: &mut *mut HostMemCtx,
) -> Result<(), SiftError> {
    unsafe {
        let top = stor_globals().relation;
        let pin_cx = stor_mcxt_create(top.cast(), c"sift cache f2 part pin".as_ptr(), 2)?;
        let pin =
            stor_mcxt_alloc_zero(pin_cx, size_of::<CSiftF2PartPin>())?.cast::<CSiftF2PartPin>();
        let cx = stor_mcxt_create(top.cast(), c"sift f2 granule".as_ptr(), 0)?;
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(cx);
        let gb = stor_mcxt_alloc_zero(cx, size_of::<GbufFull>())?.cast::<GbufFull>();
        let part_id = e.cast::<u64>().read_unaligned() as u32;
        sift_f2d_rel_locator(rel, ptr::addr_of_mut!((*pin).locator));
        (*pin).part_id = part_id;
        (*pin).refcnt = 1;
        (*pin).ext_holds = 1;
        (*pin).uncached = true;
        (*pin).lru_tick = sift_cache_tick();
        (*pin).cx = pin_cx;
        dlist_init_h(ptr::addr_of_mut!((*pin).holds).cast());
        stor_mcxt_reg_cb(
            pin_cx,
            (sift_r3_pin_gone_cb as *mut u8).cast(),
            pin.cast(),
            ptr::addr_of_mut!((*pin).gone).cast(),
        )?;
        (*pin).desc.header_blk = l0_head;
        (*ptr::addr_of_mut!((*pin).desc)
            .cast::<crate::f2::storage::abi::structs::CSiftPartDesc>())
        .ext_flags = SIFT_PART_EXT_SLAB;
        (*pin).desc.dv_blk = INVALID_BLOCK_NUMBER;
        (*pin).dv_blk = INVALID_BLOCK_NUMBER;
        (*pin).dv_current = true;
        (*pin).tid_min = tid;
        (*pin).tid_max = tid;
        (*gb).refcnt = 1;
        (*gb).cx = cx;
        pin_slot_attach(
            pin.cast(),
            ptr::addr_of_mut!((*gb).pin_slot),
            ptr::addr_of_mut!((*gb).pin).cast(),
        );
        stor_mcxt_reg_cb(
            cx,
            (sift_r3_gbuf_gone_cb as *mut u8).cast(),
            gb.cast(),
            ptr::null_mut(),
        )?;
        (*gb).gid = 0;
        (*gb).nrows = 1;
        (*gb).ncols = ncols;
        *gb_out = gb.cast();
        *old_cx_out = old;
        Ok(())
    }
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
    parent: *mut HostMemCtx,
    lazy: bool,
    want: *const bool,
    load_chunks: bool,
) -> Result<*mut GbufFull, SiftError> {
    unsafe {
        let name = if lazy {
            c"sift cache f2 granule".as_ptr()
        } else {
            c"sift f2 granule".as_ptr()
        };
        let cx = stor_mcxt_create(parent, name, 1)?;
        let old = sift_r3_mcxt_current();
        sift_r3_mcxt_switch(cx);
        let res = (|| -> Result<*mut GbufFull, SiftError> {
            let gb = stor_mcxt_alloc_zero(cx, size_of::<GbufFull>())?.cast::<GbufFull>();
            let pin = pin_ptr.cast::<CSiftF2PartPin>();
            let glob = stor_globals();
            (*gb).refcnt = 1;
            (*gb).cx = cx;
            (*gb).store = if lazy { ptr::null_mut() } else { store.cast() };
            pin_slot_attach(
                pin.cast(),
                ptr::addr_of_mut!((*gb).pin_slot),
                ptr::addr_of_mut!((*gb).pin).cast(),
            );
            (*pin).refcnt += 1;
            (*pin).ext_holds += 1;
            stor_mcxt_reg_cb(
                cx,
                (sift_r3_gbuf_gone_cb as *mut u8).cast(),
                gb.cast(),
                ptr::null_mut(),
            )?;
            (*gb).gid = g;
            let part = (*pin).part;
            let gdir = (*pin).gdir;
            if lazy {
                let lg =
                    stor_mcxt_alloc_zero(cx, size_of::<CLazyGranule>())?.cast::<CLazyGranule>();
                (*gb).lazy = lg;
                sift_r3_lazy_granule_open_desc(rel, part, g, gdir.add(g as usize), lg)?;
                let gd = (*lg).gd;
                (*gb).gdesc = gd;
                (*gb).rec = (*lg).rec;
                sift_rs_granule_open_part(
                    rel,
                    part,
                    (*lg).rec,
                    gd.data_len,
                    ptr::addr_of_mut!((*gb).gdesc),
                    ptr::addr_of_mut!((*gb).view),
                )?;
            } else {
                (*gb).gdesc = *gdir.add(g as usize);
                sift_f2_gbuf_init_sliced(rel, gb.cast(), want, load_chunks);
            }
            let gdesc = (*gb).gdesc;
            let ncols = part_ncols(part);
            let all_frozen = (gdesc.flags & SIFT_GDESC_ALL_FROZEN) != 0;
            let single_xact = (gdesc.flags & SIFT_GDESC_SINGLE_XACT) != 0;
            (*gb).nrows = gdesc.nrows;
            (*gb).ncols = ncols;
            (*gb).single_xact = single_xact;
            if single_xact {
                (*gb).sxmin = gdesc.min_xid as u32;
                (*gb).scmin = gdesc.single_cmin;
            } else if !all_frozen {
                let mut vers = ptr::null_mut();
                sift_r3_part_read_vers(rel, part, gdir, g, &mut vers)?;
                (*gb).vers = vers.cast();
            }
            (*gb).all_frozen = all_frozen || (!single_xact && (*gb).vers.is_null());
            let nc = usize::from(ncols);
            (*gb).col_dec = stor_mcxt_alloc_zero(cx, nc)?.cast();
            (*gb).col_i = stor_mcxt_alloc_zero(cx, nc * size_of::<*mut i64>())?.cast();
            (*gb).col_f = stor_mcxt_alloc_zero(cx, nc * size_of::<*mut f64>())?.cast();
            (*gb).col_s = stor_mcxt_alloc_zero(cx, nc * size_of::<*mut CStrCell>())?.cast();
            (*gb).col_tag = stor_mcxt_alloc_zero(cx, nc * size_of::<*mut u8>())?.cast();
            (*gb).col_isnull = stor_mcxt_alloc_zero(cx, nc * size_of::<*mut bool>())?.cast();
            if parent == glob.relation.cast() {
                sift_f2_gbuf_track_xact(gb.cast());
            }
            Ok(gb)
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
        pg_rs_call_result(rel, ptr::null_mut(), || {
            gbuf_make_inner(rel, store, pin, g, top.cast(), false, want, true).map(|p| p.cast())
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
    parent: *mut HostMemCtx,
) -> *mut SiftF2GranuleBuf {
    unsafe {
        sift_f2_pin_mark_scan(pin.cast());
        let p = if parent.is_null() {
            stor_globals().relation.cast()
        } else {
            parent
        };
        pg_rs_call_result(rel, ptr::null_mut(), || {
            gbuf_make_inner(rel, store, pin.cast(), g, p, false, ptr::null(), false)
                .map(|gb| gb.cast())
        })
    }
}
pub unsafe extern "C" fn sift_f2_gbuf_load_lazy(
    rel: *mut HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    pin: *mut SiftF2PartPin,
    g: u32,
    parent: *mut HostMemCtx,
) -> *mut SiftF2GranuleBuf {
    unsafe {
        let gb = pg_rs_call_result(rel, ptr::null_mut(), || {
            gbuf_make_inner(rel, store, pin.cast(), g, parent, true, ptr::null(), false)
        });
        let tid_chunk = SIFT_COL_TID_IDX;
        let mut bytes: u64 = 0;
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_r3_lazy_granule_load(rel, (*gb).lazy, &tid_chunk, 1, &mut bytes)
        });
        let _ = sift_f2_gbuf_tids(gb.cast());
        gb.cast()
    }
}
