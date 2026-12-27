use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT};
use sift_abi::col::SIFT_COLOP_SHAPE;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SIFT_ZONE_PROMO};
use sift_host::SiftError;

use crate::f2::storage::abi::base::{CColDef, CColPred, CGranuleDesc};
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::compact::exec_core::pg_try::pg_try;
use crate::f2::storage::l0::zone_verdict::SiftZone;

use super::types::{CSiftGranuleView, PG_FLOAT4OID, PG_FLOAT8OID, PG_NUMERICOID};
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

use sift_abi::pg::BOOLOID as PG_BOOLOID;
const PG_INT8OID: u32 = 20;
const PG_INT2OID: u32 = 21;
use sift_abi::pg::INT4OID as PG_INT4OID;
use sift_abi::pg::TEXTOID as PG_TEXTOID;
use sift_abi::pg::VARCHAROID as PG_VARCHAROID;
const PG_DATEOID: u32 = 1082;
const PG_TIMESTAMPOID: u32 = 1114;
const PG_TIMESTAMPTZOID: u32 = 1184;

use crate::abi::SIFT_BUDGET_WORK_MEM;
pub(super) use crate::f2::consts::{SEC_PREAGG, SIFT_SMETA_OPEN_LAZY_TOPK};
pub(super) const SIFT_PREAGG_PAGE_READ_WORK: f64 = 750.0;
pub(super) const SIFT_PREAGG_STORED_WORK_COST: f64 = 0.000192;

pub use sift_pg_table::types::CSiftPendDelIndex;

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

use crate::f2::manifest::core_f2_dsm_rt::sift_standby_recycled_attach;
pub(crate) use crate::f2::storage::abi::sift_f2st_phase_visit;
use crate::f2::storage::abi::{
    mcxt_register_cb as abi_mcxt_reg_cb, sift_granule_open_part,
    sift_host_pg_mcxt_delete as abi_mcxt_delete, sift_host_pg_mcxt_reset as abi_mcxt_reset,
    sift_part_granule_dir,
};
pub(super) use crate::host::sift_f2_ops_leaf_holds;
pub(super) use crate::host::sift_horizon_vacuum_read_begin;
pub(super) use crate::host::sift_pg_map_granule_rows;
use crate::host::{
    sift_cache_adopt, sift_cache_adopt_in, sift_cache_commit, sift_cache_resync_context,
    sift_cache_room,
};
use crate::host::{sift_part_appends, sift_part_cd_appends};

#[inline]
unsafe fn sift_host_pg_mcxt_delete(
    cx: *mut sift_abi::HostMemCtx,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe { abi_mcxt_delete(cx, err) }
}

#[inline]
unsafe fn sift_host_pg_mcxt_reset(
    cx: *mut sift_abi::HostMemCtx,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe { abi_mcxt_reset(cx, err) }
}

#[inline]
unsafe fn mcxt_register_reset_cb(cx: *mut sift_abi::HostMemCtx, cb: *mut c_void) {
    unsafe { abi_mcxt_reg_cb(cx, cb.cast()) }
}

unsafe extern "C" {
    pub(super) static sift_agg_exact_float: bool;
    pub(super) static sift_f2_scope_ops: u8;

}
pub(super) use crate::pg::externs::UnregisterSnapshot;

use crate::pg::externs::GetCurrentSubTransactionId;

#[inline]
unsafe fn sift_part_read_granule_into(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    d: *const CGranuleDesc,
    rec: *mut c_char,
) {
    unsafe {
        crate::host::sift_part_read_granule_into(rel.cast(), part.cast(), g, want, d.cast(), rec)
    };
}

#[inline]
unsafe fn sift_exc_reader_open(v: *const CSiftGranuleView, col: c_int, er: *mut c_void) {
    unsafe { crate::host::sift_exc_reader_open(v, col, er.cast()) };
}

#[inline]
pub(super) unsafe fn sift_col_plan_memo(plan: *mut u64) -> *mut c_void {
    unsafe { crate::host::sift_col_plan_memo(plan) }
}
use crate::f2::storage::compact::exec_core::f2cv_op::sift_f2c_mem_cx_allocated;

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
pub fn f64_order_i64(mut d: f64) -> i64 {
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
pub unsafe fn zone_ordered_range(z: *const SiftZone, lo: *mut i64, hi: *mut i64) -> bool {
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
pub(crate) unsafe fn pdel_has(mut px: *const sift_abi::HostPendingIndex, tid: u64) -> bool {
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
pub unsafe fn pdel_may_hit(px: *const sift_abi::HostPendingIndex, ix: *const u8) -> bool {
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

unsafe extern "C" fn store_xact_end_cb_rs(event: c_int, _arg: *mut c_void) {
    // XACT_EVENT_{COMMIT=0, PARALLEL_COMMIT=1, ABORT=2, PARALLEL_ABORT=3, PREPARE=4}
    if matches!(event, 0..=4) {
        super::sift_rs_store_xact_end();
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
        super::sift_rs_store_subxact_end(event == 1, my_subid, parent_subid);
    }
}

pub(super) fn adopt_in_xact(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let top = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(1, ptr::null_mut());
            sift_cache_adopt_in(cx, top);
        })
    }
}

pub(super) fn delete_cache(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    unsafe { pg_try(move || crate::host::sift_cache_delete_context(cx)) }
}

pub(super) fn adopt_cache(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_cache_adopt(cx)) }
}

pub(super) fn cache_room(bytes: usize) -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_cache_room(bytes)) }
}

pub(super) fn commit_cache() -> Result<bool, SiftError> {
    unsafe { pg_try(move || sift_cache_commit()) }
}

pub(super) fn resync_cache(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    unsafe { pg_try(move || sift_cache_resync_context(cx)) }
}

pub(super) fn cache_bytes(cx: *mut c_void) -> usize {
    unsafe { sift_f2c_mem_cx_allocated(cx.cast(), true) }
}

pub(super) fn attach_recycled() -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            sift_standby_recycled_attach();
        })
    }
}

pub(super) fn touch_xact() -> Result<u32, SiftError> {
    unsafe {
        pg_try(move || {
            crate::host::sift_xact_touch();
            GetCurrentSubTransactionId()
        })
    }
}

pub(super) fn register_xact() -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let _ = crate::host::sift_xact_callback(Some(store_xact_end_cb_rs), ptr::null_mut());
            crate::host::sift_subxact_callback(Some(store_subxact_end_cb_rs), ptr::null_mut());
        })
    }
}

pub(super) fn register_cache() -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            super::types::sift_store_register();
        })
    }
}

pub(super) fn invalidate(oid: u32) -> Result<(), SiftError> {
    unsafe { pg_try(move || super::types::sift_store_invalidate(oid)) }
}

pub(super) fn register_reset(
    cx: *mut sift_abi::HostMemCtx,
    cb: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            mcxt_register_reset_cb(cx, cb);
        })
    }
}

pub(super) fn row_key(
    store: *mut sift_pg_table::types::CSiftF2Store,
    cells: *mut c_void,
    item: *mut c_void,
    key: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let tid = &*item.cast::<CItemPointer>();
            let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
            let tid64 = (blk << 16) | u64::from(tid.ip_posid);
            let st = &*store;
            crate::f2::storage::l0::rowbuf::api::sift_row_key(
                (&raw const st.spec).cast(),
                cells.cast(),
                tid64,
                key.cast(),
            );
        })
    }
}

pub(super) fn has_top_key(def: *mut c_void) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || {
            let mut k = ptr::null();
            let mut kl: c_int = 0;
            let has_key: bool =
                crate::f2::storage::root::rel::rel::sift_f2_def_top_key(def, &mut k, &mut kl);
            has_key
        })
    }
}

pub(super) fn stage_pending(rel: *mut sift_abi::HostRel) -> Result<bool, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending(rel))
    }
}

pub(super) fn flush_stage(rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::ops::stage_api::sift_stage_flush(rel);
        })
    }
}

pub(super) fn cached_plan(
    rel: *mut sift_abi::HostRel,
    flushed: bool,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            if flushed {
                crate::f2::storage::root::cache::sift_plan_cache_get(
                    rel,
                    crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()),
                )
            } else {
                crate::f2::storage::root::cache::sift_plan_cache_get_plan(rel)
            }
            .cast_mut()
            .cast()
        })
    }
}

pub(super) fn hydrate_plan(
    rel: *mut sift_abi::HostRel,
    plan: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let mut view: *const c_void = plan;
            crate::f2::manifest::mf_rt_tail::sift_plan_ensure_hydrated(
                rel,
                &mut view,
                context_or_current(cx),
            );
            let hydrated: *mut c_void = view.cast_mut();
            hydrated
        })
    }
}

pub(super) fn part_appends(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
) -> Result<(u64, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut loc = sift_abi::ffi::CRelFileLocator::default();
            super::types::sift_store_locator(rel, (&raw mut loc).cast());
            let appends: u64 = sift_part_appends(&loc, part_id as u32);
            let delta: u64 = if super::types::sift_store_recovery() {
                0
            } else {
                sift_part_cd_appends(&loc, part_id as u32)
            };
            (appends, delta)
        })
    }
}
pub(super) fn context_or_current(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx {
    if cx.is_null() {
        unsafe { crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) }
    } else {
        cx
    }
}

pub(super) fn read_section(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    section: c_int,
) -> Result<(*mut c_void, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let mut len: u64 = 0;
            let data: *mut c_void = crate::f2::storage::part::base::api::sift_part_read_section(
                rel,
                part,
                section as u16,
                &mut len,
            );
            (data, len)
        })
    }
}

pub(super) fn granule_dir(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || sift_part_granule_dir(rel, part).cast()) }
}

pub(super) fn open_reader(
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    want: *mut c_void,
    desc: *mut c_void,
    rec: *mut c_void,
    reader: *mut c_void,
    granule: u64,
    col: u64,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            let gd = desc.cast::<CGranuleDesc>();
            sift_part_read_granule_into(rel, part, granule as u32, want.cast(), gd, rec.cast());
            let v = sift_granule_open_part(rel, part, rec.cast(), (*gd).data_len, gd);
            sift_exc_reader_open(&v, col as c_int, reader);
        })
    }
}

pub(super) fn release_pin(pin: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release(pin);
        })
    }
}

pub(super) fn pin_exc(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
) -> Result<(*mut c_void, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            let exc: *mut c_void =
                crate::f2::storage::root::trampolines::sift_f2_pin_exc(rel, pin, &mut count)
                    .cast_mut()
                    .cast();
            (exc, count)
        })
    }
}

pub(super) fn pin_zones(
    rel: *mut sift_abi::HostRel,
    pin: *mut c_void,
    col: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::trampolines::sift_f2_pin_zones(rel, pin, col).cast_mut()
        })
    }
}

pub(super) fn build_map(
    store: *mut sift_pg_table::types::CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            let st = &*store;
            let ops = &*st.host.cast::<CSiftF2HostOpsFull>();
            let map: *mut c_void = match ops.build_col_map {
                Some(f) => f(
                    store.cast(),
                    rel.cast(),
                    part.cast(),
                    context_or_current(cx).cast(),
                ),
                None => ptr::null_mut(),
            };
            map
        })
    }
}

pub(super) fn read_slab(
    rel: *mut sift_abi::HostRel,
    spec: *mut sift_pg_base::abi::CSiftPartSpec,
    want: *mut c_void,
    part_id: u64,
    head: u64,
) -> Result<(*mut c_void, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let rb = crate::f2::storage::l0::rowbuf::api::sift_rowbuf_new(spec.cast());
            crate::f2::storage::l0::ops::slab::sift_l0_slab_read_cols(
                rel,
                part_id,
                head as u32,
                rb.cast(),
                spec,
                super::types::sift_store_snapshot(),
                want.cast(),
            );
            let buffer: *mut c_void = rb.cast();
            let budget: u64 = crate::host::sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1) as u64;
            (buffer, budget)
        })
    }
}

pub(super) fn free_rows(rows: *mut c_void, bytes: u64) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::rowbuf::buf_granule::sift_rowbuf_free(rows.cast());
            crate::host::sift_mem_release_os(bytes as usize);
        })
    }
}

pub(super) fn close_reader(reader: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::granule::core::sift_exc_reader_close(reader.cast());
        })
    }
}

pub(super) fn indexes(rel: *mut sift_abi::HostRel) -> Result<(*mut c_void, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            let oids: *mut c_void = super::types::sift_store_indexes(rel, &mut count).cast();
            (oids, count)
        })
    }
}

pub(super) fn build(rel: *mut sift_abi::HostRel) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_build(rel)) }
}

pub(super) fn pack(
    cx: *mut c_void,
    cell: *mut c_void,
    kind: c_int,
    scale: u8,
    len: i16,
    value: u64,
    spill: bool,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || super::types::sift_store_pack(kind, scale, len, value, cx, spill, cell))
    }
}

pub(super) fn pack_info(
    rel: *mut sift_abi::HostRel,
    attr: *mut c_void,
    pos: c_int,
    info: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { pg_try(move || super::types::sift_store_attr_pack(rel, attr, pos, info)) }
}

pub(super) fn shred(
    store: *mut sift_pg_table::types::CSiftF2Store,
    cx: *mut c_void,
    values: *mut c_void,
    nulls: *mut c_void,
    cells: *mut c_void,
    elem: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || super::types::sift_store_shred(store.cast(), cx, values, nulls, cells, elem))
    }
}

pub(super) fn schema(rel: *mut sift_abi::HostRel) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_schema(rel)) }
}

pub(super) fn att_bloom(
    rel: *mut sift_abi::HostRel,
    entry: *mut c_void,
    tail: *mut c_void,
    part: *mut sift_pg_col::host::types::CSiftPart,
    version: u64,
    bloom: u64,
) -> Result<u64, SiftError> {
    unsafe {
        pg_try(move || super::types::sift_store_att_bloom(rel, entry, tail, part, version, bloom))
    }
}

pub(super) fn delete_context(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let st = unsafe { sift_host_pg_mcxt_delete(cx, &mut eb) };
    if st != sift_abi::SiftStatus::Ok {
        return Err(crate::f2::storage::common::err_from_buf(st, &eb));
    }
    Ok(())
}

pub(super) fn reset_context(cx: *mut sift_abi::HostMemCtx) -> Result<(), SiftError> {
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let st = unsafe { sift_host_pg_mcxt_reset(cx, &mut eb) };
    if st != sift_abi::SiftStatus::Ok {
        return Err(crate::f2::storage::common::err_from_buf(st, &eb));
    }
    Ok(())
}
