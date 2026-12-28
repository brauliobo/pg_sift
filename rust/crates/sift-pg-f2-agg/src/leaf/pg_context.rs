use crate::common::pfree;
use crate::leaf::pg::{CF2Batch, CSiftLazyGranule, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    SiftF2AsPgReq, cbs_ext, cbs_main, f2_cur_mcxt, f2_mcxt_switch, f2_op_err, f2_op1,
    sift_f2as_corrupt, sift_f2as_filter_action, sift_f2as_invariant, sift_f2as_invoke,
    sift_f2as_raise_error,
};
pub use crate::leaf::scan_planning::*;
pub use crate::leaf::scan_setup::*;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::{CSiftGranuleDict, CSiftVec};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::manifest::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap};
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartSpec,
    CSiftPartTailView, CSiftPartitionEntry, CSiftRowBuf,
};
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
unsafe extern "C" {
    static mut sift_active_cache_stats: *mut c_void;
    pub(crate) fn MemoryContextGetParent(cx: *mut HostMemCtx) -> *mut HostMemCtx;
    fn bms_equal(a: *const sift_abi::PgBitmapset, b: *const sift_abi::PgBitmapset) -> bool;
}
use sift_pg_base::pg::externs::MemoryContextMemAllocated;
pub(crate) use sift_pg_base::pg::externs::bms_free;
/* ---- Shared PG mcxt / bms / list / cache primitives ---- */
pub unsafe fn sift_r3_pg_mcxt_bytes(cx: *mut HostMemCtx) -> usize {
    unsafe { MemoryContextMemAllocated(cx, true) }
}
pub unsafe fn sift_r3_pg_mcxt_alloc_bytes(recursive: bool) -> usize {
    unsafe { MemoryContextMemAllocated(f2_cur_mcxt(), recursive) }
}
pub unsafe fn sift_r3_pg_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { MemoryContextGetParent(cx) }
}
pub(crate) unsafe fn sift_r3_pg_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { f2_mcxt_switch(cx) }
}
pub unsafe fn sift_r3_pg_mcxt_child_delta(last_child: *mut *mut c_void) -> usize {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::default();
    r.i32s[0] = 5;
    r.p[0] = last_child.cast();
    let _ = unsafe { f2_op_err(0, &mut r, &mut eb) };
    r.u64s[0] as usize
}
pub unsafe fn sift_r3_pg_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut r = SiftF2AsPgReq::sub(1)
        .i(1, 0)
        .ptrs((parent, name.cast_mut()));
    let _ = unsafe { f2_op_err(0, &mut r, err) };
    r.p[2].cast()
}
pub unsafe fn sift_f2as_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    let _ = unsafe { crate::common::sift_host_pg_mcxt_delete(cx, err) };
}
pub unsafe fn sift_r3_pg_cache_delete_context(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(6).p(0, cx);
    let _ = unsafe { f2_op_err(0, &mut r, err) };
}
pub unsafe fn sift_r3_pg_cache_adopt_in(child: *mut HostMemCtx, parent: *mut HostMemCtx) {
    unsafe { (crate::host().sift_cache_adopt_in)(child, parent) };
}
pub(crate) unsafe fn sift_r3_pg_count_index_scan(rel: *mut HostRel) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { f2_op1(2, 6, rel.cast(), &mut eb) };
}
pub fn sift_r3_pg_mem_work_half() -> usize {
    (cbs_ext().u64s[1] as usize) / 2
}
#[repr(C)]
struct PgListPrefix {
    _tag: i32,
    length: c_int,
    _max_length: c_int,
    elements: *mut usize,
}
pub unsafe fn sift_r3_pg_list_len(list: *const sift_abi::PgList) -> c_int {
    if list.is_null() {
        0
    } else {
        unsafe { (*list.cast::<PgListPrefix>()).length }
    }
}
pub unsafe fn sift_r3_pg_list_nth(list: *const sift_abi::PgList, i: c_int) -> *mut c_void {
    unsafe { *(*list.cast::<PgListPrefix>()).elements.add(i as usize) as *mut c_void }
}
pub unsafe fn sift_r3_pg_list_append_in(
    cx: *mut HostMemCtx,
    list: *mut sift_abi::PgList,
    elem: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::PgList {
    let mut r = SiftF2AsPgReq::sub(0).ptrs((list, elem)).p(3, cx);
    let _ = unsafe { f2_op_err(1, &mut r, err) };
    r.p[0].cast()
}
pub unsafe fn sift_r3_pg_bms_free(b: *mut sift_abi::PgBitmapset) {
    unsafe { bms_free(b) };
}
pub unsafe fn sift_r3_pg_bms_equal(a: *const c_void, b: *const sift_abi::PgBitmapset) -> bool {
    unsafe { bms_equal(a.cast(), b) }
}
pub unsafe fn sift_r3_pg_bms_add(
    cx: *mut HostMemCtx,
    b: *mut sift_abi::PgBitmapset,
    member: c_int,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::PgBitmapset {
    let mut r = SiftF2AsPgReq::sub(2).i(1, member).p(0, b).p(3, cx);
    let _ = unsafe { f2_op_err(1, &mut r, err) };
    r.p[0].cast()
}
pub unsafe fn sift_r3_pg_bms_copy(
    cx: *mut HostMemCtx,
    src: *const sift_abi::PgBitmapset,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(3).p(0, src.cast_mut()).p(3, cx);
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
pub unsafe fn sift_f2as_pg_rel_kind(rel: *mut HostRel) -> c_char {
    let mut r = SiftF2AsPgReq::default();
    let mut eb = SiftErrBuf::default();
    r.i32s[0] = 3;
    r.p[0] = rel.cast();
    let _ = unsafe { f2_op_err(2, &mut r, &mut eb) };
    r.i32s[1] as c_char
}
pub unsafe fn sift_f2as_pg_f2_rel(rel: *mut HostRel, err: *mut SiftErrBuf) -> *const CSiftF2Rel {
    let mut r = SiftF2AsPgReq::sub(0).p(0, rel);
    let _ = unsafe { f2_op_err(3, &mut r, err) };
    r.p[1].cast()
}
pub unsafe fn sift_f2as_pg_col_rel(
    rel: *mut HostRel,
    priv_copy: bool,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(1).p(0, rel).b(0, priv_copy).p(2, cx);
    let _ = unsafe { f2_op_err(3, &mut r, err) };
    r.p[1]
}
pub unsafe fn sift_f2as_pg_store_open(
    rel: *mut HostRel,
    err: *mut SiftErrBuf,
) -> *mut CSiftF2Store {
    let mut r = SiftF2AsPgReq::sub(2).p(0, rel);
    let _ = unsafe { f2_op_err(3, &mut r, err) };
    r.p[1].cast()
}
pub unsafe fn sift_f2as_pg_xid_cache_init(xc: *mut c_void, snap: *mut sift_abi::HostSnap) {
    unsafe { (crate::host().sift_xid_cache_init)(xc.cast(), snap) };
}
pub unsafe fn sift_f2as_pg_err_raise(
    kind: c_int,
    rel: *mut HostRel,
    pgen: u64,
    msg: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::default().i(1, 1088);
    if kind == 0 {
        r.p[0] = msg.cast_mut().cast();
        r.p[1] = hint.cast_mut().cast();
    } else if kind == 1 {
        r.p[0] = rel.cast();
        r.u64s[0] = pgen;
        r.p[1] = msg.cast_mut().cast();
    } else {
        r.p[0] = msg.cast_mut().cast();
    }
    let _ = unsafe {
        match kind {
            0 => sift_f2as_raise_error(&mut r, err),
            1 => sift_f2as_corrupt(&mut r, err),
            _ => sift_f2as_invariant(&mut r, err),
        }
    };
}
pub unsafe fn sift_f2as_pg_stage_plan_init(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    cx: *mut HostMemCtx,
    staged_out: &mut *const c_void,
    plan_out: *mut *const c_void,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(0).p(0, rel);
        if f2_op_err(4, &mut r, err) != SiftStatus::Ok {
            return;
        }
        let mut dr = SiftF2AsPgReq::sub(1).p(0, rel).p(2, snap);
        if f2_op_err(4, &mut dr, err) != SiftStatus::Ok {
            return;
        }
        let mut sr = SiftF2AsPgReq::sub(4).p(0, dr.p[1]).i(1, dr.i32s[1]);
        if f2_op_err(4, &mut sr, err) != SiftStatus::Ok {
            return;
        }
        *staged_out = sr.p[1];
        if !plan_out.is_null() {
            let mut pr = SiftF2AsPgReq::sub(5).i(1, 2).p(0, rel).p(2, cx);
            if f2_op_err(4, &mut pr, err) == SiftStatus::Ok {
                *plan_out = pr.p[3];
            }
        }
    }
}
pub unsafe fn sift_f2as_pg_pending_head(
    rel: *mut HostRel,
    pid: u64,
    pd: u32,
    snap: *mut sift_abi::HostSnap,
    staged: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::HostPendingIndex {
    let mut r = SiftF2AsPgReq::sub(0)
        .b(0, false)
        .p(0, rel)
        .u64v(0, pid)
        .u(0, pd)
        .p(1, snap)
        .p(2, staged.cast_mut());
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[3].cast()
}
pub unsafe fn sift_f2as_pg_pin_open(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
    pid: u32,
    scan_pin: bool,
    hold: bool,
    err: *mut SiftErrBuf,
) -> *mut CSiftF2PartPin {
    let mut r = SiftF2AsPgReq::sub(4)
        .b(0, scan_pin)
        .b(1, hold)
        .ptrs((rel, d.cast_mut()))
        .u(0, pid);
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[3].cast()
}
pub unsafe fn sift_f2as_pg_pin_unhold(pin: *mut CSiftF2PartPin, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(5).p(0, pin);
    let _ = unsafe { f2_op_err(5, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_f2agg_pin_attach(
    pin: *mut CSiftF2PartPin,
    p: *mut c_void,
    cx: *mut HostMemCtx,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let part = p.cast::<crate::scan::batch::bridge::CF2AggPart>();
        let mut r =
            SiftF2AsPgReq::sub(6).ptrs((pin, &raw mut (*part).pin_slot, &raw mut (*part).pin));
        if f2_op_err(5, &mut r, err) != SiftStatus::Ok {
            return;
        }
        let cb = &raw mut (*part).pin_cb;
        init_scan_callback(cb, cbs_main()[8], p);
        let mut mr = SiftF2AsPgReq::sub(7).ptrs((cx, cb));
        let _ = f2_op_err(0, &mut mr, err);
    }
}
pub unsafe fn sift_f2as_pg_pin_aux(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    kind: c_int,
    arg: u32,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r = SiftF2AsPgReq::sub(7).i(1, kind).ptrs((rel, pin)).u(0, arg);
    let _ = unsafe { f2_op_err(5, &mut r, err) };
    r.p[2]
}
pub unsafe fn sift_f2as_pg_pin_exc(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    nexc_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> *const c_void {
    unsafe {
        let mut r = SiftF2AsPgReq::sub(7).i(1, 6).ptrs((rel, pin));
        let st = f2_op_err(5, &mut r, err);
        if st == SiftStatus::Ok {
            *nexc_out = r.i32s[2];
        }
        r.p[2]
    }
}
pub unsafe fn sift_f2as_pg_cdi_snapshot_map(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    tv: *const CSiftPartTailView,
    mver: u64,
    part: *mut CSiftPart,
    xc: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut CSiftColDeltaPartMap {
    let mut r = SiftF2AsPgReq::sub(0)
        .ptrs((rel, e.cast_mut(), tv.cast_mut(), part, xc))
        .u64v(0, mver);
    let _ = unsafe { f2_op_err(6, &mut r, err) };
    r.p[5].cast()
}
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_gran_map as sift_f2as_pg_cdi_changes;
pub unsafe fn sift_f2as_pg_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(1).i(1, n).ptrs((gm.cast_mut(), tids));
    let _ = unsafe { f2_op_err(6, &mut r, err) };
}
#[derive(Debug)]
pub struct SiftF2asPgCdiPatchGranuleArgs<'a0> {
    pub gm: *const CSiftColDeltaGranMap,
    pub ncols: c_int,
    pub parent: *const i16,
    pub views: *mut CColView,
    pub tid: *mut u64,
    pub n: c_int,
    pub cx: *mut HostMemCtx,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_cdi_patch_granule(
    SiftF2asPgCdiPatchGranuleArgs {
        gm,
        ncols,
        parent,
        views,
        tid,
        n,
        cx,
        err,
    }: SiftF2asPgCdiPatchGranuleArgs<'_>,
) {
    let mut r = SiftF2AsPgReq::sub(2).i(1, ncols).i(2, n).ptrs((
        gm.cast_mut(),
        parent.cast_mut(),
        views,
        tid,
        cx,
    ));
    let _ = unsafe { f2_op_err(6, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_lazy_gran_open(
    rel: *mut HostRel,
    part: *const CSiftPart,
    g: u32,
    gd: *const CGranuleDesc,
    lg: *mut CSiftLazyGranule,
    gv: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(0)
        .ptrs((rel, part.cast_mut(), gd.cast_mut(), lg, gv))
        .u(0, g);
    let _ = unsafe { f2_op_err(7, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_lazy_gran_load(
    rel: *mut HostRel,
    lg: *mut CSiftLazyGranule,
    chunks: *const c_int,
    nc: c_int,
    err: *mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(1)
        .i(1, nc)
        .ptrs((rel, lg, chunks.cast_mut()));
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
        .ptrs((gv.cast_mut(), buf, aux));
    let st = unsafe { f2_op_err(7, &mut r, err) };
    if st == SiftStatus::Ok { r.i32s[3] } else { 0 }
}
#[derive(Debug)]
pub struct SiftF2asPgGranStrCodesArgs {
    pub gv: *const c_void,
    pub leaf: c_int,
    pub runs: *const [u32; 2],
    pub nruns: c_int,
    pub codes: *mut u32,
    pub valid_or_null: *mut c_void,
    pub dict: *mut CSiftGranuleDict,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_gran_str_codes(
    SiftF2asPgGranStrCodesArgs {
        gv,
        leaf,
        runs,
        nruns,
        codes,
        valid_or_null,
        dict,
        err,
    }: SiftF2asPgGranStrCodesArgs,
) -> bool {
    let mut r = SiftF2AsPgReq::sub(3).i(1, leaf).i(2, nruns).ptrs((
        gv.cast_mut(),
        runs.cast_mut(),
        codes,
        valid_or_null,
        dict,
    ));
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
    unsafe {
        let mut r = SiftF2AsPgReq::sub(4)
            .i(1, leaf)
            .i(2, at)
            .ptrs((gv.cast_mut(), cx));
        let st = f2_op_err(7, &mut r, err);
        if st == SiftStatus::Ok {
            if !len.is_null() {
                *len = r.u32s[0];
            }
            r.p[2].cast()
        } else {
            ptr::null()
        }
    }
}
pub unsafe fn sift_f2as_pg_dv_mask64(
    dg: *const c_void,
    snap: *mut sift_abi::HostSnap,
    dead: *mut u64,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut r = SiftF2AsPgReq::sub(12).ptrs((dg.cast_mut(), snap, dead));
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
        .ptrs((gv.cast_mut(), cx, cur));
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
    unsafe {
        let mut r = SiftF2AsPgReq::sub(7)
            .u(0, off)
            .u(1, u32::from(cnt))
            .ptrs((cur, dst));
        if f2_op_err(7, &mut r, err) == SiftStatus::Ok {
            if !exc_mask_out.is_null() {
                *exc_mask_out = r.p[2].cast();
            }
            if !has_exc_out.is_null() {
                *has_exc_out = r.b[0];
            }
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
        .ptrs((cur, bits_out));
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
        .ptrs((gv.cast_mut(), lay, doc_valid));
    unsafe { f2_op_err(7, &mut r, err) == SiftStatus::Ok && r.b[0] }
}
#[derive(Debug)]
pub struct SiftF2asPgL0SlabReadArgs {
    pub rel: *mut HostRel,
    pub pid: u64,
    pub e: *const CSiftPartitionEntry,
    pub l0_head: u32,
    pub rb_io: *mut *mut CSiftRowBuf,
    pub spec: *const CSiftPartSpec,
    pub snap: *mut sift_abi::HostSnap,
    pub want: *const bool,
    pub sort_rb: bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_l0_slab_read(
    SiftF2asPgL0SlabReadArgs {
        rel,
        pid,
        e,
        mut l0_head,
        rb_io,
        spec,
        snap,
        want,
        sort_rb,
        err,
    }: SiftF2asPgL0SlabReadArgs,
) -> bool {
    unsafe {
        if (*rb_io).is_null() {
            let mut r = SiftF2AsPgReq::sub(0).p(0, spec.cast_mut());
            if f2_op_err(8, &mut r, err) != SiftStatus::Ok {
                return false;
            }
            *rb_io = r.p[1].cast();
        }
        if l0_head == u32::MAX && !e.is_null() {
            let mut hr = SiftF2AsPgReq::sub(14).ptrs((rel, e.cast_mut()));
            if f2_op_err(5, &mut hr, err) != SiftStatus::Ok {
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
                .p(1, *rb_io)
                .p(2, spec.cast_mut())
                .p(3, snap)
                .p(4, want.cast_mut());
            if f2_op_err(5, &mut rr, err) != SiftStatus::Ok {
                return false;
            }
            ok = rr.b[0];
        }
        if sort_rb {
            let mut sr = SiftF2AsPgReq::sub(1).ptrs((*rb_io, spec.cast_mut()));
            if f2_op_err(8, &mut sr, err) != SiftStatus::Ok {
                return false;
            }
        }
        ok
    }
}
#[derive(Debug)]
pub struct SiftF2asPgPrefetchColsArgs {
    pub rel: *mut HostRel,
    pub part: *const CSiftPart,
    pub dir: *const CGranuleDesc,
    pub spans: *const [u32; 2],
    pub ns: c_int,
    pub want: *const bool,
    pub want_tids: bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_f2as_pg_prefetch_cols(
    SiftF2asPgPrefetchColsArgs {
        rel,
        part,
        dir,
        spans,
        ns,
        want,
        want_tids,
        err,
    }: SiftF2asPgPrefetchColsArgs,
) -> u64 {
    let mut r = SiftF2AsPgReq::sub(4).i(1, ns).b(0, want_tids).ptrs((
        rel,
        part.cast_mut(),
        dir.cast_mut(),
        spans.cast_mut(),
        want.cast_mut(),
    ));
    if unsafe { f2_op_err(8, &mut r, err) } == SiftStatus::Ok {
        r.u64s[0]
    } else {
        0
    }
}
pub unsafe fn sift_f2as_pg_call_gran_sink(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    offer: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_null() {
        return false;
    }
    let mut r = SiftF2AsPgReq::default()
        .p(0, fn_ptr.cast_mut())
        .p(1, arg)
        .p(2, offer.cast_mut());
    unsafe { sift_f2as_filter_action(&mut r, err) == SiftStatus::Ok && r.b[0] }
}
pub unsafe fn sift_f2as_pg_call_void_cb(
    fn_ptr: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let Some(f) = fn_ptr else { return };
    let mut r = SiftF2AsPgReq::default()
        .p(0, (f as *const ()).cast_mut())
        .p(1, arg);
    let _ = unsafe { sift_f2as_invoke(&mut r, err) };
}
pub unsafe fn sift_f2as_pg_cache_stats_push(st: *mut c_void) -> *mut c_void {
    unsafe {
        let prev = sift_active_cache_stats;
        sift_active_cache_stats = st;
        prev
    }
}
pub unsafe fn sift_f2as_pg_cache_stats_pop(prev: *mut c_void) {
    unsafe { sift_active_cache_stats = prev };
}
pub(crate) fn sift_f2as_pg_par_ref_unpack(
    part: &crate::scan::fill::scan::CSiftParPartRef,
) -> (CSiftPartitionEntry, CSiftPartTailView) {
    use sift_pg_f2_storage::storage::abi::consts::{
        SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED,
    };
    let mut entry: CSiftPartitionEntry = FromZeros::new_zeroed();
    entry.part_id = part.part_id;
    entry.l0_slab_blk = part.l0_slab_blk;
    entry.pend_del_blk = part.pend_del_blk;
    entry.flags = part.entry_flags;
    entry.manifest_gen = part.manifest_gen;
    entry.manifest_blk = part.manifest_blk;
    entry.key_lo = part.key_lo;
    let mut tail: CSiftPartTailView = FromZeros::new_zeroed();
    tail.tail_backed = part.entry_flags & SIFT_PARTENTRY_TAIL_BACKED != 0;
    tail.tail_blk = if tail.tail_backed {
        part.pend_del_blk
    } else {
        u32::MAX
    };
    tail.l0_head = part.l0_head;
    tail.pd_head = part.pd_head;
    tail.col_delta = part.col_delta;
    tail.has_col_delta = part.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA != 0;
    (entry, tail)
}
pub unsafe fn sift_f2as_pg_store_scan_open(
    o: *const CSiftStoreScanOpts,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = SiftF2AsPgReq::sub(6).p(0, o.cast_mut());
    let _ = unsafe { f2_op_err(9, &mut r, err) };
    r.p[1]
}
pub unsafe fn sift_f2as_pg_store_scan_sink(
    o: *const CSiftStoreScanOpts,
    sink: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) {
    let mut r = SiftF2AsPgReq::sub(7).ptrs((o.cast_mut(), sink.cast_mut(), arg));
    let _ = unsafe { f2_op_err(9, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_store_scan_close(sc: *mut c_void, err: *mut SiftErrBuf) {
    let mut r = SiftF2AsPgReq::sub(8).p(0, sc);
    let _ = unsafe { f2_op_err(9, &mut r, err) };
}
pub unsafe fn sift_f2as_pg_store_scan_next(
    sc: *mut c_void,
    part_io: &mut *mut c_void,
    run_io: &mut *mut c_void,
    at_io: &mut c_int,
    b_out: *mut CF2Batch,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        loop {
            let p = *part_io;
            if !p.is_null() {
                let mut r = SiftF2AsPgReq::sub(10).ptrs((p, b_out));
                if f2_op_err(9, &mut r, err) != SiftStatus::Ok {
                    return false;
                }
                if r.b[0] {
                    return true;
                }
            }
            let (run, at) = (*run_io, *at_io);
            if at < sift_r3_pg_list_len(run.cast()) {
                *part_io = sift_r3_pg_list_nth(run.cast(), at);
                *at_io = at + 1;
                continue;
            }
            *part_io = ptr::null_mut();
            let mut nr = SiftF2AsPgReq::sub(9).p(0, sc).b(0, false);
            if f2_op_err(9, &mut nr, err) != SiftStatus::Ok {
                return false;
            }
            *run_io = nr.p[1];
            if nr.p[1].is_null() {
                return false;
            }
            *at_io = 0;
        }
    }
}

pub(super) unsafe fn init_scan_callback(
    cb: *mut sift_pg_f2_storage::storage::store::types_scan::CMemCtxCallback,
    func: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        (&raw mut (*cb).func).cast::<*mut c_void>().write(func);
        (*cb).arg = arg;
        (*cb).next = ptr::null_mut();
    }
}
