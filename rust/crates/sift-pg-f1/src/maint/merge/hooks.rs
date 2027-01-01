use crate::abi::bm::{SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX};
pub(crate) use crate::abi::bm::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_BYTID, SIFT_SEG_KEYED};
pub(crate) use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{sift_cpg_mcxt_current, sift_cpg_palloc};
use crate::common::host_out;
use crate::conn::pg::dispatch::{StaleParents, conn_fill_begin_rs, sift_conn_fill_end};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::{pg_mem_assert_within, pg_mem_init_sub};
use crate::maint::MAINT_PART_KB;
use crate::maint::maintenance_hooks::{DirMutArg, RefillArg};
use crate::maint::merge::driver::{sift_rs_maint_mostly_dead_idx, sift_rs_maint_wbuf_share_due_idx};
use crate::maint::merge::exec::MergeRelInfoC;
use crate::maint::merge::orch::sift_rs_maint_view_open_segs;
use crate::maint::orch::sift_rs_maint_keycut_spans;
use crate::maint::pick::SbSpansC;
use crate::maint::pick_orch::RewriteViewC;
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::ScopeFillState;
use crate::scope::fill::{
    sift_rs_scope_fill_begin, sift_rs_scope_fill_carry, sift_scope_fill_hook, sift_scope_fill_stamps,
};
use crate::seg::SiftColSegmentC;
use crate::seg::pagg_super_exports::sb_spans;
use crate::seg::segment::Segment;
use crate::table::col::api::SiftColSchema;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;

use sift_pg_core::sys::root::range::SiftBound;
pub(crate) unsafe fn maint_scope_fill_begin_rs(
    index: &HostRel,
    cx: &HostMemCtx,
    rows: u64,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let (index, cx) = (index.as_ptr(), cx.as_ptr());
    unsafe {
        let conn = conn_fill_begin_rs(&*index, sift_pg_base::pg::context(cx), rows)?;
        let sf = sift_rs_scope_fill_begin(
            {
                let _h: *const sift_abi::HostRel = index;
                _h.as_ref()
            },
            sift_pg_base::pg::context(cx),
            rows,
        )?;
        let fill = if !sf.is_null() {
            let rc = pg::run(|eb| pg::raw::private_relation(index.cast(), true, cx.cast(), eb))?;
            sift_scope_fill_hook(&mut *sf, conn.cast(), rc.9 as i32).cast()
        } else {
            conn.cast()
        };
        Ok((fill, sf.cast()))
    }
}
pub(crate) unsafe fn seg_spans_rs(seg: Segment<'_>, out: &mut SbSpansC) -> Result<(), SiftError> {
    let idx = seg.index;
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(&*idx) };
    if !(q.8 && q.9) {
        let spans = sb_spans(seg)?;
        let e = &seg.entry;
        let keyed = (e.flags & SIFT_SEG_KEYED) != 0 || e.format == SIFT_COL_FORMAT_KEYED;
        let by_tid = keyed && (e.flags & SIFT_SEG_BYTID) != 0;
        *out = SbSpansC { r: spans.as_ptr(), n: spans.len() as u32, by_tid, _pad0: 0, _pad1: [0; 7] };
        return Ok(());
    }
    let cur = unsafe { sift_cpg_mcxt_current() };
    unsafe { sift_rs_maint_keycut_spans(seg, &*cur, out) };
    Ok(())
}
pub(crate) unsafe fn view_open_rs(
    relation: &HostRel,
    snap: &sift_pg_base::abi::engine::CSiftDirSnapshot,
    cx: &HostMemCtx,
) -> Result<*mut RewriteViewC, SiftError> {
    let (index, cx) = (relation.as_ptr(), cx.as_ptr());
    let snap = ptr::from_ref(snap);
    let alloc_z = |bytes: usize| -> Result<*mut c_void, SiftError> {
        host_out(ptr::null_mut(), |p, eb| unsafe { sift_cpg_palloc(cx, bytes, true, p, eb) })
    };
    let v = alloc_z(size_of::<RewriteViewC>())?.cast::<RewriteViewC>();
    let segs = unsafe { crate::store::ops::column_entries(&*snap.cast()) };
    let room = segs.len().max(1);
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(relation) };
    let kc = q.8 && q.9;
    let conn = unsafe { StaleParents::open(index, cx)? };
    let mut scope = unsafe { sift_pg_col::scope::stale::sift_rs_scope_stale_begin(relation, &*cx)? };
    let vr = unsafe { &mut *v };
    vr.imm = alloc_z(room * size_of::<SiftSegEntry>())?.cast();
    vr.seg = alloc_z(room * size_of::<*mut SiftColSegmentC>())?.cast();
    vr.span = alloc_z(room * size_of::<SbSpansC>())?.cast();
    vr.over = alloc_z(room * size_of::<bool>())?.cast();
    vr.stale = alloc_z(room * size_of::<bool>())?.cast();
    vr.kover = alloc_z(room * size_of::<bool>())?.cast();
    vr.klo = alloc_z(room * size_of::<i64>())?.cast();
    vr.khi = alloc_z(room * size_of::<i64>())?.cast();
    vr.part = alloc_z(room * size_of::<c_int>())?.cast();
    for i in 0..room {
        unsafe { *vr.part.add(i) = -1 };
    }
    let units = alloc_z(room * size_of::<u32>())?.cast::<u32>();
    let (mut entries, mut part, mut nrec) = (ptr::null_mut(), ptr::null_mut(), 0);
    if MAINT_PART_KB.load(Ordering::Relaxed) > 0 && kc {
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
        let pc = pg::run(|eb| unsafe { pg::raw::dir_parts_read(index.cast(), snap.cast_mut(), eb) });
        let lo_res = pc.and_then(|pc| {
            nrec = pc.0 as i32;
            entries = pc.1;
            part = pc.2;
            vr.lo = alloc_z(nrec.max(1) as usize * size_of::<SiftBound>())?.cast();
            Ok(())
        });
        drop(_old_mcxt);
        lo_res?;
    }
    let mut cut_leaf = 0;
    if kc {
        let (_, rc) = unsafe {
            let mut eb = SiftErrBuf::default();
            pg::raw::private_relation(index.cast(), false, core::ptr::null_mut(), &mut eb)
        };
        cut_leaf = unsafe { *rc.5.cast::<c_int>() };
    }
    let res = unsafe {
        let parts_ptr: *const crate::root::verify_orch::SiftDirPartC = part.cast();
        let parts_sl = opt_slice(parts_ptr, nrec.max(0) as usize);
        let max_e = parts_sl.iter().map(|pk| (pk.first + pk.n) as usize).max().unwrap_or(0);
        let entries_ptr: *const SiftSegEntry = entries.cast();
        sift_rs_maint_view_open_segs(
            relation,
            &*cx,
            segs,
            vr,
            sift_pg_base::guard::opt_slice_mut(units, room),
            kc,
            cut_leaf,
            conn.as_deref(),
            scope.as_deref_mut(),
            opt_slice(entries_ptr, max_e),
            parts_sl,
        )
    };
    if let Some(conn) = conn {
        let _ = conn.close();
    }
    res?;
    Ok(v)
}
pub(crate) unsafe fn mrg_mostly_dead_rs(index: &HostRel, e: &SiftSegEntry) -> Result<bool, SiftError> {
    unsafe { sift_rs_maint_mostly_dead_idx(index, e) }
}
pub(crate) unsafe fn maint_buffer_request_rs(index: &HostRel) -> Result<(), SiftError> {
    unsafe {
        let env = pg::worker_env();
        if !env.5 || pg::recovery_in_progress() != 0 || pg::relation_uses_local_buffers(index) {
            return Ok(());
        }
        let mut due = false;
        sift_rs_maint_wbuf_share_due_idx(index, &mut due)?;
        if !due {
            return Ok(());
        }
        pg::run(|eb| pg::raw::maint_register_worker(index.as_ptr().cast(), 3, eb)).map(|_| ())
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
            let (status, value) = sift_pg_base::pg::pg_try_eb_or(&mut eb, 0, || {
                u64::from(sift_pg_table::col_am::rel::sift_cschema_same_leaves(
                    a.cast(),
                    b.cast(),
                    sift_pg_base::sys::pg_relation_desc(idx.cast()).cast(),
                ))
            });
            c = value;
            status
        }) == SiftStatus::Ok
            && c != 0
    }
}
pub(crate) unsafe fn sift_cpg_mrg_wbuf_decoded_cb(
    idx: &HostRel,
    meta: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    seg_gen: u64,
) -> u64 {
    let idx = idx.as_ptr();
    let meta = meta.map_or(ptr::null(), |m| m.as_ptr().cast_const());
    let c;
    let mut eb = SiftErrBuf::default();
    if unsafe {
        ({
            let (status, value) = pg::raw::cwbuf_decoded(idx.cast(), meta.cast(), seg_gen, &mut eb);
            c = value;
            status
        }) == SiftStatus::Ok
    } {
        c
    } else {
        0
    }
}
pub(crate) fn sift_cpg_mrg_same_tier_cb(pol: &crate::bm25::merge::SiftMergePolicy, entries: &[SiftSegEntry]) -> bool {
    crate::bm25::merge::sift_merge_same_tier(pol, entries)
}
pub(crate) fn sift_cpg_mrg_mostly_dead_cb(idx: &HostRel, e: &SiftSegEntry) -> bool {
    unsafe { mrg_mostly_dead_rs(idx, e) }.unwrap_or(false)
}
pub(crate) unsafe fn sift_cpg_mrg_rel_info<'a>(
    relation: &HostRel,
    cx: &HostMemCtx,
) -> Result<MergeRelInfoC<'a>, SiftError> {
    let (idx, cx) = (relation.as_ptr(), cx.as_ptr());
    unsafe {
        let mut o = MergeRelInfoC::default();
        let q = crate::leaf::helpers::maintenance_index_info(relation);
        if !q.8 {
            return Ok(o);
        }
        let rc = pg::run(|eb| pg::raw::private_relation(idx.cast(), true, cx.cast(), eb))?;
        let mut eb = SiftErrBuf::default();
        let (_, ac) = sift_pg_base::pg::pg_try_eb_or(&mut eb, 0, || {
            u64::from(crate::store::eng::sift_colk_aim_rows(&*idx.cast()))
        });
        let (_, sc) = sift_pg_base::pg::pg_try_eb_or(&mut eb, 0, || crate::store::eng::sift_colk_heap_sbs(&*idx));
        o.is_index = true;
        o.r = rc.1;
        o.schema = rc.2.as_ref();
        o.policy = rc.3.cast_const().cast();
        o.pagg = rc.4.cast();
        o.key_cut = rc.10;
        o.ncut = rc.7 as i32;
        o.nscope = rc.8 as i32;
        o.nconn = rc.9 as i32;
        for i in 0..(o.ncut.max(0) as usize).min(SIFT_COL_CUT_MAX) {
            o.cut[i] = *rc.5.cast::<c_int>().add(i);
        }
        let scope_cols = core::ptr::with_exposed_provenance::<bool>(rc.0 as usize);
        for s in 0..(o.nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
            o.scope_leaf[s] = *rc.6.cast::<c_int>().add(s);
            o.scope_cols[s] = scope_cols.add(s * 128);
        }
        o.aim_rows = ac as u32;
        o.heap_sbs = sc;
        Ok(o)
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn report_scope(
    index: &HostRel,
    rel: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    scope: c_int,
    rows: u64,
    cnt: u64,
    eb_sum: u64,
    ab: u64,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::build::pg::ops::sift_scope_report(
                sift_pg_base::pg::held(index.as_ptr()),
                rel.as_ptr().cast(),
                scope,
                rows,
                cnt,
                eb_sum,
                ab,
            )
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn update_scope(
    index: &HostRel,
    sf: sift_pg_base::pg::borrow::PgRef<'_, c_void>,
    fill: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    scopes: &[SiftSegEntry],
    neu: &[SiftSegEntry],
    ents: &[u64],
) -> Result<(), SiftError> {
    let index = index.as_ptr();
    unsafe {
        let mut stamps = SiftScopeStampsC::default();
        sift_scope_fill_stamps(ScopeFillState::borrow(&*sf.as_ptr().cast()), &mut stamps);
        sift_conn_fill_end(fill.map_or(ptr::null_mut(), |f| f.as_ptr().cast()));
        let ic = pg::run(|eb| {
            pg::raw::maint_inputs_read(index.cast(), scopes.as_ptr().cast_mut().cast(), scopes.len() as i64, eb)
        })?;
        let mut rf = RefillArg {
            old: ic.1.cast(),
            nold: scopes.len() as c_int,
            neu: neu.as_ptr(),
            nneu: neu.len() as c_int,
            ents: ents.as_ptr(),
            nents: ents.len() as c_int,
            mine: &stamps,
        };
        let mut ma = DirMutArg { kind: 2, data: (&raw mut rf).cast() };
        pg::run(|eb| {
            pg::raw::directory_change(
                index.cast(),
                (&raw mut ma).cast(),
                ic.2.cast(),
                ic.3,
                neu.len() as i64,
                false,
                eb,
            )
        })
    }
}
pub(crate) unsafe fn begin_connection(
    index: &HostRel,
    cx: &HostMemCtx,
    carry: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    rows: u64,
    nconn: c_int,
    scoped: bool,
) -> Result<*mut c_void, SiftError> {
    let (index, cx) = (index.as_ptr(), cx.as_ptr());
    let carry = carry.map_or(ptr::null_mut(), |c| c.as_ptr());
    unsafe {
        let mut fill: *mut c_void = conn_fill_begin_rs(&*index, sift_pg_base::pg::context(cx), rows)?.cast();
        if scoped {
            let sf = host_out(ptr::null_mut(), |o, eb| {
                sift_rs_scope_fill_carry(
                    sift_pg_base::pg::held(index),
                    sift_pg_base::pg::context(cx),
                    carry.cast(),
                    o,
                    eb,
                )
            })?;
            fill = sift_scope_fill_hook(&mut *sf, fill.cast(), nconn).cast();
        }
        Ok(fill)
    }
}
pub(crate) unsafe fn check_memory(
    a: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
    b: Option<sift_pg_base::pg::borrow::PgRef<'_, c_void>>,
) -> Result<(), SiftError> {
    unsafe {
        for tracker in [a, b].into_iter().flatten() {
            pg_mem_assert_within(&mut *tracker.as_ptr().cast())?
        }
        Ok(())
    }
}
pub(crate) unsafe fn allocate_trackers(
    cx: &HostMemCtx,
    icx: &HostMemCtx,
    wcx: &HostMemCtx,
    budget: usize,
) -> Result<(*mut c_void, *mut c_void), SiftError> {
    let (cx, icx, wcx) = (cx.as_ptr(), icx.as_ptr(), wcx.as_ptr());
    unsafe {
        let sz = size_of::<crate::abi::bm::SiftMemTrackerC>();
        let m1 = host_out(ptr::null_mut(), |o, eb| sift_cpg_palloc(ptr::null_mut(), sz, true, o, eb))?;
        let m2 = host_out(ptr::null_mut(), |o, eb| sift_cpg_palloc(ptr::null_mut(), sz, true, o, eb))?;
        let m3 = host_out(ptr::null_mut(), |o, eb| sift_cpg_palloc(ptr::null_mut(), sz, true, o, eb))?;
        pg_mem_init_sub(&mut *m1.cast(), c"col_merge", sift_pg_base::pg::context(cx), budget)?;
        pg_mem_init_sub(&mut *m2.cast(), c"col_merge_inputs", sift_pg_base::pg::context(icx), budget * 2 / 5)?;
        pg::parent(m2.cast(), m1.cast());
        pg_mem_init_sub(&mut *m3.cast(), c"col_merge_window", sift_pg_base::pg::context(wcx), budget / 5)?;
        Ok((m2, m3))
    }
}
