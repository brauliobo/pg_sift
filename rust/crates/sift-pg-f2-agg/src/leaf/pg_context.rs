use crate::common::host_arg;
use crate::common::pfree;
use crate::leaf::pg::{CF2Batch, CSiftLazyGranule, CSiftStoreScanOpts};
use crate::leaf::pg_req::{
    cbs_ext, cbs_main, expr, f2_cur_mcxt, scan, sift_f2as_corrupt, sift_f2as_filter_action, sift_f2as_invariant,
    sift_f2as_invoke, sift_f2as_raise_error, try_pg_err, try_pg_in_mcxt, try_pg_or,
};
pub use crate::leaf::scan_planning::*;
pub use crate::leaf::scan_setup::*;
use crate::source::pred::CColView;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::ffi::CSiftArrayLayout;
use sift_abi::handles::SiftStoreScan;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::f2::prefetch::sift_f2_prefetch_cols;
use sift_pg_col::gran::chunk_api::{
    sift_granule_f8, sift_granule_ints, sift_granule_strs, sift_granule_tags, sift_vec_cursor_key_present,
    sift_vec_cursor_open_key_present,
};
use sift_pg_col::gran::tramps::{
    sift_granule_array_layout_valid, sift_granule_exc_payload, sift_granule_tids, sift_granule_tids_head,
    sift_lazy_granule_load, sift_vec_cursor_open,
};
use sift_pg_col::host::types::{CGranVecCursor, CGranuleView};
use sift_pg_f2_storage::consts::{SIFT_MASK_ALL_ONE, SIFT_MASK_BITS};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::manifest::col_delta_overlay::{CSiftColDeltaGranMap, CSiftColDeltaPartMap};
use sift_pg_f2_storage::manifest::fm_entry::{sift_cdi_patch_granule, sift_cdi_remap_tids};
use sift_pg_f2_storage::manifest::mf::rt_tail::sift_plan_hydrated_get;
use sift_pg_f2_storage::storage::abi::base::CGranuleDesc;
use sift_pg_f2_storage::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Rel, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartTailView,
    CSiftPartitionEntry, CSiftRowBuf,
};
use sift_pg_f2_storage::storage::granule::vec::layout::sift_vec_cursor_close;
use sift_pg_f2_storage::storage::l0::delvec::api::sift_dv_mask64;
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_dv_granule;
use sift_pg_f2_storage::storage::l0::gbuf::dv::{sift_f2_pin_dv, sift_f2_pin_dv_granule};
use sift_pg_f2_storage::storage::l0::gbuf::gbuf::sift_f2_pin_tidx;
use sift_pg_f2_storage::storage::l0::ops::slab::show_slab;
use sift_pg_f2_storage::storage::l0::rowbuf::api::sift_rowbuf_new;
use sift_pg_f2_storage::storage::root::trampolines::{
    sift_f2_pin_daymask, sift_f2_pin_exc, sift_f2_pin_point, sift_f2_pin_zones,
};
use sift_pg_f2_storage::storage::store::scan::{
    sift_f2_store_part_next, sift_f2_store_scan_next_run, sift_f2_store_scan_open,
};
use sift_pg_table::types::CXidCache;
unsafe extern "C" {
    static mut sift_active_cache_stats: *mut c_void;
    pub(crate) fn MemoryContextGetParent(cx: *mut HostMemCtx) -> *mut HostMemCtx;
    fn bms_equal(a: *const sift_abi::PgBitmapset, b: *const sift_abi::PgBitmapset) -> bool;
}
use sift_pg_base::pg::externs::MemoryContextMemAllocated;
pub(crate) use sift_pg_base::pg::externs::bms_free;
/* ---- Shared PG mcxt / bms / list / cache primitives ---- */
pub fn sift_r3_pg_mcxt_bytes(cx: Option<&mut HostMemCtx>) -> usize {
    unsafe { MemoryContextMemAllocated(cx.map_or(ptr::null_mut(), ptr::from_mut), true) }
}
pub fn sift_r3_pg_mcxt_alloc_bytes(recursive: bool) -> usize {
    unsafe { MemoryContextMemAllocated(f2_cur_mcxt(), recursive) }
}
pub unsafe fn sift_r3_pg_mcxt_parent(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { MemoryContextGetParent(cx) }
}
pub fn sift_r3_pg_mcxt_child_delta(last_child: &mut *mut sift_abi::HostMemCtx) -> usize {
    unsafe {
        let cur = sift_pg_base::pg::externs::CurrentMemoryContext.cast::<sift_pg_sys::pg::MemoryContextHeader>();
        let stop = (*last_child).cast::<sift_pg_sys::pg::MemoryContextHeader>();
        let mut d = 0usize;
        let mut c = (*cur).firstchild;
        while c != stop && !c.is_null() {
            d += MemoryContextMemAllocated(c.cast(), false);
            c = (*c).nextchild;
        }
        *last_child = (*cur).firstchild.cast();
        d
    }
}
pub unsafe fn sift_r3_pg_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    err: &mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut r_ptr2 = ptr::null_mut();
    let _ = unsafe { scan::sift_pg_f2scan_mem_allocset_create(parent.cast(), host_arg(name), &raw mut r_ptr2, err) };
    r_ptr2.cast()
}
pub unsafe fn sift_f2as_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    unsafe {
        if let Err(e) = sift_pg_base::pg::mcxt::host_mcxt_delete(cx) {
            sift_pg_base::guard::write_error(err, &e);
        }
    }
}
pub unsafe fn sift_r3_pg_cache_delete_context(cx: *mut HostMemCtx, err: *mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_cache_delete_context(cx.cast(), err) };
}
pub fn sift_r3_pg_cache_adopt_in(child: Option<&mut HostMemCtx>, parent: Option<&mut HostMemCtx>) {
    unsafe {
        (crate::host().sift_cache_adopt_in)(
            child.map_or(ptr::null_mut(), ptr::from_mut),
            parent.map_or(ptr::null_mut(), ptr::from_mut),
        )
    };
}
pub(crate) unsafe fn sift_r3_pg_count_index_scan(rel: *mut HostRel) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { scan::sift_pg_f2scan_pgstat_count_index_scan(rel.cast(), &mut eb) };
}
pub fn sift_r3_pg_mem_work_half() -> usize {
    (cbs_ext().budget as usize) / 2
}
pub use sift_pg_f2_storage::storage::leaf::{pg_list_len as sift_r3_pg_list_len, pg_list_nth as sift_r3_pg_list_nth};
pub unsafe fn sift_r3_pg_list_append_in(
    cx: *mut HostMemCtx,
    list: *mut sift_abi::PgList,
    elem: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut sift_abi::PgList {
    unsafe { sift_pg_base::pg::pg_try_in_mcxt_or(cx, err, list, || sift_pg_base::pg::server::lappend(list, elem)) }
}
pub fn sift_r3_pg_bms_free(b: Option<&mut sift_abi::PgBitmapset>) {
    unsafe { bms_free(b.map_or(ptr::null_mut(), ptr::from_mut)) };
}
pub fn sift_r3_pg_bms_equal<A>(a: Option<&A>, b: Option<&sift_abi::PgBitmapset>) -> bool {
    unsafe { bms_equal(a.map_or(ptr::null(), ptr::from_ref).cast(), b.map_or(ptr::null(), ptr::from_ref)) }
}
pub unsafe fn sift_r3_pg_bms_add(
    cx: *mut HostMemCtx,
    b: *mut sift_abi::PgBitmapset,
    member: c_int,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::PgBitmapset {
    unsafe { sift_pg_base::pg::pg_try_in_mcxt_or(cx, err, b, || sift_pg_base::pg::server::bms_add_member(b, member)) }
}
pub fn sift_r3_pg_bms_copy(
    cx: Option<&mut HostMemCtx>,
    src: Option<&sift_abi::PgBitmapset>,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let cx = cx.map_or(ptr::null_mut(), ptr::from_mut);
    let src = src.map_or(ptr::null(), ptr::from_ref);
    unsafe {
        sift_pg_base::pg::pg_try_in_mcxt_or(cx, err, host_arg(src), || {
            sift_pg_agg_exec::shared::externs::bms_copy(src).cast()
        })
    }
}
pub fn sift_r3_pg_unlock_rel_oid(oid: u32, err: &mut SiftErrBuf) {
    let _ = unsafe {
        crate::leaf::pg_req::try_pg_err(err, || {
            sift_pg_sys::pg::UnlockRelationOid(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw());
        })
    };
}
pub unsafe fn sift_f2as_pg_pfree(ptr_v: *mut c_void) {
    unsafe { pfree(ptr_v.cast()) };
}
/* ---- Core rel/store/stage/pin/cdi/granule/slab/scan leaves ---- */
pub unsafe fn sift_f2as_pg_f2_rel(rel: *mut HostRel, err: *mut SiftErrBuf) -> *const CSiftF2Rel {
    let mut r_ptr1 = ptr::null_mut();
    let _ = unsafe { scan::sift_pg_f2scan_f2_rel(rel.cast(), &raw mut r_ptr1, err) };
    r_ptr1.cast()
}
pub unsafe fn sift_f2as_pg_col_rel(
    rel: *mut HostRel,
    priv_copy: bool,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut r_ptr1 = ptr::null_mut();
    let _ = unsafe { scan::sift_pg_f2scan_col_rel_private(rel.cast(), &raw mut r_ptr1, cx.cast(), priv_copy, err) };
    r_ptr1.cast()
}
pub fn sift_f2as_pg_store_open(rel: &HostRel, err: &mut SiftErrBuf) -> *mut CSiftF2Store {
    let mut r_ptr1 = ptr::null_mut();
    let _ = unsafe { scan::sift_pg_f2scan_f2_store_open(rel.as_ptr().cast(), &raw mut r_ptr1, err) };
    r_ptr1.cast()
}
pub fn sift_f2as_pg_xid_cache_init(xc: &mut CXidCache, snap: Option<&HostSnap>) {
    let snap = snap.map_or(ptr::null_mut(), HostSnap::as_ptr);
    unsafe { (crate::host().sift_xid_cache_init)(ptr::from_mut(xc).cast(), snap) };
}
pub unsafe fn sift_f2as_pg_err_raise(
    kind: c_int,
    rel: *mut HostRel,
    pgen: u64,
    msg: *const c_char,
    hint: *const c_char,
    err: *mut SiftErrBuf,
) {
    let message = msg.cast_mut();
    let _ = unsafe {
        match kind {
            0 => sift_f2as_raise_error(&mut expr::F2AsRaiseError { code: 1088, message, hint: hint.cast_mut() }, err),
            1 => sift_f2as_corrupt(&mut expr::F2AsCorrupt { relation: rel.cast(), segment: pgen, message }, err),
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
    unsafe {
        if scan::sift_pg_f2scan_stage_flush(rel.cast(), err) != SiftStatus::Ok {
            return;
        }
        let Some((nstaged, staged)) = crate::leaf::pg_req::staged_deletions(&*rel, snap.as_ref(), &mut *err) else {
            return;
        };
        let mut sr_ptr1 = ptr::null_mut();
        if scan::sift_pg_f2scan_f2_staged_index(staged.cast(), &raw mut sr_ptr1, nstaged, err) != SiftStatus::Ok {
            return;
        }
        *staged_out = sr_ptr1.cast();
        if !plan_out.is_null() {
            let (st, pr_out) = try_pg_err(err, || {
                let target = if cx.is_null() { sift_pg_base::pg::mcxt_current() } else { cx };
                sift_plan_hydrated_get(rel, target)
            });
            if let (SiftStatus::Ok, Some(pr)) = (st, pr_out) {
                *plan_out = pr.cast();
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
    let mut r_ptr3 = ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_tbl_f2_pending_index_head(
            rel.cast(),
            snap.cast(),
            host_arg(staged),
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
    let mut r_ptr3 = ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_f2_scan_pin(
            rel.cast(),
            host_arg(d),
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
pub fn sift_f2as_pg_f2agg_pin_attach<P>(
    pin: &mut CSiftF2PartPin,
    p: &mut P,
    cx: Option<&mut HostMemCtx>,
    err: &mut SiftErrBuf,
) {
    let pin = ptr::from_mut(pin);
    let cx = cx.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let part = &mut *ptr::from_mut(p).cast::<crate::scan::batch::bridge::CF2AggPart>();
        if scan::sift_pg_f2scan_f2_pin_slot_attach(
            pin.cast(),
            (&raw mut part.pin_slot).cast(),
            (&raw mut part.pin).cast(),
            err,
        ) != SiftStatus::Ok
        {
            return;
        }
        let cb = &mut part.pin_cb;
        init_scan_callback(cb, cbs_main()[7], ptr::from_mut(p).cast());
        sift_pg_base::pg::externs::MemoryContextRegisterResetCallback(cx, ptr::from_mut(cb).cast());
    }
}
pub unsafe fn sift_f2as_pg_pin_aux(
    rel: *mut HostRel,
    pin: *mut CSiftF2PartPin,
    kind: c_int,
    arg: u32,
    err: *mut SiftErrBuf,
) -> *const c_void {
    unsafe {
        try_pg_or(err, ptr::null(), || match kind {
            0 => sift_f2_pin_dv(&*rel, &*pin.cast()).map_or(ptr::null(), |dv| ptr::from_ref(dv).cast()),
            1 => sift_f2_pin_dv_granule(rel, pin.cast(), arg).cast(),
            2 => sift_f2_pin_tidx(rel, pin.cast()).cast(),
            4 => sift_f2_pin_daymask(&*rel, &*pin.cast()).map_or(ptr::null(), ptr::from_ref).cast(),
            5 => sift_f2_pin_point(&*rel, &*pin.cast()).map_or(ptr::null(), ptr::from_ref).cast(),
            6 => sift_f2_pin_exc(rel, pin.cast(), &mut 0).cast(),
            _ => {
                sift_f2_pin_zones(&*rel, &*pin.cast(), arg as c_int).map_or(ptr::null(), |zones| zones.as_ptr()).cast()
            }
        })
    }
}
pub fn sift_f2as_pg_pin_exc(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    nexc_out: &mut c_int,
    err: &mut SiftErrBuf,
) -> *const c_void {
    unsafe {
        let mut n = 0;
        let (st, out) = try_pg_err(err, || sift_f2_pin_exc(rel.as_ptr(), ptr::from_mut(pin).cast(), &raw mut n));
        if let (SiftStatus::Ok, Some(val)) = (st, out) {
            *nexc_out = n;
            val.cast()
        } else {
            ptr::null()
        }
    }
}
pub fn sift_f2as_pg_cdi_snapshot_map(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    tv: Option<&CSiftPartTailView>,
    mver: u64,
    part: &mut CSiftPart,
    xc: &mut CXidCache,
    err: &mut SiftErrBuf,
) -> *mut CSiftColDeltaPartMap {
    let mut r_ptr5 = ptr::null_mut();
    let _ = unsafe {
        scan::sift_pg_f2scan_cdi_snapshot_map(
            rel.as_ptr().cast(),
            host_arg(e),
            host_arg(tv.map_or(ptr::null(), ptr::from_ref)),
            ptr::from_mut(part).cast(),
            ptr::from_mut(xc).cast(),
            &raw mut r_ptr5,
            mver,
            err,
        )
    };
    r_ptr5.cast()
}
pub use sift_pg_f2_storage::manifest::col_delta_overlay::iter::sift_col_delta_gran_map as sift_f2as_pg_cdi_changes;
pub fn sift_f2as_pg_cdi_remap_tids(gm: &CSiftColDeltaGranMap, tids: &mut [u64], err: &mut SiftErrBuf) {
    let _ = unsafe { try_pg_err(err, || sift_cdi_remap_tids(Some(gm), tids)) };
}
pub fn sift_f2as_pg_cdi_patch_granule(
    gm: &CSiftColDeltaGranMap,
    _ncols: c_int,
    parent: Option<&[i16]>,
    views: &mut [CColView],
    tid: &mut [u64],
    n: c_int,
    err: &mut SiftErrBuf,
) {
    let _ = unsafe {
        try_pg_err(err, || {
            sift_cdi_patch_granule(
                Some(gm),
                parent,
                sift_pg_base::guard::opt_slice_mut(views.as_mut_ptr().cast(), views.len()),
                (!tid.is_empty()).then_some(tid),
                n,
                &*sift_pg_base::pg::xact::current_context(),
            );
        })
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
            host_arg(part),
            host_arg(gd),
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
    let _ = unsafe { try_pg_err(err, || sift_lazy_granule_load(rel, lg.cast(), chunks, nc)) };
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
    let mut count = aux_n;
    let st = unsafe {
        match kind {
            0 => try_pg_err(err, || sift_granule_tids(gv.cast(), buf.cast())).0,
            1 => try_pg_err(err, || sift_granule_tids_head(gv.cast(), aux_n, buf.cast())).0,
            2 => {
                try_pg_err(err, || {
                    let _ = sift_granule_tags(gv.cast(), leaf, buf);
                })
                .0
            }
            3 => try_pg_err(err, || sift_granule_ints(gv.cast(), leaf, buf.cast(), aux.cast())).0,
            4 => try_pg_err(err, || sift_granule_f8(gv.cast(), leaf, buf.cast(), aux.cast())).0,
            5 => try_pg_err(err, || sift_granule_strs(gv.cast(), leaf, buf.cast())).0,
            10 => scan::sift_pg_f2scan_granule_point_strs(host_arg(gv), buf.cast(), 0, leaf, err),
            11 => scan::sift_pg_f2scan_granule_point_ints(host_arg(gv), buf.cast(), aux.cast(), 0, leaf, err),
            _ => scan::sift_pg_f2scan_chunk_open_col(host_arg(gv), leaf, &mut count, err),
        }
    };
    if st == SiftStatus::Ok { count } else { 0 }
}
pub fn sift_f2as_pg_gran_exc_payload(
    gv: &CGranuleView,
    cx: Option<&mut HostMemCtx>,
    leaf: c_int,
    at: c_int,
    len: &mut u32,
    err: &mut SiftErrBuf,
) -> *const c_char {
    let cx = cx.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let mut r_oid0: u32 = 0;
        let (st, out) =
            try_pg_in_mcxt(cx, err, || sift_granule_exc_payload(ptr::from_ref(gv).cast(), leaf, at, &raw mut r_oid0));
        if let (SiftStatus::Ok, Some(val)) = (st, out) {
            *len = r_oid0;
            val
        } else {
            ptr::null()
        }
    }
}
pub unsafe fn sift_f2as_pg_dv_mask64(
    dg: *const c_void,
    snap: *mut sift_abi::HostSnap,
    dead: &mut [u64],
    err: *mut SiftErrBuf,
) -> c_int {
    unsafe { try_pg_or(err, 0, || c_int::from(sift_dv_mask64(dg.cast(), snap, dead.as_mut_ptr()))) }
}
pub fn sift_f2as_pg_dv_granule<D>(dv: &D, g: u32) -> *const c_void {
    unsafe { sift_dv_granule(&*ptr::from_ref(dv).cast(), g).map_or(ptr::null(), |dg| ptr::from_ref(dg).cast()) }
}
pub fn sift_f2as_pg_vec_cursor_open(
    gv: &CGranuleView,
    cx: Option<&mut HostMemCtx>,
    leaf: c_int,
    vt: u32,
    cur: &mut CGranVecCursor,
    key_present: bool,
    err: &mut SiftErrBuf,
) {
    let cx = cx.map_or(ptr::null_mut(), ptr::from_mut);
    let _ = unsafe {
        try_pg_in_mcxt(cx, err, || {
            if key_present {
                sift_vec_cursor_open_key_present(ptr::from_ref(gv).cast(), leaf, ptr::from_mut(cur).cast());
            } else {
                sift_vec_cursor_open(ptr::from_ref(gv).cast(), leaf, vt as c_int, ptr::from_mut(cur).cast());
            }
        })
    };
}
pub fn sift_f2as_pg_vec_cursor_decode(
    cur: &mut CGranVecCursor,
    off: u32,
    cnt: u16,
    dst: &mut CSiftVec,
    exc_mask_out: Option<&mut *const u64>,
    has_exc_out: Option<&mut bool>,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let mut r_ptr2 = ptr::null_mut();
        let mut r_flag0: bool = Default::default();
        if scan::sift_pg_f2scan_vec_cursor_decode(
            ptr::from_mut(cur).cast(),
            ptr::from_mut(dst).cast(),
            &raw mut r_ptr2,
            &raw mut r_flag0,
            off,
            u32::from(cnt),
            err,
        ) == SiftStatus::Ok
        {
            if let Some(out) = exc_mask_out {
                *out = r_ptr2.cast();
            }
            if let Some(out) = has_exc_out {
                *out = r_flag0;
            }
        }
    }
}
pub fn sift_f2as_pg_vec_cursor_key_present(
    cur: &mut CGranVecCursor,
    off: u16,
    cnt: u16,
    bits_out: &mut [u64],
    err: &mut SiftErrBuf,
) {
    let _ = unsafe {
        try_pg_err(err, || {
            let ms = sift_vec_cursor_key_present(ptr::from_mut(cur).cast(), off, cnt, bits_out.as_mut_ptr());
            if ms != SIFT_MASK_BITS as i32 {
                let n = bits_out.len().min(SIFT_VEC_WORDS);
                bits_out[..n].fill(if ms == SIFT_MASK_ALL_ONE as i32 { u64::MAX } else { 0 });
            }
        })
    };
}
pub fn sift_f2as_pg_vec_cursor_close(cur: &mut CGranVecCursor, _err: &mut SiftErrBuf) {
    unsafe { sift_vec_cursor_close(ptr::from_mut(cur).cast()) };
}
pub fn sift_f2as_pg_array_layout_valid(
    gv: &CGranuleView,
    gl: c_int,
    lay: &mut CSiftArrayLayout,
    doc_valid: &mut [u64],
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        try_pg_or(err, false, || {
            sift_granule_array_layout_valid(ptr::from_ref(gv).cast(), gl, lay, doc_valid.as_mut_ptr())
        })
    }
}
pub fn sift_f2as_pg_l0_slab_read(
    rel: &HostRel,
    pid: u64,
    e: Option<&CSiftPartitionEntry>,
    mut l0_head: u32,
    rb: &mut *mut CSiftRowBuf,
    spec: &CSiftPartSpec,
    snap: Option<&HostSnap>,
    want: Option<&[bool]>,
    sort_rb: bool,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        if rb.is_null() {
            let (st, rb_out) = try_pg_err(err, || sift_rowbuf_new(ptr::from_ref(spec).cast()));
            let (SiftStatus::Ok, Some(new_rb)) = (st, rb_out) else {
                return false;
            };
            *rb = new_rb.cast();
        }
        if l0_head == u32::MAX {
            if let Some(entry) = e {
                let mut hr_oid0: u32 = Default::default();
                if scan::sift_pg_f2scan_part_l0_head(
                    rel.as_ptr().cast(),
                    ptr::from_ref(entry).cast_mut().cast(),
                    &raw mut hr_oid0,
                    err,
                ) != SiftStatus::Ok
                {
                    return false;
                }
                l0_head = hr_oid0;
            }
        }
        let mut ok = false;
        if let Some(want) = want {
            let read = || {
                let spec = &*ptr::from_ref(spec).cast::<sift_pg_base::abi::CSiftPartSpec>();
                ok = show_slab(rel, pid, l0_head, spec, snap, Some(want), sort_rb, &mut *(*rb).cast())?;
                Ok(())
            };
            if sift_pg_base::guard::run_ffi_ref(err, read) != SiftStatus::Ok {
                return false;
            }
        }
        ok
    }
}
pub unsafe fn sift_f2as_pg_prefetch_cols(
    rel: *mut HostRel,
    part: *const CSiftPart,
    dir: *const CGranuleDesc,
    spans: &[[u32; 2]],
    _ns: c_int,
    want: *const bool,
    want_tids: bool,
    err: *mut SiftErrBuf,
) -> u64 {
    use sift_pg_base::guard::opt_slice;
    unsafe {
        try_pg_or(err, 0, || {
            let part = &*part;
            let directory = opt_slice(dir, part.hdr().ngranules as usize);
            let want = (!want.is_null()).then(|| opt_slice(want, usize::from(part.hdr().ncols)));
            sift_f2_prefetch_cols(&*rel, part, directory, spans, want, want_tids)
        })
    }
}
pub unsafe fn sift_f2as_pg_call_gran_sink(
    fn_ptr: *const c_void,
    arg: *mut c_void,
    offer: &GranuleOffer<'_>,
    err: *mut SiftErrBuf,
) -> bool {
    if fn_ptr.is_null() {
        return false;
    }
    let mut r = expr::F2AsFilterAction {
        callback: host_arg(fn_ptr),
        context: (arg).cast(),
        filter: host_arg(offer),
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
    let mut r = expr::F2AsInvoke { callback: host_arg(f as *const ()), context: (arg).cast() };
    let _ = unsafe { sift_f2as_invoke(&mut r, err) };
}
pub fn sift_f2as_pg_cache_stats_push(st: &mut [u64; 8]) -> *mut c_void {
    unsafe {
        let prev = sift_active_cache_stats;
        sift_active_cache_stats = st.as_mut_ptr().cast();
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
    use sift_pg_f2_storage::storage::abi::consts::{SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PARTENTRY_TAIL_BACKED};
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
    tail.tail_blk = if tail.tail_backed { part.pend_del_blk } else { u32::MAX };
    tail.l0_head = part.l0_head;
    tail.pd_head = part.pd_head;
    tail.col_delta = part.col_delta;
    tail.has_col_delta = part.entry_flags & SIFT_PARTENTRY_HAS_COL_DELTA != 0;
    (entry, tail)
}
pub fn sift_f2as_pg_store_scan_open(o: &CSiftStoreScanOpts, err: &mut SiftErrBuf) -> *mut c_void {
    unsafe { try_pg_or(err, ptr::null_mut(), || sift_f2_store_scan_open(&*ptr::from_ref(o).cast()).as_ptr().cast()) }
}
pub fn sift_f2as_pg_store_scan_close(sc: &mut SiftStoreScan, err: &mut SiftErrBuf) {
    let _ = unsafe { scan::sift_pg_f2scan_f2_store_scan_close(sc.as_ptr().cast(), err) };
}
pub fn sift_f2as_pg_store_scan_next(
    sc: &mut SiftStoreScan,
    part_io: &mut *mut c_void,
    run_io: &mut *mut sift_abi::PgList,
    at_io: &mut c_int,
    b_out: &mut CF2Batch,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        loop {
            let p = *part_io;
            if !p.is_null() {
                let (st, out) = try_pg_err(err, || {
                    sift_f2_store_part_next(
                        sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()),
                        &mut *ptr::from_mut(b_out).cast(),
                    )
                });
                let (SiftStatus::Ok, Some(next_ok)) = (st, out) else {
                    return false;
                };
                if next_ok {
                    return true;
                }
            }
            let run = *run_io;
            let at = *at_io;
            if at < sift_r3_pg_list_len(run.as_ref()) {
                *part_io = sift_r3_pg_list_nth(run.as_ref(), at).as_ptr();
                *at_io = at + 1;

                continue;
            }
            *part_io = ptr::null_mut();
            let (st, nr_out) = try_pg_err(err, || {
                sift_pg_base::pg::borrow::PgRefOpt::as_ptr(sift_f2_store_scan_next_run(&mut *sc.as_ptr().cast(), false))
            });
            let (SiftStatus::Ok, Some(nr_ptr1)) = (st, nr_out) else {
                return false;
            };
            *run_io = nr_ptr1;
            if nr_ptr1.is_null() {
                return false;
            }
            *at_io = 0;
        }
    }
}

pub(super) unsafe fn init_scan_callback(
    cbr: &mut sift_pg_f2_storage::storage::store::types_scan::CMemCtxCallback,
    func: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        (&raw mut cbr.func).cast::<*mut c_void>().write(func);
        cbr.arg = arg;
        cbr.next = ptr::null_mut();
    }
}
