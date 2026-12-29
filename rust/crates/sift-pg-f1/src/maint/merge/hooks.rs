use crate::abi::bm::{SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX};
pub(crate) use crate::abi::bm::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_BYTID, SIFT_SEG_KEYED};
pub(crate) use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_mcxt_switch, sift_cpg_palloc};
use crate::common::host_out;
use crate::conn::pg::dispatch::{
    conn_fill_begin_rs, conn_stale_begin_rs, conn_stale_end_rs, conn_stale_rs, sift_conn_fill_end,
};
use crate::leaf::helpers::cpg_out;
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{
    sift_r3_dir_segs, sift_r3_mem_assert_within, sift_r3_mem_init_sub,
};
use crate::maint::MAINT_PART_KB;
use crate::maint::maintenance_hooks::{DirMutArg, RefillArg};
use crate::maint::merge::driver::{
    sift_rs_maint_mostly_dead_idx, sift_rs_maint_wbuf_share_due_idx,
};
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
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_core::sys::root::range::SiftBound;
pub(crate) unsafe fn maint_scope_fill_begin_rs(
    index: *mut HostRel,
    cx: *mut HostMemCtx,
    rows: u64,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    unsafe {
        let conn = host_out(ptr::null_mut(), |o, eb| {
            conn_fill_begin_rs(index, cx, rows, o, eb)
        })?;
        let mut sf = ptr::null_mut();
        sift_rs_scope_fill_begin(index, cx, rows, &mut sf)?;
        let fill = if !sf.is_null() {
            let rc = pg::run(|eb| pg::raw::private_relation(index.cast(), true, cx.cast(), eb))?;
            sift_scope_fill_hook(sf, conn.cast(), rc.9 as i32).cast()
        } else {
            conn.cast()
        };
        Ok((fill, sf.cast()))
    }
}
pub(crate) unsafe fn seg_spans_rs(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
    eb: &mut SiftErrBuf,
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
unsafe fn vo_spans_cb(
    seg: *mut SiftColSegmentC,
    out: *mut SbSpansC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { seg_spans_rs(seg, out, &mut *eb) }
}
unsafe fn vo_conn_cb(
    c: *mut c_void,
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { conn_stale_rs(c.cast(), &*seg, out, &mut *eb) }
}
unsafe fn vo_scope_cb(
    s: *mut c_void,
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let call = pg::raw::scope_stale(s.cast(), seg.cast(), eb);
        cpg_out(call, out, |c| c != 0)
    }
}
pub(crate) unsafe fn view_open_rs(
    index: *mut HostRel,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    cx: *mut HostMemCtx,
    out: &mut *mut RewriteViewC,
    eb: &mut SiftErrBuf,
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
    if MAINT_PART_KB.load(Ordering::Relaxed) > 0 && kc {
        let old = unsafe { sift_cpg_mcxt_switch(cx) };
        let (st, pc) = unsafe { pg::raw::dir_parts_read(index.cast(), snap.cast_mut(), eb) };
        if st == SiftStatus::Ok {
            nrec = pc.0 as i32;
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
                opt_slice(segs, nsegs.max(0) as usize),
                v,
                units,
                kc,
                cut_leaf,
                conn.cast(),
                scope.cast(),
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
        let mut eb2 = SiftErrBuf::default();
        let _ = unsafe { conn_stale_end_rs(conn, &mut eb2) };
    }
    if !scope.is_null() {
        let mut eb2 = SiftErrBuf::default();
        let _ = unsafe { pg::raw::scope_stale_end(scope, &mut eb2).0 };
    }
    if st == SiftStatus::Ok {
        *out = v;
    }
    st
}
pub(crate) unsafe fn mrg_mostly_dead_rs(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    out: &mut bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::guard::run_ffi(eb, || sift_rs_maint_mostly_dead_idx(index, e, out)) }
}
pub(crate) unsafe fn maint_buffer_request_rs(
    index: *mut HostRel,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let env = pg::worker_env();
        if !env.5 || { pg::recovery_in_progress() != 0 || pg::relpersistence(index.cast()) != 0 } {
            return SiftStatus::Ok;
        }
        let mut due = false;
        let st = crate::guard::run_ffi(eb, || sift_rs_maint_wbuf_share_due_idx(index, &mut due));
        if st != SiftStatus::Ok || !due {
            return st;
        }
        pg::raw::maint_register_worker(index.cast(), 3, eb).0
    }
}
pub(crate) unsafe extern "C" fn sift_cpg_mrg_same_leaves_cb(
    a: *const SiftColSchema,
    b: *const SiftColSchema,
    idx: *mut c_void,
) -> bool {
    let c;
    let mut eb = SiftErrBuf::default();
    unsafe {
        ({
            let (status, value) = pg::raw::cschema_same_leaves(
                a.cast_mut().cast(),
                b.cast_mut().cast(),
                idx.cast(),
                &mut eb,
            );
            c = value;
            status
        }) == SiftStatus::Ok
            && c != 0
    }
}
pub(crate) unsafe fn sift_cpg_mrg_wbuf_decoded_cb(
    idx: *mut HostRel,
    meta: *const c_void,
    seg_gen: u64,
) -> u64 {
    let c;
    let mut eb = SiftErrBuf::default();
    if unsafe {
        ({
            let (status, value) =
                pg::raw::cwbuf_decoded(idx.cast(), meta.cast_mut().cast(), seg_gen, &mut eb);
            c = value;
            status
        }) == SiftStatus::Ok
    } {
        c
    } else {
        0
    }
}
pub(crate) unsafe fn sift_cpg_mrg_spans_cb(seg: *mut SiftColSegmentC, out: *mut SbSpansC) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { seg_spans_rs(seg, out, &mut eb) };
}
pub(crate) unsafe fn sift_cpg_mrg_same_tier_cb(
    pol: *const c_void,
    e: *const SiftSegEntry,
    k: c_int,
) -> bool {
    unsafe { pg::merge_same_tier(pol.cast_mut().cast(), e.cast_mut().cast(), i64::from(k)) != 0 }
}
pub(crate) unsafe fn sift_cpg_mrg_mostly_dead_cb(idx: *mut c_void, e: *const SiftSegEntry) -> bool {
    let mut o = false;
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { mrg_mostly_dead_rs(idx.cast(), e, &mut o, &mut eb) };
    o
}
pub(crate) unsafe fn sift_cpg_mrg_rel_info(
    idx: *mut HostRel,
    cx: *mut HostMemCtx,
    out: *mut MergeRelInfoC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = MergeRelInfoC::default();
        let q = crate::leaf::helpers::maintenance_index_info(idx);
        if !q.8 {
            return SiftStatus::Ok;
        }
        let rc = crate::pg_value!(pg::raw::private_relation(idx.cast(), true, cx.cast(), eb));
        let (_, ac) = pg::raw::colk_aim_rows(idx.cast(), eb);
        let (_, sc) = pg::raw::colk_heap_sbs(idx.cast(), eb);
        let o = &mut *out;
        o.is_index = true;
        o.r = rc.1;
        o.schema = rc.2;
        o.policy = rc.3.cast_const().cast();
        o.pagg = rc.4.cast();
        o.key_cut = rc.10;
        o.ncut = rc.7 as i32;
        o.nscope = rc.8 as i32;
        o.nconn = rc.9 as i32;
        for i in 0..(o.ncut.max(0) as usize).min(SIFT_COL_CUT_MAX) {
            o.cut[i] = *rc.5.cast::<c_int>().add(i);
        }
        let scope_cols = rc.0 as usize as *const bool;
        for s in 0..(o.nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
            o.scope_leaf[s] = *rc.6.cast::<c_int>().add(s);
            o.scope_cols[s] = scope_cols.add(s * 128);
        }
        o.aim_rows = ac as u32;
        o.heap_sbs = sc;
        SiftStatus::Ok
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn report_scope(
    index: *mut HostRel,
    rel: *mut c_void,
    scope: c_int,
    rows: u64,
    cnt: u64,
    eb_sum: u64,
    ab: u64,
) -> Result<(), SiftError> {
    unsafe {
        pg::run(|eb| {
            pg::raw::scope_report(
                index.cast(),
                rel.cast(),
                i64::from(scope),
                rows,
                cnt,
                eb_sum,
                ab,
                eb,
            )
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn update_scope(
    index: *mut HostRel,
    sf: *mut c_void,
    fill: *mut c_void,
    scopes: *mut SiftSegEntry,
    nscopes: c_int,
    neu: *const SiftSegEntry,
    nneu: c_int,
    ents: *const u64,
    nents: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut stamps = SiftScopeStampsC::default();
        sift_scope_fill_stamps(sf.cast(), &mut stamps);
        sift_conn_fill_end(fill.cast());
        let ic = pg::run(|eb| {
            pg::raw::maint_inputs_read(index.cast(), scopes.cast(), i64::from(nscopes), eb)
        })?;
        let mut rf = RefillArg {
            old: ic.1.cast(),
            nold: nscopes,
            neu,
            nneu,
            ents,
            nents,
            mine: &stamps,
        };
        let mut ma = DirMutArg {
            kind: 2,
            data: (&raw mut rf).cast(),
        };
        pg::run(|eb| {
            pg::raw::directory_change(
                index.cast(),
                (&raw mut ma).cast(),
                ic.2.cast(),
                ic.3,
                i64::from(nneu),
                false,
                eb,
            )
        })
    }
}
pub(crate) unsafe fn begin_connection(
    index: *mut HostRel,
    cx: *mut HostMemCtx,
    carry: *mut c_void,
    rows: u64,
    nconn: c_int,
    scoped: bool,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut fill: *mut c_void = host_out(ptr::null_mut(), |o, eb| {
            conn_fill_begin_rs(index, cx, rows, o, eb)
        })?
        .cast();
        if scoped {
            let sf = host_out(ptr::null_mut(), |o, eb| {
                sift_rs_scope_fill_carry(index, cx, carry.cast(), o, eb)
            })?;
            fill = sift_scope_fill_hook(sf, fill.cast(), nconn).cast();
        }
        Ok(fill)
    }
}
pub(crate) unsafe fn check_memory(a: *mut c_void, b: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        if !a.is_null() {
            host_result!(sift_r3_mem_assert_within(a.cast()))?;
        }
        if !b.is_null() {
            host_result!(sift_r3_mem_assert_within(b.cast()))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn allocate_trackers(
    cx: *mut HostMemCtx,
    icx: *mut HostMemCtx,
    wcx: *mut HostMemCtx,
    budget: usize,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    unsafe {
        let sz = size_of::<crate::abi::bm::SiftMemTrackerC>();
        let m1 = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_palloc(ptr::null_mut(), sz, true, o, eb)
        })?;
        let m2 = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_palloc(ptr::null_mut(), sz, true, o, eb)
        })?;
        let m3 = host_out(ptr::null_mut(), |o, eb| {
            sift_cpg_palloc(ptr::null_mut(), sz, true, o, eb)
        })?;
        host_result!(sift_r3_mem_init_sub(
            m1.cast(),
            c"col_merge".as_ptr(),
            cx,
            budget
        ))?;
        host_result!(sift_r3_mem_init_sub(
            m2.cast(),
            c"col_merge_inputs".as_ptr(),
            icx,
            budget * 2 / 5
        ))?;
        pg::parent(m2.cast(), m1.cast());
        host_result!(sift_r3_mem_init_sub(
            m3.cast(),
            c"col_merge_window".as_ptr(),
            wcx,
            budget / 5
        ))?;
        Ok((m2, m3))
    }
}
