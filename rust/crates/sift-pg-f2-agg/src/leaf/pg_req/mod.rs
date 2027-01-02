pub(crate) mod scan;
use crate::scan::batch::bridge::CF2AggPart;
use crate::scan::layout::OrderedScan;
use crate::scan::layout::ScanState;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub use sift_pg_f2_storage::host::ScanRelationFields;
pub(crate) mod expr;
mod expr_host;
pub(crate) use expr_host::*;
#[cfg(feature = "testing")]
fn f2as_visit_ids() -> &'static [usize; 14] {
    static IDS: std::sync::OnceLock<[usize; 14]> = std::sync::OnceLock::new();
    IDS.get_or_init(|| {
        const SPECS: [(&[u8], &[u8]); 14] = [
            (b"col.scan.schedule", b"agg_scan_plan_stream.visits"),
            (b"col.scan.schedule", b"agg_scan_morsel_stream.visits"),
            (b"table.delta.coverage", b"agg_morsel_set_cdview.visits"),
            (b"col.scan.schedule", b"agg_scan_plan.visits"),
            (b"col.scan.schedule", b"agg_scan_morsel_begin.visits"),
            (b"col.journal.lookup.mvcc", b"mvcc_check_cached.visits"),
            (b"col.scan.ordered", b"ord_cur_sort.visits"),
            (b"col.scan.ordered", b"order_inputs.visits"),
            (b"col.scan.ordered", b"sort_begin.visits"),
            (b"col.scan.ordered", b"sort_row.visits"),
            (b"agg.projection.merge", b"open_stream.visits"),
            (b"agg.projection.merge", b"open_streams.visits"),
            (b"col.scan.schedule", b"add_part_units.visits"),
            (b"col.scan.schedule", b"f2_store_par_plan.visits"),
        ];
        let (phases, resources) = (sift_pg_base::pg::bounds::phases(), sift_pg_base::pg::bounds::resources());
        let mut out = [usize::MAX; 14];
        for (i, res) in resources.iter().enumerate() {
            let Some(rid) = res.id.get().map(core::ffi::CStr::to_bytes) else { continue };
            let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(core::ffi::CStr::to_bytes) else {
                continue;
            };
            for (k, &(wp, wr)) in SPECS.iter().enumerate() {
                if p == wp && rid == wr {
                    out[k] = i;
                }
            }
        }
        out
    })
}
pub(crate) fn sift_f2as_pg_phase(which: c_int) {
    #[cfg(feature = "testing")]
    if let Ok(idx) = usize::try_from(which)
        && let Some(&id) = f2as_visit_ids().get(idx)
        && id < 4096
    {
        unsafe {
            sift_pg_base::pg::bounds::sift_backend_visits[id] =
                sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = which;
}
unsafe extern "C" fn f2as_ord_sink_cb(a: *mut u8, b: *const crate::leaf::pg::CF2Batch) {
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| crate::scan::ord_cursor::sift_r3_rs_ord_sink(a.cast(), b, eb))
    };
}
pub(crate) unsafe extern "C" fn f2as_arms_consume_cb(c: *mut u8, arm: c_int, m: *const u64, na: u16) {
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::source::scan_arms::sift_r3_rs_arms_consume(c.cast(), arm, m, na, eb)
        })
    };
}
unsafe extern "C" fn f2as_arms_sink_cb(a: *mut u8, b: Option<&crate::leaf::pg::CF2Batch>) {
    let Some(b) = b else { return };
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| crate::source::scan_arms::sift_r3_rs_arms_sink(a.cast(), b, eb))
    };
}
pub(crate) unsafe extern "C" fn f2as_arms_mask_cb(c: *mut u8, arm: c_int, l: *const u64, o: *mut u64) -> u16 {
    let mut r = 0u16;
    unsafe {
        sift_pg_base::pg::frame::global::call(|eb| {
            crate::source::scan_arms::sift_r3_rs_arms_mask(c.cast(), arm, l, o, &mut r, eb)
        })
    };
    r
}
unsafe extern "C" fn f2as_hybrid_sink_cb(a: *mut u8, b: *const u8) {
    unsafe { sift_r3_rs_cb_dispatch(1, a.cast(), b.cast_mut().cast(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_store_unit_cb(a: *mut u8, st: *mut u8, e: *const u8, tv: *const u8, _v: u64, d: *const u8) {
    unsafe { sift_r3_rs_cb_dispatch(2, a.cast(), st.cast(), e.cast_mut().cast(), tv.cast_mut().cast(), d as u64) };
}
unsafe extern "C" fn f2as_ord_release_cb(a: *mut u8) {
    unsafe { sift_r3_rs_cb_dispatch(3, a.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_pin_slot_cb(a: *mut u8) {
    unsafe { sift_r3_rs_cb_dispatch(4, a.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), 0) };
}
unsafe extern "C" fn f2as_sort_put_key_cb(s: *mut u8, k: u64) {
    unsafe { sift_r3_rs_cb_dispatch(6, s.cast(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), k) };
}
unsafe extern "C" fn f2as_key_leaf_cb(
    idx: Option<&sift_abi::HostRel>,
    att: c_int,
    k: *const core::ffi::c_char,
    len: c_int,
) -> c_int {
    let Some(idx) = idx else { return -1 };
    unsafe {
        let rel = sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(idx.as_ptr());
        sift_pg_f2_storage::storage::root::rel::rel::sift_f2_key_leaf(rel, att, k, len)
    }
}
unsafe extern "C" fn f2as_ord_row_qcmp(a: *const u8, b: *const u8, arg: *mut u8) -> c_int {
    unsafe { crate::scan::ord_cursor::ord_row_cmp(arg.cast(), a.cast(), b.cast()) }
}
extern "C" fn f2as_vm_trusted_cb(arg: Option<&mut crate::scan::batch::bridge::CF2AggCtx>) -> bool {
    let Some(c) = arg else { return false };
    core::sync::atomic::fence(core::sync::atomic::Ordering::Acquire);
    let untrusted = unsafe {
        let mvcc = !c.snap.is_null()
            && (*c.snap.cast::<sift_pg_sys::pg::SnapshotData>()).snapshot_type
                == sift_pg_sys::pg::SnapshotType::SNAPSHOT_MVCC;
        !mvcc
            || sift_pg_f2_storage::manifest::fm_entry::sift_vis_f2_manifest_now(&*c.index) != (*c.plan).manifest_version
    };
    c.vm_untrusted |= untrusted;
    !c.vm_untrusted
}
#[inline]
pub(crate) fn cbs_main() -> [*mut c_void; 10] {
    [
        f2as_ord_sink_cb as *const () as *mut c_void,
        f2as_arms_sink_cb as *const () as *mut c_void,
        crate::leaf::trampolines::sift_f2_agg_sink as *const () as *mut c_void,
        crate::preagg::core::granule::sift_agg_preagg_try_granule as *const () as *mut c_void,
        f2as_hybrid_sink_cb as *const () as *mut c_void,
        f2as_store_unit_cb as *const () as *mut c_void,
        f2as_ord_release_cb as *const () as *mut c_void,
        f2as_pin_slot_cb as *const () as *mut c_void,
        f2as_key_leaf_cb as *const () as *mut c_void,
        f2as_sort_put_key_cb as *const () as *mut c_void,
    ]
}
pub(crate) fn cbs_main2() -> [*mut c_void; 2] {
    [f2as_vm_trusted_cb as *const () as *mut c_void, f2as_ord_row_qcmp as *const () as *mut c_void]
}
pub(crate) fn cbs_ext() -> expr::F2AsCosts {
    let mut r = expr::F2AsCosts { ..Default::default() };
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_f2as_costs(&mut r, &mut eb) };
    r
}
#[inline]
pub(crate) unsafe fn try_pg_err<T, F: FnOnce() -> T>(err: *mut SiftErrBuf, f: F) -> (SiftStatus, Option<T>) {
    let mut out = None;
    let status = unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            out = Some(f());
        })
    };
    (status, out)
}
#[inline]
pub(crate) unsafe fn try_pg_or<T, F: FnOnce() -> T>(err: *mut SiftErrBuf, default: T, f: F) -> T {
    unsafe { sift_pg_base::pg::pg_try_eb_or(err, default, f).1 }
}
#[inline]
pub(crate) unsafe fn try_pg_in_mcxt<T, F: FnOnce() -> T>(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
    f: F,
) -> (SiftStatus, Option<T>) {
    unsafe {
        let _mcxt = (!cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(cx));
        try_pg_err(err, f)
    }
}
#[inline]
fn target_mcxt(cx: Option<&HostMemCtx>) -> *mut HostMemCtx {
    cx.map_or_else(|| sift_pg_base::pg::mcxt_current(), HostMemCtx::as_ptr)
}
pub(crate) unsafe fn f2_palloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool, err: *mut SiftErrBuf) -> *mut c_void {
    let sz = bytes.max(1);
    unsafe {
        try_pg_or(err, ptr::null_mut(), || {
            let t = target_mcxt(cx.as_ref());
            if zero {
                sift_pg_base::pg::server::MemoryContextAllocZero(t, sz)
            } else {
                sift_pg_base::pg::server::MemoryContextAlloc(t, sz)
            }
            .cast()
        })
    }
}
pub(crate) unsafe fn f2_palloc_aligned(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    flags: u32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        try_pg_or(err, ptr::null_mut(), || {
            sift_pg_base::pg::server::MemoryContextAllocAligned(
                target_mcxt(cx.as_ref()),
                bytes.max(1),
                align,
                flags as c_int,
            )
            .cast()
        })
    }
}
pub(crate) fn f2_cur_mcxt() -> *mut HostMemCtx {
    // SAFETY: Called on a PostgreSQL backend thread.
    sift_pg_base::pg::mcxt_current()
}
pub(crate) unsafe fn f2_mcxt_create(
    kind: i32,
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut context = ptr::null_mut();
    let _ = unsafe {
        match kind {
            0 => crate::leaf::pg_req::scan::sift_pg_f2scan_mem_allocset_create(
                parent.cast(),
                name.as_ptr().cast_mut(),
                &mut context,
                err,
            ),
            1 => crate::leaf::pg_req::scan::sift_pg_f2scan_mem_allocset_exact_create(
                parent.cast(),
                name.as_ptr().cast_mut(),
                &mut context,
                err,
            ),
            _ => match sift_pg_base::pg::mcxt::mcxt_create_small(parent, name) {
                Ok(cx) => {
                    context = cx.cast();
                    SiftStatus::Ok
                }
                Err(e) => sift_pg_base::guard::write_error(err, &e),
            },
        }
    };
    context.cast()
}
#[inline]
pub(crate) unsafe fn f2_rel_open(kind: i32, oid: u32, lock: i32, err: *mut SiftErrBuf) -> *mut HostRel {
    unsafe {
        try_pg_or(err, ptr::null_mut(), || match kind {
            0 => sift_pg_base::pg::server::relation_open(oid, lock as c_int),
            1 => sift_pg_base::pg::server::index_open(oid, lock as c_int),
            _ => sift_pg_base::pg::server::table_open(oid, lock as c_int),
        })
    }
}
#[inline]
pub(crate) unsafe fn f2_rel_close(kind: i32, rel: *mut HostRel, lock: i32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || match kind {
            0 => sift_pg_base::pg::externs::relation_close(rel, lock as c_int),
            1 => sift_pg_base::pg::externs::index_close(rel, lock as c_int),
            _ => sift_pg_base::pg::externs::table_close(rel, lock as c_int),
        })
    }
}
#[inline]
pub unsafe fn f2_rel_fields(
    rel: *mut HostRel,
    with_blks: bool,
    err: *mut SiftErrBuf,
) -> (SiftStatus, ScanRelationFields) {
    let mut fields = ScanRelationFields::default();
    let st = unsafe {
        crate::leaf::pg_req::scan::sift_pg_f2scan_relation_get_descr(
            rel.cast(),
            &mut fields.descriptor,
            (&raw mut fields.predicate).cast(),
            &mut fields.name,
            &mut fields.options,
            (&raw mut fields.keys).cast(),
            with_blks,
            &mut fields.oid,
            &mut fields.heap_oid,
            &mut fields.pages,
            &mut fields.visible_pages,
            &mut fields.blocks,
            &mut fields.kind,
            err,
        )
    };
    (st, fields)
}
#[inline]
pub(crate) unsafe fn f2_attr_info(
    td: *mut sift_abi::PgTupleDesc,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> (SiftStatus, expr::F2AsAttrInfo) {
    let mut r = expr::F2AsAttrInfo { ..Default::default() };
    r.index = idx;
    r.descriptor = td.cast();
    let st = unsafe { sift_f2as_attr_info(&mut r, err) };
    (st, r)
}
#[inline]
pub(crate) unsafe fn f2_type_oid(sub: i32, u0: u32, p0: *mut c_void, err: *mut SiftErrBuf) -> u32 {
    let mut r = expr::F2AsTypeOid { ..Default::default() };
    r.kind = sub;
    r.oid = u0;
    r.node = p0.cast();
    let _ = unsafe { sift_f2as_type_oid(&mut r, err) };
    r.result
}
#[inline]
pub(crate) unsafe fn f2_op_strat(opno: u32, opf: u32, err: *mut SiftErrBuf) -> c_int {
    let mut r = expr::F2AsStrategy { ..Default::default() };
    r.operator = opno;
    r.family = opf;
    let _ = unsafe { sift_f2as_strategy(&mut r, err) };
    r.strategy
}
#[inline]
pub(crate) unsafe fn f2_cat_name(sub: i32, u0: u32, i2: c_int, p0: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut r = expr::F2AsCatalogName { ..Default::default() };
    r.kind = sub;
    r.oid = u0;
    r.number = i2;
    r.input = p0.cast();
    let _ = unsafe { sift_f2as_catalog_name(&mut r, err) };
    r.result.cast()
}
#[inline]
pub(crate) unsafe fn f2_open_relation_with<T>(
    oid: u32,
    open: unsafe fn(*mut sift_abi::HostRel, *mut *mut T, *mut SiftErrBuf) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> Option<(*mut c_void, *mut c_void)> {
    unsafe {
        let rel = f2_rel_open(0, oid, 1, err);
        if rel.is_null() {
            return None;
        }
        let mut result = ptr::null_mut();
        let st = open(rel.cast(), &mut result, err);
        if st != SiftStatus::Ok {
            return None;
        }
        Some((rel.cast(), result.cast()))
    }
}
#[inline]
pub(crate) unsafe fn f2_err_msg(code: i32, msg: &std::ffi::CStr, err: *mut SiftErrBuf) -> SiftStatus {
    let mut er =
        expr::F2AsRaiseError { code: code, message: crate::common::host_arg(msg.as_ptr()), ..Default::default() };
    unsafe { sift_f2as_raise_error(&mut er, err) }
}
pub(crate) unsafe fn f2_pstrdup(cx: *mut sift_abi::HostMemCtx, s: *const c_void, err: *mut SiftErrBuf) -> *mut c_void {
    unsafe {
        try_pg_or(err, ptr::null_mut(), || {
            sift_pg_base::pg::externs::MemoryContextStrdup(target_mcxt(cx.as_ref()), s.cast()).cast()
        })
    }
}
pub unsafe fn sift_r3_rs_cb_dispatch(id: u32, a: *mut u8, b: *mut u8, c: *mut u8, d: *mut u8, u: u64) {
    unsafe {
        match id {
            0 => crate::proj::host::f2as_excl_rest_sink_rs(a.cast(), b.cast()),
            1 => crate::preagg::ord::f2as_hybrid_sink_rs(&mut *a.cast(), &*b.cast()),
            2 => crate::proj::host::f2as_excl_store_unit_rs(
                a.cast(),
                b.cast(),
                c.cast(),
                d.cast(),
                core::ptr::with_exposed_provenance(u as usize),
            ),
            3 => crate::preagg::ord::f2as_ord_release_rs(&mut *a.cast::<OrderedScan>()),
            4 => crate::preagg::ord::f2as_pin_slot_release_rs(&mut *a.cast::<CF2AggPart>()),
            6 => crate::preagg::ord::f2as_sort_put_key_rs(ScanState::of(&*a.cast()), u),
            7 => crate::proj::qual_store::f2as_proj_pick_cb_rs(a.cast()),
            8 => crate::proj::qual_store::f2as_proj_src_cb_rs(a.cast()),
            _ => {}
        }
    }
}
pub(crate) fn staged_deletions(
    rel: &sift_abi::HostRel,
    snap: Option<&sift_abi::HostSnap>,
    err: &mut SiftErrBuf,
) -> Option<(i32, *mut c_void)> {
    let mut rows = ptr::null_mut();
    let mut count = 0;
    let status = unsafe {
        crate::leaf::pg_req::scan::sift_pg_f2scan_stage_dead(
            rel.as_ptr(),
            &mut rows,
            snap.map_or(ptr::null_mut(), sift_abi::HostSnap::as_ptr),
            &mut count,
            err,
        )
    };
    (status == SiftStatus::Ok).then_some((count, rows.cast()))
}
