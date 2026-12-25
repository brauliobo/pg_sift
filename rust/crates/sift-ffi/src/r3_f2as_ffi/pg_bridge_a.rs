//! Rust leaf bridge adapters (Part A1: mcxt/bms/list/cache and core rel/store/stage/pin/cdi/granule/slab/scan)
//! backed by `sift_f2as_pg_op` and `sift_f2as_pg_ext_op`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{SiftErrBuf, SiftStatus};

pub use super::pg_bridge_a2::*;
pub use super::pg_bridge_a3::*;
use super::pg_leaf::{CF2Batch, CSiftLazyGranule, CSiftStoreScanOpts};
use super::pg_req::{
    SiftF2AsPgReq, cbs_ext, cbs_main, f2_attr_info, f2_cat_name, f2_cur_mcxt, f2_ext_err, f2_ext1,
    f2_ext2, f2_mcxt_create, f2_mcxt_switch, f2_op_err, f2_op_strat, f2_op1, f2_op2, f2_palloc_in,
    f2_pred_implied, f2_pstrdup, f2_rel_close, f2_rel_fields, f2_rel_open, f2_slot_op, f2_type_oid,
    ptr_off_mut, rd_off, wr_off,
};
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2_storage::store::sift_f2_path_key_leaves;
use crate::f2d_storage_ffi::abi::CGranuleDesc;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc,
    CSiftPartSpec, CSiftPartTailView, CSiftPartitionEntry, CSiftRowBuf,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::r3_core_ffi::xid_cache::sift_xid_cache_init;
use crate::r3_f2_fm_ffi::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap};
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;

unsafe extern "C" {
    static mut sift_active_cache_stats: *mut c_void;
    fn pfree(ptr: *mut c_void);
    fn MemoryContextMemAllocated(cx: *mut HostMemCtx, recurse: bool) -> usize;
    fn MemoryContextGetParent(cx: *mut HostMemCtx) -> *mut HostMemCtx;
    fn sift_cache_adopt_in(child: *mut HostMemCtx, parent: *mut HostMemCtx);
    fn bms_free(b: *mut c_void);
    fn bms_next_member(b: *const c_void, prev: c_int) -> c_int;
    fn bms_equal(a: *const c_void, b: *const c_void) -> bool;
}

/* ---- Shared PG mcxt / bms / list / cache primitives ---- */

pub unsafe fn sift_r3_pg_mcxt_bytes(cx: *mut HostMemCtx) -> usize {
    unsafe { MemoryContextMemAllocated(cx, true) }
}
pub unsafe fn sift_r3_pg_mcxt_alloc_bytes(recursive: bool) -> usize {
    unsafe { MemoryContextMemAllocated(f2_cur_mcxt().cast(), recursive) }
}
pub unsafe fn sift_r3_pg_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { MemoryContextGetParent(cx) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pg_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { f2_mcxt_switch(cx.cast()).cast() }
}
pub unsafe fn sift_r3_pg_mcxt_child_delta(last_child: *mut *mut c_void) -> usize {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 5;
    r.p[0] = last_child.cast();
    let _ = unsafe { f2_op_err(0, &mut r, &mut eb) };
    r.u64s[0] as usize
}
pub unsafe fn sift_r3_pg_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut r = SiftF2AsPgReq::sub(1)
        .i(1, 0)
        .p(0, parent.cast())
        .p(1, name.cast_mut().cast());
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[2].cast()
}
pub unsafe fn sift_f2as_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    let _ = unsafe { super::sift_host_pg_mcxt_delete(cx, err) };
}
pub unsafe fn sift_r3_pg_cache_delete_context(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(6).p(0, cx.cast());
    let _ = unsafe { f2_op_err(0, &mut r, err) };
}
pub unsafe fn sift_r3_pg_cache_adopt_in(child: *mut HostMemCtx, parent: *mut HostMemCtx) {
    unsafe { sift_cache_adopt_in(child, parent) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pg_count_index_scan(rel: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { f2_op1(2, 6, rel, &mut eb) };
}
pub unsafe fn sift_r3_pg_mem_work_half() -> usize {
    (unsafe { cbs_ext().u64s[1] } as usize) / 2
}

#[repr(C)]
struct PgListPrefix {
    _tag: i32,
    length: c_int,
    _max_length: c_int,
    elements: *mut usize,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pg_list_len(list: *const c_void) -> c_int {
    if list.is_null() {
        0
    } else {
        unsafe { (*list.cast::<PgListPrefix>()).length }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pg_list_nth(list: *const c_void, i: c_int) -> *mut c_void {
    unsafe { *(*list.cast::<PgListPrefix>()).elements.add(i as usize) as *mut c_void }
}
pub(crate) unsafe fn list_nth_int_rs(list: *const c_void, i: c_int) -> c_int {
    unsafe {
        *(*list.cast::<PgListPrefix>())
            .elements
            .cast::<c_int>()
            .add((i as usize) * 2)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_pg_list_append_in(
    cx: *mut HostMemCtx,
    list: *mut c_void,
    elem: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(0).p(0, list).p(1, elem).p(3, cx.cast());
    let _ = unsafe { f2_op_err(1, &mut r, err) };
    r.p[0]
}
pub unsafe fn sift_r3_pg_bms_free(b: *mut c_void) {
    unsafe { bms_free(b) };
}
pub unsafe fn sift_r3_pg_bms_next(b: *const c_void, prev: c_int) -> c_int {
    unsafe { bms_next_member(b, prev) }
}
pub unsafe fn sift_r3_pg_bms_equal(a: *const c_void, b: *const c_void) -> bool {
    unsafe { bms_equal(a, b) }
}
pub unsafe fn sift_r3_pg_bms_add(
    cx: *mut HostMemCtx,
    b: *mut c_void,
    member: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(2).i(1, member).p(0, b).p(3, cx.cast());
    let _ = unsafe { f2_op_err(1, &mut r, err) };
    r.p[0]
}
pub unsafe fn sift_r3_pg_bms_copy(
    cx: *mut HostMemCtx,
    src: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(3).p(0, src.cast_mut()).p(3, cx.cast());
    let _ = unsafe { f2_op_err(1, &mut r, err) };
    r.p[0]
}
pub unsafe fn sift_r3_pg_unlock_rel_oid(oid: u32, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(2).u(0, oid);
    let _ = unsafe { f2_op_err(2, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_pfree(ptr_v: *mut c_void) {
    unsafe { pfree(ptr_v) };
}

/* ---- Core rel/store/stage/pin/cdi/granule/slab/scan leaves ---- */

pub unsafe fn sift_f2as_pg_rel_kind(rel: *mut c_void) -> c_char {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::zeroed();
    r.i32s[0] = 3;
    r.p[0] = rel;
    let _ = unsafe { f2_op_err(2, &mut r, &mut eb) };
    r.i32s[1] as c_char
}
pub unsafe fn sift_f2as_pg_f2_rel(rel: *mut c_void, err: *mut SiftErrBuf) -> *const CSiftF2Rel {
    let mut r = SiftF2AsPgReq::sub(0).p(0, rel);
    let _ = unsafe { f2_op_err(3, &mut r, err) };
    r.p[1].cast()
}
pub unsafe fn sift_f2as_pg_col_rel(
    rel: *mut c_void,
    priv_copy: bool,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(1)
        .p(0, rel)
        .b(0, priv_copy)
        .p(2, cx.cast());
    let _ = unsafe { f2_op_err(3, &mut r, err) };
    r.p[1]
}
pub unsafe fn sift_f2as_pg_store_open(rel: *mut c_void, err: *mut SiftErrBuf) -> *mut CSiftF2Store {
    let mut r = SiftF2AsPgReq::sub(2).p(0, rel);
    let _ = unsafe { f2_op_err(3, &mut r, err) };
    r.p[1].cast()
}
pub unsafe fn sift_f2as_pg_xid_cache_init(xc: *mut c_void, snap: *mut c_void) {
    unsafe { sift_xid_cache_init(xc.cast(), snap) };
}
pub unsafe fn sift_f2as_pg_err_raise(
    kind: c_int,
    rel: *mut c_void,
    pgen: u64,
    msg: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(kind).i(1, 1088);
    if kind == 0 {
        r.p[0] = msg.cast_mut().cast();
        r.p[1] = hint.cast_mut().cast();
    } else if kind == 1 {
        r.p[0] = rel;
        r.u64s[0] = pgen;
        r.p[1] = msg.cast_mut().cast();
    } else {
        r.p[0] = msg.cast_mut().cast();
    }
    let _ = unsafe { f2_ext_err(10, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_stage_plan_init(
    rel: *mut c_void,
    snap: *mut c_void,
    cx: *mut HostMemCtx,
    staged_out: *mut *const c_void,
    plan_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0).p(0, rel);
    if unsafe { f2_op_err(4, &mut r, err) } != SiftStatus::Ok {
        return;
    }
    let mut dr = SiftF2AsPgReq::sub(1).p(0, rel).p(2, snap);
    if unsafe { f2_op_err(4, &mut dr, err) } != SiftStatus::Ok {
        return;
    }
    let mut sr = SiftF2AsPgReq::sub(4).p(0, dr.p[1]).i(1, dr.i32s[1]);
    if unsafe { f2_op_err(4, &mut sr, err) } != SiftStatus::Ok {
        return;
    }
    unsafe { *staged_out = sr.p[1] };
    if !plan_out.is_null() {
        let mut pr = SiftF2AsPgReq::sub(5).i(1, 2).p(0, rel).p(2, cx.cast());
        if unsafe { f2_op_err(4, &mut pr, err) } == SiftStatus::Ok {
            unsafe { *plan_out = pr.p[3] };
        }
    }
}
pub unsafe fn sift_f2as_pg_pending_head(
    rel: *mut c_void,
    pid: u64,
    pd: u32,
    snap: *mut c_void,
    staged: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(0)
        .b(0, false)
        .p(0, rel)
        .u64v(0, pid)
        .u(0, pd)
        .p(1, snap)
        .p(2, staged.cast_mut());
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[3]
}
pub unsafe fn sift_f2as_pg_pin_open(
    rel: *mut c_void,
    d: *const CSiftPartDesc,
    pid: u32,
    scan_pin: bool,
    hold: bool,
    err: *mut SiftErrBuf,
) -> *mut CSiftF2PartPin {
    let mut r = SiftF2AsPgReq::sub(4)
        .b(0, scan_pin)
        .b(1, hold)
        .p(0, rel)
        .p(1, d.cast_mut().cast())
        .u(0, pid);
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[3].cast()
}
pub unsafe fn sift_f2as_pg_pin_unhold(pin: *mut CSiftF2PartPin, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(5).p(0, pin.cast());
    let _ = unsafe { f2_op_err(5, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_f2agg_pin_attach(
    pin: *mut CSiftF2PartPin,
    p: *mut c_void,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(6)
        .p(0, pin.cast())
        .p(1, unsafe { ptr_off_mut(p, 32) })
        .p(2, unsafe { ptr_off_mut(p, 24) });
    if unsafe { f2_op_err(5, &mut r, err) } != SiftStatus::Ok {
        return;
    }
    let cb = unsafe { ptr_off_mut(p, 64) }; // F2AggPart.pin_cb
    let cbs = unsafe { cbs_main() };
    unsafe {
        wr_off(cb, 0, cbs[8]); // f2as_pin_slot_cb
        wr_off(cb, 8, p);
        wr_off(cb, 16, ptr::null_mut::<c_void>());
    }
    let mut mr = SiftF2AsPgReq::sub(7).p(0, cx.cast()).p(1, cb);
    let _ = unsafe { f2_op_err(0, &mut mr, err) };
}
pub unsafe fn sift_f2as_pg_pin_aux(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    kind: c_int,
    arg: u32,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(7)
        .i(1, kind)
        .p(0, rel)
        .p(1, pin.cast())
        .u(0, arg);
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[2]
}
pub unsafe fn sift_f2as_pg_pin_exc(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    nexc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(7).i(1, 6).p(0, rel).p(1, pin.cast());
    let st = unsafe { f2_op_err(5, &mut r, err) };
    if st == SiftStatus::Ok && !nexc_out.is_null() {
        unsafe { *nexc_out = r.i32s[2] };
    }
    r.p[2]
}
pub unsafe fn sift_f2as_pg_cdi_snapshot_map(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    mver: u64,
    part: *mut CSiftPart,
    xc: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut CSiftColDeltaPartMap {
    let mut r = SiftF2AsPgReq::sub(0)
        .p(0, rel)
        .p(1, e.cast_mut().cast())
        .p(2, tv.cast_mut().cast())
        .p(3, part.cast())
        .p(4, xc)
        .u64v(0, mver);
    let _ = unsafe { f2_op_err(6, &mut r, err) };
    r.p[5].cast()
}
pub unsafe fn sift_f2as_pg_cdi_changes(
    cd: *mut CSiftColDeltaPartMap,
    g: u32,
) -> *const CSiftColDeltaGranMap {
    unsafe { crate::flip4_table_f2::sift_col_delta_gran_map(cd.cast(), g).cast() }
}
pub unsafe fn sift_f2as_pg_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(1)
        .i(1, n)
        .p(0, gm.cast_mut().cast())
        .p(1, tids.cast());
    let _ = unsafe { f2_op_err(6, &mut r, err) };
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_cdi_patch_granule(
    gm: *const CSiftColDeltaGranMap,
    ncols: c_int,
    parent: *const i16,
    views: *mut CColView,
    tid: *mut u64,
    n: c_int,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(2)
        .i(1, ncols)
        .i(2, n)
        .p(0, gm.cast_mut().cast())
        .p(1, parent.cast_mut().cast())
        .p(2, views.cast())
        .p(3, tid.cast())
        .p(4, cx.cast());
    let _ = unsafe { f2_op_err(6, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_lazy_gran_open(
    rel: *mut c_void,
    part: *const CSiftPart,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut CSiftLazyGranule,
    gv: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0)
        .p(0, rel)
        .p(1, part.cast_mut().cast())
        .p(2, gd.cast_mut().cast())
        .p(3, lg.cast())
        .p(4, gv)
        .u(0, g);
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_lazy_gran_load(
    rel: *mut c_void,
    lg: *mut CSiftLazyGranule,
    chunks: *const c_int,
    nc: c_int,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(1)
        .i(1, nc)
        .p(0, rel)
        .p(1, lg.cast())
        .p(2, chunks.cast_mut().cast());
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_gran_read(
    gv: *const c_void,
    leaf: c_int,
    kind: c_int,
    buf: *mut c_void,
    aux: *mut c_void,
    aux_n: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut r = SiftF2AsPgReq::sub(2)
        .i(1, kind)
        .i(2, leaf)
        .i(3, aux_n)
        .p(0, gv.cast_mut())
        .p(1, buf)
        .p(2, aux);
    let st = unsafe { f2_op_err(7, &mut r, err) };
    if st == SiftStatus::Ok { r.i32s[3] } else { 0 }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_gran_str_codes(
    gv: *const c_void,
    leaf: c_int,
    runs: *const [u32; 2],
    nruns: c_int,
    codes: *mut u32,
    valid_or_null: *mut c_void,
    dict: *mut CSiftGranuleDict,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(3)
        .i(1, leaf)
        .i(2, nruns)
        .p(0, gv.cast_mut())
        .p(1, runs.cast_mut().cast())
        .p(2, codes.cast())
        .p(3, valid_or_null)
        .p(4, dict.cast());
    unsafe { f2_op_err(7, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_gran_exc_payload(
    gv: *const c_void,
    cx: *mut HostMemCtx,
    leaf: c_int,
    at: c_int,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> *const c_char {
    let mut r = SiftF2AsPgReq::sub(4)
        .i(1, leaf)
        .i(2, at)
        .p(0, gv.cast_mut())
        .p(1, cx.cast());
    let st = unsafe { f2_op_err(7, &mut r, err) };
    if st == SiftStatus::Ok {
        if !len.is_null() {
            unsafe { *len = r.u32s[0] };
        }
        r.p[2].cast()
    } else {
        ptr::null()
    }
}
pub unsafe fn sift_f2as_pg_dv_mask64(
    dg: *const c_void,
    snap: *mut c_void,
    dead: *mut u64,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut r = SiftF2AsPgReq::sub(12)
        .p(0, dg.cast_mut())
        .p(1, snap)
        .p(2, dead.cast());
    let st = unsafe { f2_op_err(6, &mut r, err) };
    if st == SiftStatus::Ok { r.i32s[1] } else { 0 }
}
pub unsafe fn sift_f2as_pg_dv_granule(dv: *const c_void, g: u32) -> *const c_void {
    unsafe { sift_dv_granule(dv.cast(), g).cast() }
}
pub unsafe fn sift_f2as_pg_vec_cursor_open(
    gv: *const c_void,
    cx: *mut HostMemCtx,
    leaf: c_int,
    vt: u32,
    cur: *mut c_void,
    key_present: bool,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(6)
        .i(1, leaf)
        .u(0, vt)
        .b(0, key_present)
        .p(0, gv.cast_mut())
        .p(1, cx.cast())
        .p(2, cur);
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_vec_cursor_decode(
    cur: *mut c_void,
    off: u32,
    cnt: u16,
    dst: *mut CSiftVec,
    exc_mask_out: *mut *const u64,
    has_exc_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(7)
        .u(0, off)
        .u(1, u32::from(cnt))
        .p(0, cur)
        .p(1, dst.cast());
    if unsafe { f2_op_err(7, &mut r, err) } == SiftStatus::Ok {
        if !exc_mask_out.is_null() {
            unsafe { *exc_mask_out = r.p[2].cast() };
        }
        if !has_exc_out.is_null() {
            unsafe { *has_exc_out = r.b[0] };
        }
    }
}
pub unsafe fn sift_f2as_pg_vec_cursor_key_present(
    cur: *mut c_void,
    off: u16,
    cnt: u16,
    bits_out: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(8)
        .u(0, u32::from(off))
        .u(1, u32::from(cnt))
        .p(0, cur)
        .p(1, bits_out.cast());
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_vec_cursor_close(cur: *mut c_void, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(9).p(0, cur);
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_array_layout_valid(
    gv: *const c_void,
    gl: c_int,
    lay: *mut CSiftArrayLayout,
    doc_valid: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(5)
        .i(1, gl)
        .p(0, gv.cast_mut())
        .p(1, lay.cast())
        .p(2, doc_valid.cast());
    unsafe { f2_op_err(7, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_l0_slab_read(
    rel: *mut c_void,
    pid: u64,
    e: *const CSiftPartitionEntry,
    mut l0_head: u32,
    rb_io: *mut *mut CSiftRowBuf,
    spec: *const CSiftPartSpec,
    snap: *mut c_void,
    want: *const bool,
    sort_rb: bool,
    err: *mut SiftErrBuf,
) -> bool {
    if unsafe { (*rb_io).is_null() } {
        let mut r = SiftF2AsPgReq::sub(0).p(0, spec.cast_mut().cast());
        if unsafe { f2_op_err(8, &mut r, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *rb_io = r.p[1].cast() };
    }
    if l0_head == u32::MAX && !e.is_null() {
        let mut hr = SiftF2AsPgReq::sub(14).p(0, rel).p(1, e.cast_mut().cast());
        if unsafe { f2_op_err(5, &mut hr, err) } != SiftStatus::Ok {
            return false;
        }
        l0_head = hr.u32s[0];
    }
    let mut ok = false;
    if !want.is_null() {
        let mut rr = SiftF2AsPgReq::sub(18)
            .p(0, rel)
            .u64v(0, pid)
            .u(0, l0_head)
            .p(1, unsafe { (*rb_io).cast() })
            .p(2, spec.cast_mut().cast())
            .p(3, snap)
            .p(4, want.cast_mut().cast());
        if unsafe { f2_op_err(5, &mut rr, err) } != SiftStatus::Ok {
            return false;
        }
        ok = rr.b[0];
    }
    if sort_rb {
        let mut sr = SiftF2AsPgReq::sub(1)
            .p(0, unsafe { (*rb_io).cast() })
            .p(1, spec.cast_mut().cast());
        if unsafe { f2_op_err(8, &mut sr, err) } != SiftStatus::Ok {
            return false;
        }
    }
    ok
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2as_pg_prefetch_cols(
    rel: *mut c_void,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    spans: *const [u32; 2],
    ns: c_int,
    want: *const bool,
    want_tids: bool,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut r = SiftF2AsPgReq::sub(4).i(1, ns).b(0, want_tids).ps(&[
        rel,
        part.cast_mut().cast(),
        dir.cast_mut().cast(),
        spans.cast_mut().cast(),
        want.cast_mut().cast(),
    ]);
    if unsafe { f2_op_err(8, &mut r, err) } == SiftStatus::Ok {
        r.u64s[0]
    } else {
        0
    }
}
pub unsafe fn sift_f2as_pg_call_gran_sink(
    fn_ptr: Option<unsafe extern "C" fn(*mut c_void, *const c_void) -> bool>,
    arg: *mut c_void,
    offer: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    let Some(f) = fn_ptr else { return false };
    let mut r = SiftF2AsPgReq::sub(3)
        .p(0, (f as *const ()).cast_mut().cast())
        .p(1, arg)
        .p(2, offer.cast_mut().cast());
    unsafe { f2_ext_err(10, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_call_void_cb(
    fn_ptr: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let Some(f) = fn_ptr else { return };
    let mut r = SiftF2AsPgReq::sub(4)
        .p(0, (f as *const ()).cast_mut().cast())
        .p(1, arg);
    let _ = unsafe { f2_ext_err(10, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_cache_stats_push(st: *mut c_void) -> *mut c_void {
    unsafe {
        let prev = sift_active_cache_stats;
        sift_active_cache_stats = st;
        prev
    }
}
pub unsafe fn sift_f2as_pg_cache_stats_pop(prev: *mut c_void) {
    unsafe {
        sift_active_cache_stats = prev;
    }
}
pub unsafe fn sift_f2as_pg_par_ref_unpack(
    ref_p: *const c_void,
    e_out: *mut CSiftPartitionEntry,
    tv_out: *mut CSiftPartTailView,
) {
    unsafe {
        let mut e: CSiftPartitionEntry = core::mem::zeroed();
        e.part_id = rd_off(ref_p, 328);
        e.l0_slab_blk = rd_off(ref_p, 384);
        e.pend_del_blk = rd_off(ref_p, 388);
        let flags: u32 = rd_off(ref_p, 396);
        e.flags = flags;
        e.manifest_gen = rd_off(ref_p, 336);
        e.manifest_blk = rd_off(ref_p, 400);
        ptr::copy_nonoverlapping(
            ref_p.cast::<u8>().add(412),
            e.key_lo.as_mut_ptr(),
            e.key_lo.len(),
        );
        *e_out = e;
        let tail_backed = (flags & 256) != 0;
        let has_col_delta = (flags & 32) != 0;
        let mut tv: CSiftPartTailView = core::mem::zeroed();
        tv.tail_blk = if tail_backed {
            e.pend_del_blk
        } else {
            u32::MAX
        };
        tv.l0_head = rd_off(ref_p, 404);
        tv.pd_head = rd_off(ref_p, 408);
        tv.col_delta = rd_off(ref_p, 352);
        tv.tail_backed = tail_backed;
        tv.has_col_delta = has_col_delta;
        *tv_out = tv;
    }
}
pub unsafe fn sift_f2as_pg_store_scan_open(
    o: *const CSiftStoreScanOpts,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(6).p(0, o.cast_mut().cast());
    let _ = unsafe { f2_op_err(9, &mut r, err) };
    r.p[1]
}
pub unsafe fn sift_f2as_pg_store_scan_sink(
    o: *const CSiftStoreScanOpts,
    sink: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(7)
        .p(0, o.cast_mut().cast())
        .p(1, sink.cast_mut())
        .p(2, arg);
    let _ = unsafe { f2_op_err(9, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_store_scan_close(sc: *mut c_void, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(8).p(0, sc);
    let _ = unsafe { f2_op_err(9, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_store_scan_next(
    sc: *mut c_void,
    part_io: *mut *mut c_void,
    run_io: *mut *mut c_void,
    at_io: *mut c_int,
    b_out: *mut CF2Batch,
    err: *mut SiftErrBuf,
) -> bool {
    loop {
        let p = unsafe { *part_io };
        if !p.is_null() {
            let mut r = SiftF2AsPgReq::sub(10).p(0, p).p(1, b_out.cast());
            if unsafe { f2_op_err(9, &mut r, err) } != SiftStatus::Ok {
                return false;
            }
            if r.b[0] {
                return true;
            }
        }
        let run = unsafe { *run_io };
        let at = unsafe { *at_io };
        if at < unsafe { sift_r3_pg_list_len(run) } {
            unsafe {
                *part_io = sift_r3_pg_list_nth(run, at);
                *at_io = at + 1;
            }
            continue;
        }
        unsafe { *part_io = ptr::null_mut() };
        let mut nr = SiftF2AsPgReq::sub(9).p(0, sc).b(0, false);
        if unsafe { f2_op_err(9, &mut nr, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *run_io = nr.p[1] };
        if nr.p[1].is_null() {
            return false;
        }
        unsafe { *at_io = 0 };
    }
}
pub unsafe fn sift_f2as_pg_path_key_leaves(store: *const CSiftF2Store) -> *const bool {
    unsafe { sift_f2_path_key_leaves(store) }
}
