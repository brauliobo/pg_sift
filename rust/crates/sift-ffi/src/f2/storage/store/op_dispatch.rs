//! Rust-side dispatcher for Format 2.0 store ops (6, 8, 13, 14, 20, 21, 22)
//! and pure-Rust inline helpers replacing C wrappers in `f2_store_pg*.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT};
use sift_abi::col::SIFT_COLOP_SHAPE;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SIFT_ZONE_PROMO};
use sift_host::SiftError;

use crate::f2_store::l0::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi::{CColDef, CColPred, CGranuleDesc};
use crate::f2d_storage_ffi::abi_structs::{CSiftF2PartPin, CSiftF2Store};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::pg_try;

use super::types::{
    CSiftGranuleView, CStorePgOp, PG_FLOAT4OID, PG_FLOAT8OID, PG_NUMERICOID, store_op_c,
};
use super::types_scan::{CDlistNode, CSiftF2ColMap};

/// Mirror of `SiftF2PinSlot` (`src/col/f2/gbuf/gbuf.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSiftF2PinSlot {
    pub pin: *mut CSiftF2PartPin,
    pub slot: *mut *mut CSiftF2PartPin,
    pub node: CDlistNode,
}
const _: () = assert!(size_of::<CSiftF2PinSlot>() == 32);

pub(super) unsafe fn pin_slot_attach(
    pin: *mut CSiftF2PartPin,
    s: *mut CSiftF2PinSlot,
    slot: *mut *mut CSiftF2PartPin,
) {
    // SAFETY: mirrors PG `dlist_init` / `dlist_push_tail` on `SiftF2PartPin::holds`.
    unsafe {
        if !slot.is_null() {
            *slot = pin;
        }
        (*s).pin = pin;
        (*s).slot = slot;
        if pin.is_null() {
            return;
        }
        let head = (&raw mut (*pin).holds).cast::<CDlistNode>();
        if (*head).next.is_null() {
            (*head).prev = head;
            (*head).next = head;
        }
        let node = &raw mut (*s).node;
        (*node).next = head;
        (*node).prev = (*head).prev;
        (*(*head).prev).next = node;
        (*head).prev = node;
    }
}

pub(super) unsafe fn pin_slot_detach(s: *mut CSiftF2PinSlot) {
    // SAFETY: mirrors PG `dlist_delete` on `SiftF2PinSlot::node`.
    unsafe {
        if (*s).pin.is_null() {
            return;
        }
        let node = &raw mut (*s).node;
        (*(*node).prev).next = (*node).next;
        (*(*node).next).prev = (*node).prev;
        if !(*s).slot.is_null() {
            *(*s).slot = ptr::null_mut();
        }
        (*s).pin = ptr::null_mut();
        (*s).slot = ptr::null_mut();
    }
}

const PG_BOOLOID: u32 = 16;
const PG_INT8OID: u32 = 20;
const PG_INT2OID: u32 = 21;
const PG_INT4OID: u32 = 23;
const PG_TEXTOID: u32 = 25;
const PG_VARCHAROID: u32 = 1043;
const PG_DATEOID: u32 = 1082;
const PG_TIMESTAMPOID: u32 = 1114;
const PG_TIMESTAMPTZOID: u32 = 1184;

use crate::abi::SIFT_BUDGET_WORK_MEM;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SEC_PREAGG;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_SMETA_OPEN_LAZY_TOPK;
pub(super) const SIFT_PREAGG_PAGE_READ_WORK: f64 = 750.0;
pub(super) const SIFT_PREAGG_STORED_WORK_COST: f64 = 0.000192;

/// Mirror of `SiftPendDelIndex` (`src/col/f2/del/pend.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftPendDelIndex {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub n: u32,
    pub mask: u32,
    pub htab: *const u64,
    pub lookup: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    pub arg: *mut c_void,
    pub parent: *const CSiftPendDelIndex,
}
const _: () = assert!(size_of::<CSiftPendDelIndex>() == 64);

/// Mirror of `SiftF2HostOps` function pointers (`src/col/f2/store/store.h`).
#[repr(C)]
#[derive(Copy, Clone)]
struct CSiftF2HostOpsFull {
    host_kind: c_int,
    am_kind: c_int,
    base_compat_flags: u64,
    hot_tier: bool,
    _pad0: [u8; 7],
    build_col_map: Option<
        unsafe extern "C" fn(*const c_void, *mut c_void, *const c_void, *mut c_void) -> *mut c_void,
    >,
    _rest: [*const c_void; 11],
    key_leaf: Option<unsafe extern "C" fn(*const c_void, c_int, *const c_char, c_int) -> c_int>,
}

use crate::f2::storage::build::scan::op_dispatch::CItemPointer;

use crate::f2_fsm_manifest_ffi::core_f2_dsm_rt::sift_standby_recycled_attach;
pub(crate) use crate::f2_store::abi::sift_f2st_phase_visit;
use crate::f2_store::abi::{
    mcxt_register_cb as abi_mcxt_reg_cb, sift_granule_open_part,
    sift_host_pg_mcxt_delete as abi_mcxt_delete, sift_host_pg_mcxt_reset as abi_mcxt_reset,
    sift_part_granule_dir,
};
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
pub(super) use crate::f2e_f2agg_ffi::leaf_f2e::map_a::sift_pg_map_granule_rows;
use crate::r3_core_ffi::crt::cache_prog::{
    sift_cache_adopt, sift_cache_adopt_in, sift_cache_commit, sift_cache_resync_context,
    sift_cache_room,
};
pub(super) use crate::r3_core_ffi::crt::runtime::sift_horizon_vacuum_read_begin;
use crate::r3_core_ffi::crt::runtime::{sift_part_appends, sift_part_cd_appends};
use crate::r3_core_ffi::crt::runtime_ext::sift_mem_allocset_create;
pub(super) use crate::r3_f2as_ffi::trampolines_ext::sift_f2_ops_leaf_holds;

#[inline]
unsafe fn sift_host_pg_mcxt_delete(
    cx: *mut c_void,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe { abi_mcxt_delete(cx.cast(), err) }
}

#[inline]
unsafe fn sift_host_pg_mcxt_reset(
    cx: *mut c_void,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe { abi_mcxt_reset(cx.cast(), err) }
}

#[inline]
unsafe fn mcxt_register_reset_cb(cx: *mut c_void, cb: *mut c_void) {
    unsafe { abi_mcxt_reg_cb(cx, cb.cast()) }
}

unsafe extern "C" {
    pub(super) static sift_agg_exact_float: bool;
    pub(super) static sift_f2_scope_ops: u8;

}
#[allow(unused_imports)]
pub(super) use crate::pg::externs::UnregisterSnapshot;

#[allow(non_snake_case)]
#[inline]
unsafe fn GetCurrentSubTransactionId() -> u32 {
    unsafe { crate::pg::externs::GetCurrentSubTransactionId() }
}

#[inline]
unsafe fn sift_part_read_granule_into(
    rel: *mut c_void,
    part: *const c_void,
    g: u32,
    want: *const bool,
    d: *const CGranuleDesc,
    rec: *mut c_char,
) {
    unsafe {
        crate::r3_col_ffi::gran_tramps_b::sift_part_read_granule_into(
            rel,
            part,
            g,
            want,
            d.cast(),
            rec,
        )
    };
}

#[inline]
unsafe fn sift_exc_reader_open(v: *const CSiftGranuleView, col: c_int, er: *mut c_void) {
    unsafe { crate::r3_col_ffi::gran_tramps::sift_exc_reader_open(v.cast(), col, er.cast()) };
}

#[inline]
pub(super) unsafe fn sift_col_plan_memo(plan: *mut u64) -> *mut c_void {
    unsafe { crate::r3_col_ffi::am_tramps_c::sift_col_plan_memo(plan) }
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::sift_f2c_mem_cx_allocated;

#[inline]
pub(crate) unsafe fn cmap_direct_col(map: *const CSiftF2ColMap, leaf: c_int) -> c_int {
    if map.is_null() {
        return leaf;
    }
    // SAFETY: caller ensures `map` is valid and `leaf` is in bounds.
    unsafe {
        if *(*map).mode.add(leaf as usize) == 0 {
            c_int::from(*(*map).phys_col.add(leaf as usize))
        } else {
            -1
        }
    }
}

#[inline]
pub(crate) unsafe fn pred_nleaves(defs: *const c_void, p: *const CColPred) -> c_int {
    // SAFETY: caller ensures `defs` and `p` are valid.
    unsafe {
        if (*p).op == SIFT_COLOP_SHAPE as c_int {
            c_int::from((*defs.cast::<CColDef>().add((*p).col as usize)).lanes)
        } else {
            1
        }
    }
}

#[inline]
fn f64_order_i64(mut d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    if d == 0.0 {
        d = 0.0;
    }
    let s = d.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}

#[inline]
pub(crate) unsafe fn zone_ordered_range(z: *const SiftZone, lo: *mut i64, hi: *mut i64) -> bool {
    if z.is_null() {
        return false;
    }
    // SAFETY: caller ensures `z`, `lo`, `hi` are valid.
    unsafe {
        let flags = (*z).flags;
        if (flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO)) != 0 {
            return false;
        }
        if (flags & SIFT_ZONE_FLOAT) != 0 {
            *lo = f64_order_i64(f64::from_bits((*z).min_bits));
            *hi = if (flags & SIFT_ZONE_HAS_NAN) != 0 {
                i64::MAX
            } else {
                f64_order_i64(f64::from_bits((*z).max_bits))
            };
            return true;
        }
        *lo = (*z).min_bits as i64;
        *hi = (*z).max_bits as i64;
        true
    }
}

#[inline]
pub(crate) unsafe fn pdel_has(mut px: *const c_void, tid: u64) -> bool {
    // SAFETY: caller ensures `px` is null or a valid `SiftPendDelIndex` chain.
    unsafe {
        while !px.is_null() {
            let p = &*px.cast::<CSiftPendDelIndex>();
            if let Some(lookup) = p.lookup {
                return lookup(p.arg, tid);
            }
            if !p.htab.is_null() {
                let mut slot = ((tid.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 32) as u32 & p.mask;
                loop {
                    let v = *p.htab.add(slot as usize);
                    if v == 0 {
                        break;
                    }
                    if v == tid {
                        return true;
                    }
                    slot = (slot + 1) & p.mask;
                }
            }
            px = p.parent.cast();
        }
        false
    }
}

#[inline]
pub(crate) unsafe fn pdel_may_hit(px: *const c_void, ix: *const u8) -> bool {
    // SAFETY: caller ensures `px` and `ix` are valid.
    unsafe {
        let p = &*px.cast::<CSiftPendDelIndex>();
        let i = &*ix.cast::<CSiftTidIndexEntry>();
        i.tid_max >= p.tid_min && i.tid_min <= p.tid_max && (i.blk_bloom & p.blk_bloom) != 0
    }
}

#[inline]
pub(super) fn agg_class(typid: u32) -> c_int {
    let c = match typid {
        PG_INT2OID | PG_INT4OID | PG_DATEOID => SAGG_C_I32,
        PG_INT8OID | PG_TIMESTAMPOID | PG_TIMESTAMPTZOID | PG_NUMERICOID => SAGG_C_I64,
        PG_FLOAT4OID | PG_FLOAT8OID => SAGG_C_F64,
        PG_BOOLOID => SAGG_C_BOOL,
        PG_TEXTOID | PG_VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    };
    c as c_int
}

#[inline]
pub(super) fn cur_mcxt() -> Result<*mut c_void, SiftError> {
    Ok(unsafe { crate::f2_store::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) })
}

#[inline]
pub(super) fn rel_oid(rel: *mut c_void) -> Result<u32, SiftError> {
    let mut op = CStorePgOp {
        p0: rel,
        ..Default::default()
    };
    store_op_c(2, &mut op)?;
    Ok(op.u0 as u32)
}

pub(crate) fn dispatch_store_op(op: c_int, a: &mut CStorePgOp) -> Result<(), SiftError> {
    match op {
        6 if matches!(a.n0, 0..=8 | 11) => dispatch_op6(a),
        7 if a.n0 != 4 => dispatch_op7(a),
        8 if a.n0 == 4 || a.n0 == 5 => dispatch_op8(a),
        10 => super::op_spec::dispatch_jpath_shm(a),
        13 => dispatch_op13(a),
        14 => dispatch_op14(a),
        20 => super::op_dispatch_meta::dispatch_op20(a),
        21 => super::op_dispatch_meta::dispatch_op21(a),
        22 => super::op_dispatch_meta::dispatch_op22(a),
        30..=32 => super::op_dispatch_scan::dispatch_scan_op(op, a),
        _ => store_op_c(op, a),
    }
}

fn dispatch_op6(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let ap: *mut CStorePgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match a.n0 {
                0 => {
                    let top = crate::f2_store::col_delta::sift_cd_pg_mcxt_op(1, ptr::null_mut());
                    sift_cache_adopt_in(a.p0, top);
                }
                1 => crate::r3_core_ffi::cachebudget_ops::sift_cache_delete_context(a.p0),
                2 => sift_cache_adopt(a.p0),
                3 => a.b0 = sift_cache_room(a.u0 as usize),
                4 => a.b0 = sift_cache_commit(),
                5 => sift_cache_resync_context(a.p0),
                6 => a.u0 = sift_f2c_mem_cx_allocated(a.p0.cast(), true) as u64,
                7 => sift_standby_recycled_attach(),
                8 => {
                    crate::r3_core_ffi::dispatch::sift_xact_touch();
                    a.u0 = u64::from(GetCurrentSubTransactionId());
                }
                11 => {
                    let _ = crate::r3_core_ffi::dispatch::sift_xact_callback(
                        Some(store_xact_end_cb_rs),
                        ptr::null_mut(),
                    );
                    crate::r3_core_ffi::dispatch::sift_subxact_callback(
                        Some(store_subxact_end_cb_rs),
                        ptr::null_mut(),
                    );
                }
                _ => {}
            }
        })
    }
}

unsafe extern "C" fn store_xact_end_cb_rs(event: c_int, _arg: *mut c_void) {
    // XACT_EVENT_{COMMIT=0, PARALLEL_COMMIT=1, ABORT=2, PARALLEL_ABORT=3, PREPARE=4}
    if matches!(event, 0..=4) {
        unsafe { super::sift_rs_store_xact_end() };
    }
}

unsafe extern "C" fn store_subxact_end_cb_rs(
    event: c_int,
    my_subid: u32,
    parent_subid: u32,
    _arg: *mut c_void,
) {
    // SUBXACT_EVENT_COMMIT_SUB=1, SUBXACT_EVENT_ABORT_SUB=2
    if event == 1 || event == 2 {
        unsafe { super::sift_rs_store_subxact_end(event == 1, my_subid, parent_subid) };
    }
}

fn dispatch_op7(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        0 => {
            let parent = if a.p0.is_null() {
                unsafe { crate::f2_store::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) }
            } else {
                a.p0
            };
            let name = a.p2.cast::<c_char>();
            a.p1 = unsafe { pg_try(move || sift_mem_allocset_create(parent, name))? };
            Ok(())
        }
        1 => {
            let parent = if a.p0.is_null() {
                unsafe { crate::f2_store::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) }
            } else {
                a.p0
            };
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let st = unsafe {
                crate::f2_store::col_delta::sift_host_pg_mcxt_create_small(
                    parent,
                    a.p2.cast(),
                    &mut a.p1,
                    &mut eb,
                )
            };
            if st != sift_abi::SiftStatus::Ok {
                return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
            }
            Ok(())
        }
        2 | 3 => {
            let parent = if a.p0.is_null() {
                unsafe { crate::f2_store::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) }
            } else {
                a.p0
            };
            let p = crate::f2_store::common::pg_alloc_in(parent, a.u0 as usize, a.n0 == 2)?;
            a.p1 = p.cast();
            Ok(())
        }
        5 | 6 => {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let st = unsafe {
                if a.n0 == 5 {
                    sift_host_pg_mcxt_delete(a.p0, &mut eb)
                } else {
                    sift_host_pg_mcxt_reset(a.p0, &mut eb)
                }
            };
            if st != sift_abi::SiftStatus::Ok {
                return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
            }
            Ok(())
        }
        7 => {
            a.p1 = unsafe { crate::f2_store::col_delta::sift_cd_pg_mcxt_op(2, a.p0) };
            Ok(())
        }
        8 => {
            let (cx, cb) = (a.p0, a.p1);
            unsafe { pg_try(move || mcxt_register_reset_cb(cx, cb)) }
        }
        9 => {
            unsafe { crate::c_host::sift_host_free(a.p0) };
            Ok(())
        }
        10 => {
            let mut eb = sift_abi::SiftErrBuf::zeroed();
            let st = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
            if st != sift_abi::SiftStatus::Ok {
                return Err(crate::f2d_storage_ffi::err_from_buf(st, &eb));
            }
            Ok(())
        }
        11 => {
            a.p1 = unsafe { crate::f2_store::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
            Ok(())
        }
        _ => store_op_c(7, a),
    }
}

fn dispatch_op8(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let ap: *mut CStorePgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            if a.n0 == 4 {
                let tid = &*a.p2.cast::<CItemPointer>();
                let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
                let tid64 = (blk << 16) | u64::from(tid.ip_posid);
                let st = &*a.p0.cast::<CSiftF2Store>();
                crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_row_key(
                    (&raw const st.spec).cast(),
                    a.p1.cast(),
                    tid64,
                    a.p3.cast(),
                );
            } else {
                let mut k: *const c_char = ptr::null();
                let mut kl: c_int = 0;
                a.b0 = crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_def_top_key(
                    a.p0.cast(),
                    &mut k,
                    &mut kl,
                );
            }
        })
    }
}

fn dispatch_op13(a: &mut CStorePgOp) -> Result<(), SiftError> {
    match a.n0 {
        5 => {
            let mut loc = sift_abi::ffi::CRelFileLocator::default();
            let mut info = CStorePgOp {
                p0: a.p0,
                p1: (&raw mut loc).cast(),
                ..Default::default()
            };
            store_op_c(2, &mut info)?;
            let pid = a.u1 as u32;
            let in_rec = info.b0;
            let (u0, u2) = unsafe {
                pg_try(move || {
                    let a0 = sift_part_appends(&loc, pid);
                    let a2 = if !in_rec {
                        sift_part_cd_appends(&loc, pid)
                    } else {
                        0
                    };
                    (a0, a2)
                })?
            };
            a.u0 = u0;
            a.u2 = u2;
            Ok(())
        }
        0..=3 => {
            let cx = if (a.n0 == 2 && a.b0) || (a.n0 == 3 && a.p2.is_null()) {
                cur_mcxt()?
            } else {
                a.p2
            };
            let (n0, p0, p1, b0) = (a.n0, a.p0, a.p1, a.b0);
            let (out_b, out_p) = unsafe {
                pg_try(move || match n0 {
                    0 => (
                        crate::r3_f2_gp_ffi::l0_ffi::stage_exports::sift_stage_has_pending(p0),
                        p1,
                    ),
                    1 => {
                        crate::r3_f2_gp_ffi::l0_ffi::stage_api::sift_stage_flush(p0);
                        (b0, p1)
                    }
                    2 => {
                        let pl = if b0 {
                            crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get(p0, cx)
                        } else {
                            crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get_plan(p0)
                        };
                        (b0, pl.cast_mut().cast())
                    }
                    _ => {
                        let mut pl: *const c_void = p1;
                        crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_ensure_hydrated(
                            p0,
                            &mut pl,
                            cx.cast(),
                        );
                        (b0, pl.cast_mut())
                    }
                })?
            };
            a.b0 = out_b;
            a.p1 = out_p;
            Ok(())
        }
        4 => {
            let mut cd = CStorePgOp {
                p0: a.p0,
                ..Default::default()
            };
            store_op_c(48, &mut cd)?;
            a.p1 = cd.p3;
            Ok(())
        }
        _ => store_op_c(13, a),
    }
}

fn dispatch_op14(a: &mut CStorePgOp) -> Result<(), SiftError> {
    let aux_ptr = if a.n0 == 8 && a.p4.is_null() {
        cur_mcxt()?
    } else if a.n0 == 9 {
        let mut info = CStorePgOp::default();
        store_op_c(2, &mut info)?;
        info.p2
    } else {
        a.p4
    };
    let ap: *mut CStorePgOp = a;
    unsafe {
        pg_try(move || {
            let a = &mut *ap;
            match a.n0 {
                0 => {
                    a.p3 = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_open_desc(
                        a.p0,
                        a.p1.cast(),
                        a.u0 as u32,
                    );
                }
                1 => {
                    a.p3 = crate::r3_f2_gp_ffi::f2_part_ffi::api::sift_part_read_section(
                        a.p0,
                        a.p1,
                        a.n1 as u16,
                        &mut a.u0,
                    );
                }
                2 => {
                    a.p3 = sift_part_granule_dir(a.p0, a.p1).cast();
                }
                3 => {
                    let gd = a.p3.cast::<CGranuleDesc>();
                    sift_part_read_granule_into(
                        a.p0,
                        a.p1,
                        a.u0 as u32,
                        a.p2.cast(),
                        gd,
                        a.p4.cast(),
                    );
                    let v = sift_granule_open_part(a.p0, a.p1, a.p4.cast(), (*gd).data_len, gd);
                    sift_exc_reader_open(&v, a.u1 as c_int, a.p5);
                }
                4 => {
                    a.p3 = crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_open(
                        a.p0,
                        a.p1,
                        a.p2.cast(),
                        a.u0 as u32,
                    );
                }
                5 => {
                    crate::r3_f2_gp_ffi::gbuf_ffi::pin_cache::sift_f2_pin_release(a.p0);
                }
                6 => {
                    a.p3 = crate::f2d_storage_ffi::trampolines_api::sift_f2_pin_exc(
                        a.p0, a.p1, &mut a.n1,
                    )
                    .cast_mut()
                    .cast();
                }
                7 => {
                    a.p3 = crate::f2d_storage_ffi::trampolines_api::sift_f2_pin_zones(
                        a.p0, a.p1, a.n1,
                    )
                    .cast_mut();
                }
                8 => {
                    let st = &*a.p0.cast::<CSiftF2Store>();
                    let ops = &*st.host.cast::<CSiftF2HostOpsFull>();
                    a.p3 = match ops.build_col_map {
                        Some(f) => f(a.p0, a.p1, a.p2, aux_ptr),
                        None => ptr::null_mut(),
                    };
                }
                9 => {
                    let rb = crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_new(a.p1.cast());
                    crate::r3_f2_gp_ffi::l0_ffi::slab::sift_l0_slab_read_cols(
                        a.p0,
                        a.u0,
                        a.u1 as u32,
                        rb.cast(),
                        a.p1,
                        aux_ptr,
                        a.p2.cast(),
                    );
                    a.p3 = rb.cast();
                    a.u2 = crate::r3_core_ffi::memtrack::sift_mem_budget_bytes(
                        SIFT_BUDGET_WORK_MEM,
                        1,
                        1,
                    ) as u64;
                }
                10 => {
                    crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_free(a.p0.cast());
                    crate::r3_core_ffi::memtrack::sift_mem_release_os(a.u0 as usize);
                }
                11 => {
                    crate::f2d_storage_ffi::granule_core_ffi::sift_exc_reader_close(a.p0.cast());
                }
                _ => {}
            }
        })
    }
}
