use crate::common::pfree;
use crate::leaf::pg::{CF2Batch, CSiftLazyGranule, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    cbs_ext, cbs_main, expr, f2_cur_mcxt, f2_mcxt_switch, scan, sift_f2as_corrupt,
    sift_f2as_filter_action, sift_f2as_invariant, sift_f2as_invoke, sift_f2as_raise_error,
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
pub unsafe fn sift_r3_pg_mcxt_child_delta(last_child: *mut *mut sift_abi::HostMemCtx) -> usize {
    let mut r_ptr0: *mut core::ffi::c_void = last_child.cast();
    let mut r_value0: u64 = Default::default();
    let mut eb = SiftErrBuf::zero();
    let _ = unsafe {
        scan::sift_pg_f2scan_memory_context_mem_allocated(
            (&raw mut r_ptr0).cast(),
            &raw mut r_value0,
            &mut eb,
        )
    };
    r_value0 as usize
}
pub unsafe fn sift_r3_pg_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut r_ptr2 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_mem_allocset_create(
            parent.cast(),
            (name.cast_mut()).cast(),
            &raw mut r_ptr2,
            err,
        )
    };
    r_ptr2.cast()
}
pub unsafe fn sift_f2as_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    let _ = unsafe { crate::common::sift_host_pg_mcxt_delete(cx, err) };
}
pub unsafe fn sift_r3_pg_cache_delete_context(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_cache_delete_context(cx.cast(), err) };
}
pub unsafe fn sift_r3_pg_cache_adopt_in(child: *mut HostMemCtx, parent: *mut HostMemCtx) {
    unsafe { (crate::host().sift_cache_adopt_in)(child, parent) };
}
pub(crate) unsafe fn sift_r3_pg_count_index_scan(rel: *mut HostRel) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { scan::sift_pg_f2scan_pgstat_count_index_scan(rel.cast(), &mut eb) };
}
pub fn sift_r3_pg_mem_work_half() -> usize {
    (cbs_ext().budget as usize) / 2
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
    unsafe { (*(*list.cast::<PgListPrefix>()).elements.add(i as usize) as *mut u8).cast() }
}
pub unsafe fn sift_r3_pg_list_append_in(
    cx: *mut HostMemCtx,
    list: *mut sift_abi::PgList,
    elem: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::PgList {
    let mut r_ptr0: *mut core::ffi::c_void = (list).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_memory_context_switch_to_1_0(
            (&raw mut r_ptr0).cast(),
            elem.cast(),
            cx.cast(),
            err,
        )
    };
    r_ptr0.cast()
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
    let mut r_ptr0: *mut core::ffi::c_void = (b).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_memory_context_switch_to_1_2(
            (&raw mut r_ptr0).cast(),
            cx.cast(),
            member,
            err,
        )
    };
    r_ptr0.cast()
}
pub unsafe fn sift_r3_pg_bms_copy(
    cx: *mut HostMemCtx,
    src: *const sift_abi::PgBitmapset,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut r_ptr0: *mut core::ffi::c_void = (src.cast_mut()).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_memory_context_switch_to_1_3((&raw mut r_ptr0).cast(), cx.cast(), err)
    };
    r_ptr0
}
pub unsafe fn sift_r3_pg_unlock_rel_oid(oid: u32, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_unlock_relation_oid(oid, err) };
}
pub unsafe fn sift_f2as_pg_pfree(ptr_v: *mut c_void) {
    unsafe { pfree(ptr_v.cast()) };
}
/* ---- Core rel/store/stage/pin/cdi/granule/slab/scan leaves ---- */
pub unsafe fn sift_f2as_pg_rel_kind(rel: *mut HostRel) -> c_char {
    let mut eb = SiftErrBuf::zero();
    let (_, r_fields) = unsafe { crate::leaf::pg_req::f2_rel_fields(rel.cast(), false, &mut eb) };
    r_fields.kind as c_char
}
pub unsafe fn sift_f2as_pg_f2_rel(rel: *mut HostRel, err: *mut SiftErrBuf) -> *const CSiftF2Rel {
    let mut r_ptr1 = core::ptr::null_mut();
    let _ = unsafe { scan::sift_pg_f2scan_f2_rel(rel.cast(), &raw mut r_ptr1, err) };
    r_ptr1.cast()
}
pub unsafe fn sift_f2as_pg_col_rel(
    rel: *mut HostRel,
    priv_copy: bool,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r_ptr1 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_col_rel_private(rel.cast(), &raw mut r_ptr1, cx.cast(), priv_copy, err)
    };
    r_ptr1.cast()
}
pub unsafe fn sift_f2as_pg_store_open(
    rel: *mut HostRel,
    err: *mut SiftErrBuf,
) -> *mut CSiftF2Store {
    let mut r_ptr1 = core::ptr::null_mut();
    let _ = unsafe { scan::sift_pg_f2scan_f2_store_open(rel.cast(), &raw mut r_ptr1, err) };
    r_ptr1.cast()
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
    let message = msg.cast_mut().cast();
    let _ = unsafe {
        match kind {
            0 => sift_f2as_raise_error(
                &mut expr::F2AsRaiseError {
                    code: 1088,
                    message,
                    hint: hint.cast_mut().cast(),
                },
                err,
            ),
            1 => sift_f2as_corrupt(
                &mut expr::F2AsCorrupt {
                    relation: rel.cast(),
                    segment: pgen,
                    message,
                },
                err,
            ),
            _ => sift_f2as_invariant(&mut expr::F2AsInvariant { message }, err),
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
    if unsafe { scan::sift_pg_f2scan_stage_flush(rel.cast(), err) } != SiftStatus::Ok {
        return;
    }
    let Some((nstaged, staged)) =
        (unsafe { crate::leaf::pg_req::staged_deletions(rel.cast(), snap.cast(), err) })
    else {
        return;
    };
    let mut sr_ptr1 = core::ptr::null_mut();
    if unsafe {
        scan::sift_pg_f2scan_f2_staged_index(staged.cast(), &raw mut sr_ptr1, nstaged, err)
    } != SiftStatus::Ok
    {
        return;
    }
    *staged_out = sr_ptr1.cast();
    if !plan_out.is_null() {
        let mut pr_ptr3 = core::ptr::null_mut();
        if unsafe {
            scan::sift_pg_f2scan_plan_hydrated_get(rel.cast(), cx.cast(), &raw mut pr_ptr3, err)
        } == SiftStatus::Ok
        {
            unsafe { *plan_out = pr_ptr3.cast() };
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
    let mut r_ptr3 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_tbl_f2_pending_index_head(
            rel.cast(),
            snap.cast(),
            (staged.cast_mut()).cast(),
            &raw mut r_ptr3,
            false,
            pd,
            pid,
            err,
        )
    };
    r_ptr3.cast()
}
pub unsafe fn sift_f2as_pg_pin_open(
    rel: *mut HostRel,
    d: *const CSiftPartDesc,
    pid: u32,
    scan_pin: bool,
    hold: bool,
    err: *mut SiftErrBuf,
) -> *mut CSiftF2PartPin {
    let mut r_ptr3 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_scan_pin(
            rel.cast(),
            (d.cast_mut()).cast(),
            Default::default(),
            &raw mut r_ptr3,
            scan_pin,
            hold,
            pid,
            err,
        )
    };
    r_ptr3.cast()
}
pub unsafe fn sift_f2as_pg_pin_unhold(pin: *mut CSiftF2PartPin, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_f2_pin_unhold(pin.cast(), err) };
}
pub unsafe fn sift_f2as_pg_f2agg_pin_attach(
    pin: *mut CSiftF2PartPin,
    p: *mut c_void,
    cx: *mut HostMemCtx,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let part = p.cast::<crate::scan::batch::bridge::CF2AggPart>();
        if scan::sift_pg_f2scan_f2_pin_slot_attach(
            pin.cast(),
            (&raw mut (*part).pin_slot).cast(),
            (&raw mut (*part).pin).cast(),
            err,
        ) != SiftStatus::Ok
        {
            return;
        }
        let cb = &raw mut (*part).pin_cb;
        init_scan_callback(cb, cbs_main()[8], p);
        let _ =
            scan::sift_pg_f2scan_memory_context_register_reset_callback(cx.cast(), cb.cast(), err);
    }
}
pub unsafe fn sift_f2as_pg_pin_aux(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    kind: c_int,
    arg: u32,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut data = core::ptr::null_mut();
    let rel = rel.cast();
    let pin = pin.cast();
    let _ = unsafe {
        match kind {
            0 => scan::sift_pg_f2scan_f2_pin_dv(rel, pin, &mut data, err),
            1 => scan::sift_pg_f2scan_f2_pin_dv_granule(rel, pin, (&raw mut data).cast(), arg, err),
            2 => scan::sift_pg_f2scan_f2_pin_tidx(rel, pin, (&raw mut data).cast(), err),
            4 => scan::sift_pg_f2scan_f2_pin_daymask(rel, pin, (&raw mut data).cast(), err),
            5 => scan::sift_pg_f2scan_f2_pin_point(rel, pin, (&raw mut data).cast(), err),
            6 => scan::sift_pg_f2scan_f2_pin_exc(rel, pin, (&raw mut data).cast(), &mut 0, err),
            _ => scan::sift_pg_f2scan_f2_pin_zones(rel, pin, (&raw mut data).cast(), arg, err),
        }
    };
    data.cast()
}
pub unsafe fn sift_f2as_pg_pin_exc(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    nexc_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> *const c_void {
    let mut r_ptr2 = core::ptr::null_mut();
    let mut r_index2: i32 = Default::default();
    let st = unsafe {
        scan::sift_pg_f2scan_f2_pin_exc(
            rel.cast(),
            pin.cast(),
            &raw mut r_ptr2,
            &raw mut r_index2,
            err,
        )
    };
    if st == SiftStatus::Ok {
        *nexc_out = r_index2;
    }
    r_ptr2.cast()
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
    let mut r_ptr5 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_cdi_snapshot_map(
            rel.cast(),
            (e.cast_mut()).cast(),
            (tv.cast_mut()).cast(),
            part.cast(),
            xc.cast(),
            &raw mut r_ptr5,
            mver,
            err,
        )
    };
    r_ptr5.cast()
}
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_gran_map as sift_f2as_pg_cdi_changes;
pub unsafe fn sift_f2as_pg_cdi_remap_tids(
    gm: *const CSiftColDeltaGranMap,
    tids: *mut u64,
    n: c_int,
    err: *mut SiftErrBuf,
) {
    let _ =
        unsafe { scan::sift_pg_f2scan_cdi_remap_tids((gm.cast_mut()).cast(), tids.cast(), n, err) };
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
    let _ = unsafe {
        scan::sift_pg_f2scan_cdi_patch_granule(
            (gm.cast_mut()).cast(),
            (parent.cast_mut()).cast(),
            views.cast(),
            tid.cast(),
            cx.cast(),
            ncols,
            n,
            err,
        )
    };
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
    let mut r_ptr4: *mut core::ffi::c_void = (gv).cast();
    let _ = unsafe {
        scan::sift_pg_f2scan_lazy_granule_open_desc(
            rel.cast(),
            (part.cast_mut()).cast(),
            (gd.cast_mut()).cast(),
            lg.cast(),
            (&raw mut r_ptr4).cast(),
            g,
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_lazy_gran_load(
    rel: *mut HostRel,
    lg: *mut CSiftLazyGranule,
    chunks: *const c_int,
    nc: c_int,
    err: *mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_lazy_granule_load(
            rel.cast(),
            lg.cast(),
            (chunks.cast_mut()).cast(),
            nc,
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_gran_read(
    gv: *const c_void,
    leaf: c_int,
    kind: c_int,
    buf: *mut u8,
    aux: *mut c_void,
    aux_n: c_int,
    err: *mut SiftErrBuf,
) -> c_int {
    let gv = gv.cast_mut();
    let mut count = aux_n;
    let st = unsafe {
        match kind {
            0 => scan::sift_pg_f2scan_granule_tids(gv.cast(), buf.cast(), err),
            1 => scan::sift_pg_f2scan_granule_tids_head(gv.cast(), buf.cast(), aux_n, err),
            2 => scan::sift_pg_f2scan_granule_tags(gv.cast(), buf, leaf, err),
            3 => scan::sift_pg_f2scan_granule_ints(gv.cast(), buf.cast(), aux.cast(), leaf, err),
            4 => scan::sift_pg_f2scan_granule_f8(gv.cast(), buf.cast(), aux.cast(), leaf, err),
            5 => scan::sift_pg_f2scan_granule_strs(gv.cast(), buf.cast(), leaf, err),
            10 => scan::sift_pg_f2scan_granule_point_strs(gv.cast(), buf.cast(), 0, leaf, err),
            11 => scan::sift_pg_f2scan_granule_point_ints(
                gv.cast(),
                buf.cast(),
                aux.cast(),
                0,
                leaf,
                err,
            ),
            _ => scan::sift_pg_f2scan_chunk_open_col(gv.cast(), leaf, &mut count, err),
        }
    };
    if st == SiftStatus::Ok { count } else { 0 }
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
    let mut r_flag0: bool = Default::default();
    unsafe {
        scan::sift_pg_f2scan_granule_str_codes_runs(
            (gv.cast_mut()).cast(),
            (runs.cast_mut()).cast(),
            codes.cast(),
            valid_or_null.cast(),
            dict.cast(),
            &raw mut r_flag0,
            leaf,
            nruns,
            err,
        ) == SiftStatus::Ok
            && r_flag0
    }
}
pub unsafe fn sift_f2as_pg_gran_exc_payload(
    gv: *const c_void,
    cx: *mut HostMemCtx,
    leaf: c_int,
    at: c_int,
    len: *mut u32,
    err: *mut SiftErrBuf,
) -> *const c_char {
    let mut r_ptr2 = core::ptr::null_mut();
    let mut r_oid0: u32 = Default::default();
    let st = unsafe {
        scan::sift_pg_f2scan_granule_exc_payload(
            (gv.cast_mut()).cast(),
            cx.cast(),
            &raw mut r_ptr2,
            &raw mut r_oid0,
            leaf,
            at,
            err,
        )
    };
    if st == SiftStatus::Ok {
        if !len.is_null() {
            unsafe { *len = r_oid0 };
        }
        r_ptr2.cast()
    } else {
        ptr::null()
    }
}
pub unsafe fn sift_f2as_pg_dv_mask64(
    dg: *const c_void,
    snap: *mut sift_abi::HostSnap,
    dead: *mut u64,
    err: *mut SiftErrBuf,
) -> c_int {
    let mut r_index1: i32 = Default::default();
    let st = unsafe {
        scan::sift_pg_f2scan_dv_mask64(
            (dg.cast_mut()).cast(),
            snap.cast(),
            dead.cast(),
            &raw mut r_index1,
            err,
        )
    };
    if st == SiftStatus::Ok { r_index1 } else { 0 }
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
    let _ = unsafe {
        scan::sift_pg_f2scan_vec_cursor_open_key_present(
            (gv.cast_mut()).cast(),
            cx.cast(),
            cur.cast(),
            key_present,
            vt,
            leaf,
            err,
        )
    };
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
    let mut r_ptr2 = core::ptr::null_mut();
    let mut r_flag0: bool = Default::default();
    if unsafe {
        scan::sift_pg_f2scan_vec_cursor_decode(
            cur.cast(),
            dst.cast(),
            &raw mut r_ptr2,
            &raw mut r_flag0,
            off,
            u32::from(cnt),
            err,
        )
    } == SiftStatus::Ok
    {
        if !exc_mask_out.is_null() {
            unsafe { *exc_mask_out = r_ptr2.cast() };
        }
        if !has_exc_out.is_null() {
            unsafe { *has_exc_out = r_flag0 };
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
    let _ = unsafe {
        scan::sift_pg_f2scan_vec_cursor_key_present(
            cur.cast(),
            bits_out.cast(),
            u32::from(off),
            u32::from(cnt),
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_vec_cursor_close(cur: *mut c_void, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_vec_cursor_close(cur.cast(), err) };
}
pub unsafe fn sift_f2as_pg_array_layout_valid(
    gv: *const c_void,
    gl: c_int,
    lay: *mut CSiftArrayLayout,
    doc_valid: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut r_flag0: bool = Default::default();
    unsafe {
        scan::sift_pg_f2scan_granule_array_layout_valid(
            (gv.cast_mut()).cast(),
            lay.cast(),
            doc_valid.cast(),
            &raw mut r_flag0,
            gl,
            err,
        ) == SiftStatus::Ok
            && r_flag0
    }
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
    if unsafe { (*rb_io).is_null() } {
        let mut r_ptr1 = core::ptr::null_mut();
        if unsafe {
            scan::sift_pg_f2scan_rowbuf_new((spec.cast_mut()).cast(), &raw mut r_ptr1, err)
        } != SiftStatus::Ok
        {
            return false;
        }
        unsafe { *rb_io = r_ptr1.cast() };
    }
    if l0_head == u32::MAX && !e.is_null() {
        let mut hr_oid0: u32 = Default::default();
        if unsafe {
            scan::sift_pg_f2scan_part_l0_head(
                rel.cast(),
                (e.cast_mut()).cast(),
                &raw mut hr_oid0,
                err,
            )
        } != SiftStatus::Ok
        {
            return false;
        }
        l0_head = hr_oid0;
    }
    let mut ok = false;
    if !want.is_null() {
        let mut rr_flag0: bool = Default::default();
        if unsafe {
            scan::sift_pg_f2scan_l0_slab_read_cols(
                rel.cast(),
                (*rb_io).cast(),
                (spec.cast_mut()).cast(),
                snap.cast(),
                (want.cast_mut()).cast(),
                &raw mut rr_flag0,
                l0_head,
                pid,
                err,
            )
        } != SiftStatus::Ok
        {
            return false;
        }
        ok = rr_flag0;
    }
    if sort_rb {
        if unsafe {
            scan::sift_pg_f2scan_rowbuf_sort((*rb_io).cast(), (spec.cast_mut()).cast(), err)
        } != SiftStatus::Ok
        {
            return false;
        }
    }
    ok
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
    let mut r_value0: u64 = Default::default();
    if unsafe {
        scan::sift_pg_f2scan_f2_prefetch_cols(
            rel.cast(),
            (part.cast_mut()).cast(),
            (dir.cast_mut()).cast(),
            (spans.cast_mut()).cast(),
            (want.cast_mut()).cast(),
            want_tids,
            &raw mut r_value0,
            ns,
            err,
        )
    } == SiftStatus::Ok
    {
        r_value0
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
    let mut r = expr::F2AsFilterAction {
        callback: fn_ptr.cast_mut().cast(),
        context: (arg).cast(),
        filter: (offer.cast_mut()).cast(),
        ..Default::default()
    };
    unsafe { sift_f2as_filter_action(&mut r, err) == SiftStatus::Ok && r.accepted }
}
pub unsafe fn sift_f2as_pg_call_void_cb(
    fn_ptr: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    let Some(f) = fn_ptr else { return };
    let mut r = expr::F2AsInvoke {
        callback: ((f as *const ()).cast_mut()).cast(),
        context: (arg).cast(),
    };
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
    unsafe {
        sift_active_cache_stats = prev;
    }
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
    let mut r_ptr1 = core::ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_store_scan_open((o.cast_mut()).cast(), &raw mut r_ptr1, err)
    };
    r_ptr1.cast()
}
pub unsafe fn sift_f2as_pg_store_scan_sink(
    o: *const CSiftStoreScanOpts,
    sink: *const c_void,
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) {
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_store_scan_sink(
            (o.cast_mut()).cast(),
            (sink.cast_mut()).cast(),
            arg.cast(),
            err,
        )
    };
}
pub unsafe fn sift_f2as_pg_store_scan_close(sc: *mut c_void, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_f2_store_scan_close(sc.cast(), err) };
}
pub unsafe fn sift_f2as_pg_store_scan_next(
    sc: *mut c_void,
    part_io: &mut *mut c_void,
    run_io: &mut *mut sift_abi::PgList,
    at_io: &mut c_int,
    b_out: *mut CF2Batch,
    err: *mut SiftErrBuf,
) -> bool {
    loop {
        let p = *part_io;
        if !p.is_null() {
            let mut r_flag0: bool = Default::default();
            if unsafe {
                scan::sift_pg_f2scan_f2_store_part_next(
                    p.cast(),
                    b_out.cast(),
                    &raw mut r_flag0,
                    err,
                )
            } != SiftStatus::Ok
            {
                return false;
            }
            if r_flag0 {
                return true;
            }
        }
        let run = *run_io;
        let at = *at_io;
        if at < unsafe { sift_r3_pg_list_len(run) } {
            unsafe {
                *part_io = sift_r3_pg_list_nth(run, at);
                *at_io = at + 1;
            }
            continue;
        }
        *part_io = ptr::null_mut();
        let mut nr_ptr1 = core::ptr::null_mut();
        if unsafe {
            scan::sift_pg_f2scan_f2_store_scan_next_run(sc.cast(), &raw mut nr_ptr1, false, err)
        } != SiftStatus::Ok
        {
            return false;
        }
        *run_io = nr_ptr1.cast();
        if nr_ptr1.is_null() {
            return false;
        }
        *at_io = 0;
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
