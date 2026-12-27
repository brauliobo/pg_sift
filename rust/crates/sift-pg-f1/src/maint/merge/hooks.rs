use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::abi::bm::{SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc};
use crate::conn::pg::dispatch::conn_fill_begin_rs;
use crate::conn::pg::dispatch::conn_stale_begin_rs;
use crate::conn::pg::dispatch::conn_stale_end_rs;
use crate::conn::pg::dispatch::conn_stale_rs;
use crate::conn::pg::dispatch::sift_conn_fill_end;

use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::maint::maint_part_kb;
use crate::maint::maintenance_hooks::{DirMutArg, RefillArg};
use crate::maint::merge::driver::sift_rs_maint_mostly_dead_idx;
use crate::maint::merge::driver::sift_rs_maint_wbuf_read_due_idx;
use crate::maint::merge::driver::sift_rs_maint_wbuf_share_due_idx;
use crate::maint::merge::exec::MergeRelInfoC;
use crate::maint::merge::orch::sift_rs_maint_view_open_segs;
use crate::maint::orch::sift_rs_maint_keycut_spans;
use crate::maint::pick::SbSpansC;
use crate::maint::pick_orch::RewriteViewC;
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::{
    sift_rs_scope_fill_begin, sift_rs_scope_fill_carry, sift_scope_fill_hook,
    sift_scope_fill_stamps,
};
use crate::seg::SiftColSegmentC;
use crate::seg::pagg_super_exports::sift_rs_cseg_sb_spans;
use crate::table::col::api::SiftColSchema;
use sift_pg_core::sys::root::range::SiftBound;

pub(crate) use crate::abi::bm::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_BYTID, SIFT_SEG_KEYED};
pub(crate) use crate::abi::consts::SIFT_SEG_SCOPE;

pub(crate) unsafe fn maint_scope_fill_begin_rs(
    index: *mut HostRel,
    cx: *mut HostMemCtx,
    rows: u64,
    sf_out: *mut *mut c_void,
    fill_out: *mut *mut c_void,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut conn = ptr::null_mut();
    crate::try_status!(unsafe { conn_fill_begin_rs(index, cx, rows, &mut conn, eb) });
    let mut sf = ptr::null_mut();
    crate::try_status!(unsafe {
        crate::guard::run_ffi(eb, || sift_rs_scope_fill_begin(index, cx, rows, &mut sf))
    });
    unsafe { *sf_out = sf.cast() };
    if !sf.is_null() {
        let rc = crate::pg_value!(unsafe {
            pg::raw::private_relation(index.cast(), true, cx.cast(), eb)
        });
        let nconn = rc.9 as c_int;
        let hook = unsafe { sift_scope_fill_hook(sf, conn.cast(), nconn) };
        unsafe { *fill_out = hook.cast() };
    } else {
        unsafe { *fill_out = conn.cast() };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn seg_spans_rs(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let idx = unsafe { (*seg).index };
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(idx) };
    if !(q.8 && q.9) {
        let mut r = ptr::null();
        let mut n = 0u32;
        let st =
            unsafe { crate::guard::run_ffi(eb, || sift_rs_cseg_sb_spans(seg, &mut r, &mut n)) };
        if st == SiftStatus::Ok {
            let e = unsafe { &(*seg).entry };
            let keyed = (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED;
            let by_tid = keyed && (e.flags & SIFT_SEG_BYTID) != 0;
            unsafe {
                *out = SbSpansC {
                    r: r,
                    n,
                    by_tid,
                    _pad0: 0,
                    _pad1: [0; 7],
                };
            }
        }
        return st;
    }
    let cur = unsafe { sift_cpg_mcxt_current() };
    unsafe { sift_rs_maint_keycut_spans(seg, cur, out) };
    SiftStatus::Ok
}

unsafe extern "C" fn vo_spans_cb(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { seg_spans_rs(seg, out, eb) }
}

unsafe extern "C" fn vo_conn_cb(
    c: *mut c_void,
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { conn_stale_rs(c.cast(), seg, out, eb) }
}

unsafe extern "C" fn vo_scope_cb(
    s: *mut c_void,
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let call = unsafe { pg::raw::scope_stale(s, seg.cast(), eb) };
    // SAFETY: valid out pointer.
    unsafe { cpg_out(call, out, |c| c != 0) }
}

pub(crate) unsafe fn view_open_rs(
    index: *mut HostRel,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    cx: *mut HostMemCtx,
    out: *mut *mut RewriteViewC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut raw = ptr::null_mut();
    crate::try_status!(unsafe {
        sift_cpg_palloc(cx, size_of::<RewriteViewC>(), true, &mut raw, eb)
    });
    let v = raw.cast::<RewriteViewC>();
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs(snap.cast(), &mut nsegs) };
    let room = nsegs.max(1) as usize;
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(index) };
    let kc = q.8 && q.9;
    let mut conn = ptr::null_mut();
    let st = unsafe { conn_stale_begin_rs(index, cx, &mut conn, eb) };
    sift_pg_base::try_status!(st);
    let sc_c = crate::pg_value!(unsafe { pg::raw::scope_stale_begin(index.cast(), cx.cast(), eb) });
    let scope = sc_c;
    macro_rules! alloc_z {
        ($ty:ty, $n:expr) => {{
            let mut p = ptr::null_mut();
            crate::try_status!(unsafe {
                sift_cpg_palloc(cx, ($n) * size_of::<$ty>(), true, &mut p, eb)
            });
            p.cast::<$ty>()
        }};
    }
    let vr = unsafe { &mut *v };
    vr.imm = alloc_z!(SiftSegEntry, room);
    vr.seg = alloc_z!(*mut SiftColSegmentC, room);
    vr.span = alloc_z!(SbSpansC, room);
    vr.over = alloc_z!(bool, room);
    vr.stale = alloc_z!(bool, room);
    vr.kover = alloc_z!(bool, room);
    vr.klo = alloc_z!(i64, room);
    vr.khi = alloc_z!(i64, room);
    vr.part = alloc_z!(c_int, room);
    for i in 0..room {
        unsafe { *vr.part.add(i) = -1 };
    }
    let units = alloc_z!(u32, room);
    let (mut entries, mut part, mut nrec) = (ptr::null_mut(), ptr::null_mut(), 0);
    if maint_part_kb.load(Ordering::Relaxed) > 0 && kc {
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let (st, pc) = unsafe { pg::raw::dir_parts_read(index.cast(), snap.cast_mut(), eb) };
        if st == SiftStatus::Ok {
            nrec = pc.0 as c_int;
            entries = pc.1;
            part = pc.2;
            vr.lo = alloc_z!(SiftBound, nrec.max(1) as usize);
        }
        unsafe { sift_cpg_mcxt_switch(old) };
        sift_pg_base::try_status!(st);
    }
    let mut cut_leaf = 0;
    if kc {
        let (_, rc) =
            unsafe { pg::raw::private_relation(index.cast(), false, core::ptr::null_mut(), eb) };
        cut_leaf = unsafe { *rc.5.cast::<c_int>() };
    }
    let st = unsafe {
        crate::guard::run_ffi(eb, || {
            sift_rs_maint_view_open_segs(
                index,
                cx,
                segs,
                nsegs,
                v,
                units,
                kc,
                cut_leaf,
                conn.cast(),
                scope,
                vo_spans_cb,
                vo_conn_cb,
                vo_scope_cb,
                entries.cast(),
                part.cast(),
                nrec,
            )
        })
    };
    if !conn.is_null() {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { conn_stale_end_rs(conn, &mut eb2) };
    }
    if !scope.is_null() {
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = unsafe { pg::raw::scope_stale_end(scope, &mut eb2).0 };
    }
    if st == SiftStatus::Ok {
        unsafe { *out = v };
    }
    st
}

// ---- `sift_cpg_mrg_*` drop-in replacements ----

pub(crate) unsafe fn mrg_mostly_dead_rs(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    out: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(eb, || sift_rs_maint_mostly_dead_idx(index, e, out)) }
}

pub(crate) unsafe fn maint_wbuf_read_due_rs(
    index: *mut HostRel,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_maint_wbuf_read_due_idx(index, out) }
}

pub(crate) unsafe fn maint_buffer_request_rs(
    index: *mut HostRel,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let env = unsafe { pg::worker_env() };

    if !env.5 || unsafe { pg::recovery_in_progress() != 0 || pg::relpersistence(index.cast()) != 0 }
    {
        return SiftStatus::Ok;
    }
    let mut due = false;
    let st =
        unsafe { crate::guard::run_ffi(eb, || sift_rs_maint_wbuf_share_due_idx(index, &mut due)) };
    if st != SiftStatus::Ok || !due {
        return st;
    }

    unsafe { pg::raw::maint_register_worker(index.cast(), 3, eb).0 }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_same_leaves_cb(
    a: *const SiftColSchema,
    b: *const SiftColSchema,
    idx: *mut c_void,
) -> bool {
    let c;
    let mut eb = SiftErrBuf::zeroed();
    unsafe {
        ({
            let (status, value) = pg::raw::cschema_same_leaves(
                a.cast_mut().cast(),
                b.cast_mut().cast(),
                idx,
                &mut eb,
            );
            c = value;
            status
        }) == SiftStatus::Ok
            && c != 0
    }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_wbuf_decoded_cb(
    idx: *mut HostRel,
    meta: *const c_void,
    seg_gen: u64,
) -> u64 {
    let c;
    let mut eb = SiftErrBuf::zeroed();
    if unsafe {
        ({
            let (status, value) =
                pg::raw::cwbuf_decoded(idx.cast(), meta.cast_mut(), seg_gen, &mut eb);
            c = value;
            status
        }) == SiftStatus::Ok
    } {
        c
    } else {
        0
    }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_spans_cb(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { seg_spans_rs(seg, out, &mut eb) };
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_same_tier_cb(
    pol: *const c_void,
    e: *const SiftSegEntry,
    k: c_int,
) -> bool {
    unsafe { pg::merge_same_tier(pol.cast_mut(), e.cast_mut().cast(), i64::from(k)) != 0 }
}

pub(crate) unsafe extern "C" fn sift_cpg_mrg_mostly_dead_cb(
    idx: *mut c_void,
    e: *const SiftSegEntry,
) -> bool {
    let mut o = false;
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { mrg_mostly_dead_rs(idx.cast(), e, &mut o, &mut eb) };
    o
}

pub(crate) unsafe fn sift_cpg_mrg_rel_info(
    idx: *mut HostRel,
    cx: *mut HostMemCtx,
    out: *mut MergeRelInfoC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *out = MergeRelInfoC::default() };
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(idx) };
    if !q.8 {
        return SiftStatus::Ok;
    }
    let rc =
        crate::pg_value!(unsafe { pg::raw::private_relation(idx.cast(), true, cx.cast(), eb) });
    let (_, ac) = unsafe { pg::raw::colk_aim_rows(idx.cast(), eb) };
    let (_, sc) = unsafe { pg::raw::colk_heap_sbs(idx.cast(), eb) };
    let o = unsafe { &mut *out };
    o.is_index = true;
    o.r = rc.1;
    o.schema = rc.2;
    o.policy = rc.3;
    o.pagg = rc.4.cast();
    o.key_cut = rc.10;
    o.ncut = rc.7 as c_int;
    o.nscope = rc.8 as c_int;
    o.nconn = rc.9 as c_int;
    for i in 0..(o.ncut.max(0) as usize).min(SIFT_COL_CUT_MAX) {
        o.cut[i] = unsafe { *rc.5.cast::<c_int>().add(i) };
    }
    let scope_cols = rc.0 as usize as *const bool;
    for s in 0..(o.nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
        o.scope_leaf[s] = unsafe { *rc.6.cast::<c_int>().add(s) };
        o.scope_cols[s] = unsafe { scope_cols.add(s * 128) };
    }
    o.aim_rows = ac as u32;
    o.heap_sbs = sc;
    SiftStatus::Ok
}

crate::col::maintenance_request!(BeginScope { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, value0: u64 } |cr, eb| unsafe {
    maint_scope_fill_begin_rs(
        cr.arg0.cast(),
        cr.arg1.cast(),
        cr.value0,
        &mut cr.arg3,
        &mut cr.arg2,
        eb,
    )
});
crate::col::maintenance_request!(CloseScope { number0: i64, number1: i64, arg0: *mut c_void, arg1: *mut c_void } |cr, _err| {
    cr.number1 = i64::from(unsafe {
        crate::scope::fill::sift_scope_cut(cr.arg0, cr.number0 as c_int, cr.arg1.cast())
    });
    SiftStatus::Ok
});
crate::col::maintenance_request!(ReportScope { number0: i64, arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64, value2: u64, value3: u64 } |cr, eb| {
    unsafe {
        pg::raw::scope_report(
            cr.arg0, cr.arg1, cr.number0, cr.value0, cr.value1, cr.value2, cr.value3, eb,
        )
    }
    .0
});
crate::col::maintenance_request!(UpdateScope { number0: i64, number1: i64, number2: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void } |cr, eb| {
    let mut stamps = SiftScopeStampsC::default();
    unsafe {
        sift_scope_fill_stamps(cr.arg1.cast(), &mut stamps);
        sift_conn_fill_end(cr.arg2.cast());
    }
    let ic =
        crate::pg_value!(unsafe { pg::raw::maint_inputs_read(cr.arg0, cr.arg3, cr.number0, eb) });
    let mut rf = RefillArg {
        old: ic.1.cast(),
        nold: cr.number0 as c_int,
        neu: cr.arg4.cast(),
        nneu: cr.number1 as c_int,
        ents: cr.arg5.cast(),
        nents: cr.number2 as c_int,
        mine: &stamps,
    };
    let mut ma = DirMutArg {
        kind: 2,
        data: (&raw mut rf).cast(),
    };
    unsafe {
        pg::raw::directory_change(
            cr.arg0,
            (&raw mut ma).cast(),
            ic.2,
            ic.3,
            cr.number1,
            false,
            eb,
        )
    }
    .0
});
crate::col::maintenance_request!(PaceWorker { arg0: *mut c_void } |cr, eb| unsafe { pg::raw::wt_pace_worker(cr.arg0, eb) }.0);
crate::col::maintenance_request!(BeginConnection { flag0: bool, number0: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, value0: u64 } |cr, eb| {
    let mut fill = ptr::null_mut();
    crate::try_status!(unsafe {
        conn_fill_begin_rs(cr.arg0.cast(), cr.arg1.cast(), cr.value0, &mut fill, eb)
    });
    if cr.flag0 {
        let mut sf = ptr::null_mut();
        crate::try_status!(unsafe {
            sift_rs_scope_fill_carry(cr.arg0.cast(), cr.arg1.cast(), cr.arg2.cast(), &mut sf, eb)
        });
        fill = unsafe { sift_scope_fill_hook(sf, fill.cast(), cr.number0 as c_int) };
    }
    cr.arg3 = fill.cast();
    SiftStatus::Ok
});
crate::col::maintenance_request!(EndConnection { arg0: *mut c_void } |cr, _err| {
    unsafe { sift_conn_fill_end(cr.arg0.cast()) };
    SiftStatus::Ok
});
#[cfg(feature = "testing")]
crate::col::maintenance_request!(TestInvalidation { arg0: *mut c_void } |cr, eb| unsafe { pg::raw::test_inval(cr.arg0, eb) }.0);
#[cfg(feature = "testing")]
crate::col::maintenance_request!(
    MergeGate {
        flag0: bool,
        number0: i64
    } | cr,
    eb | match cr.number0 {
        1 => unsafe { pg::raw::merge_panic(eb) }.0,
        2 => unsafe { pg::raw::refresh_gate(cr.flag0, eb) }.0,
        _ => unsafe { pg::raw::rollup_gate(eb) }.0,
    }
);
crate::col::maintenance_request!(CheckMemory { arg0: *mut c_void, arg1: *mut c_void } |cr, eb| {
    if !cr.arg0.is_null() {
        crate::try_status!(unsafe { sift_r3_mem_assert_within(cr.arg0.cast(), eb) });
    }
    if !cr.arg1.is_null() {
        return unsafe { sift_r3_mem_assert_within(cr.arg1.cast(), eb) };
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(ReadInputs { number0: i64, arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |cr, eb| {
    let (st, ic) = unsafe { pg::raw::maint_inputs_read(cr.arg0, cr.arg1, cr.number0, eb) };
    if st == SiftStatus::Ok {
        cr.value0 = ic.0;
    }
    st
});
crate::col::maintenance_request!(ReadSegments { number0: i64, arg0: *mut c_void, arg1: *mut c_void } |cr, _err| {
    let mut nsegs = 0;
    let segs = unsafe { sift_r3_dir_segs(cr.arg0, &mut nsegs) };
    cr.arg1 = segs.cast();
    cr.number0 = i64::from(nsegs);
    SiftStatus::Ok
});
crate::col::maintenance_request!(AllocateTrackers { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, value0: u64 } |cr, eb| {
    let (mut m1, mut m2, mut m3) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let sz = size_of::<crate::abi::bm::SiftMemTrackerC>();
    for dst in [&mut m1, &mut m2, &mut m3] {
        crate::try_status!(unsafe { sift_cpg_palloc(ptr::null_mut(), sz, true, dst, eb) });
    }
    let b = cr.value0 as usize;
    crate::try_status!(unsafe {
        sift_r3_mem_init_sub(m1.cast(), c"col_merge".as_ptr(), cr.arg0.cast(), b, eb)
    });
    crate::try_status!(unsafe {
        sift_r3_mem_init_sub(
            m2.cast(),
            c"col_merge_inputs".as_ptr(),
            cr.arg1.cast(),
            b * 2 / 5,
            eb,
        )
    });
    unsafe { pg::parent(m2, m1) };
    crate::try_status!(unsafe {
        sift_r3_mem_init_sub(
            m3.cast(),
            c"col_merge_window".as_ptr(),
            cr.arg2.cast(),
            b / 5,
            eb,
        )
    });
    cr.arg3 = m2;
    cr.arg4 = m3;
    SiftStatus::Ok
});
