use crate::abi::bm::{SIFT_COL_CUT_MAX, SIFT_SCOPE_MAX};
pub(crate) use crate::abi::bm::{SIFT_COL_FORMAT_KEYED, SIFT_SEG_BYTID, SIFT_SEG_KEYED};
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::sift_cpg_palloc;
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

use sift_pg_base::pg::borrow::PgRef;
pub(crate) fn maint_scope_fill_begin_rs<'a>(
    index: &HostRel,
    cx: &'a HostMemCtx,
    rows: u64,
) -> Result<(Option<PgRef<'a, c_void>>, Option<PgRef<'a, c_void>>), SiftError> {
    unsafe {
        let conn = conn_fill_begin_rs(index, cx, rows)?;
        let Some(head) = sift_rs_scope_fill_begin(Some(index), cx, rows)? else {
            return Ok((conn.and_then(|p| PgRef::from_raw(ptr::from_mut(p).cast())), None));
        };
        let rc = pg::run(|eb| pg::raw::private_relation(index.as_ptr().cast(), true, cx.as_ptr().cast(), eb))?;
        let hook = sift_scope_fill_hook(head, conn, rc.9 as i32);
        let fill = PgRef::from_raw(ptr::from_mut(hook).cast());
        Ok((fill, fill))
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
        *out = SbSpansC { ranges: spans.iter().map(|s| (s.lo, s.hi)).collect(), by_tid };
        return Ok(());
    }
    *out = sift_rs_maint_keycut_spans(seg);
    Ok(())
}
pub(crate) unsafe fn view_open_rs<'a>(
    relation: &'a HostRel,
    snap: &sift_pg_base::abi::engine::CSiftDirSnapshot,
    cx: &'a HostMemCtx,
) -> Result<RewriteViewC<'a>, SiftError> {
    let (index, cx) = (relation.as_ptr(), cx.as_ptr());
    let snap = ptr::from_ref(snap);
    let mut vr = RewriteViewC::default();
    let segs = unsafe { crate::store::ops::column_entries(&*snap.cast()) };
    let room = segs.len().max(1);
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(relation) };
    let kc = q.8 && q.9;
    let conn = unsafe { StaleParents::open(relation, &*cx)? };
    let mut scope = unsafe { sift_pg_col::scope::stale::sift_rs_scope_stale_begin(relation, &*cx)? };
    let mut units = vec![0; room];
    let (mut entries, mut part, mut nrec) = (ptr::null_mut(), ptr::null_mut(), 0);
    if MAINT_PART_KB.load(Ordering::Relaxed) > 0 && kc {
        let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
        let pc = unsafe { pg::dir_parts_read(index.cast(), snap.cast_mut()) }?;
        nrec = pc.0 as i32;
        entries = pc.1;
        part = pc.2;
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
            &mut vr,
            &mut units,
            kc,
            cut_leaf,
            conn.as_ref(),
            scope.as_deref_mut(),
            opt_slice(entries_ptr, max_e),
            parts_sl,
        )
    };
    drop(conn);
    res?;
    Ok(vr)
}
pub(crate) fn mrg_mostly_dead_rs(index: &HostRel, e: &SiftSegEntry) -> Result<bool, SiftError> {
    sift_rs_maint_mostly_dead_idx(index, e)
}
pub(crate) fn maint_buffer_request_rs(index: &HostRel) -> Result<(), SiftError> {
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
        pg::maint_register_worker(index.as_ptr().cast(), 3).map(|_| ())
    }
}
pub(crate) fn same_leaves(old: &SiftColSchema, cur: &SiftColSchema, index: &HostRel) -> bool {
    // SAFETY: both schemas are live, and the index is open, so its descriptor is.
    let same = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let desc = sift_pg_base::sys::pg_relation_desc(index.as_ptr().cast()).cast();
            sift_pg_table::col_am::rel::sift_cschema_same_leaves(
                ptr::from_ref(old).cast(),
                ptr::from_ref(cur).cast(),
                desc,
            )
        })
    };
    same.unwrap_or(false)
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
    mrg_mostly_dead_rs(idx, e).unwrap_or(false)
}
pub(crate) fn sift_cpg_mrg_rel_info<'a>(relation: &HostRel, cx: &HostMemCtx) -> Result<MergeRelInfoC<'a>, SiftError> {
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
        o.r = PgRef::from_raw(rc.1);
        o.schema = rc.2.as_ref();
        o.policy = PgRef::from_raw(rc.3.cast());
        o.pagg = rc.4.cast::<crate::pagg::types::SiftCPaggSpecC>().as_ref();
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
            o.scope_cols[s] = opt_slice(scope_cols.add(s * 128), o.schema.map_or(0, |sc| sc.ncols()));
        }
        o.aim_rows = ac as u32;
        o.heap_sbs = sc;
        Ok(o)
    }
}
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
        sift_conn_fill_end(fill.and_then(|f| f.as_ptr().cast::<crate::abi::bm::SiftColFillC>().as_mut()));
        let ic = pg::maint_inputs_read(index.cast(), scopes.as_ptr().cast_mut().cast(), scopes.len() as i64)?;
        let mut ma = DirMutArg::Refill(RefillArg {
            old: sift_pg_base::guard::opt_slice(ic.1.cast(), scopes.len()),
            neu,
            ents,
            mine: &stamps,
        });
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
pub(crate) unsafe fn begin_connection<'a>(
    index: &HostRel,
    cx: &'a HostMemCtx,
    carry: &crate::scope::fill::ScopeCarry,
    rows: u64,
    nconn: c_int,
    scoped: bool,
) -> Result<Option<&'a mut crate::abi::bm::SiftColFillC>, SiftError> {
    unsafe {
        let mut fill = conn_fill_begin_rs(index, cx, rows)?;
        if scoped {
            let sf = sift_rs_scope_fill_carry(index, cx, carry)?;
            fill = Some(sift_scope_fill_hook(sf, fill, nconn));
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
pub(crate) fn allocate_trackers<'a>(
    cx: &'a HostMemCtx,
    icx: &HostMemCtx,
    wcx: &HostMemCtx,
    budget: usize,
) -> Result<(PgRef<'a, c_void>, PgRef<'a, c_void>), SiftError> {
    let (cx, icx, wcx) = (cx.as_ptr(), icx.as_ptr(), wcx.as_ptr());
    unsafe {
        let sz = size_of::<crate::abi::bm::SiftMemTrackerC>();
        let m1 = sift_cpg_palloc(None, sz, true)?;
        let m2 = sift_cpg_palloc(None, sz, true)?;
        let m3 = sift_cpg_palloc(None, sz, true)?;
        pg_mem_init_sub(&mut *m1.cast(), c"col_merge", sift_pg_base::pg::context(cx), budget)?;
        pg_mem_init_sub(&mut *m2.cast(), c"col_merge_inputs", sift_pg_base::pg::context(icx), budget * 2 / 5)?;
        pg::parent(m2.cast(), m1.cast());
        pg_mem_init_sub(&mut *m3.cast(), c"col_merge_window", sift_pg_base::pg::context(wcx), budget / 5)?;
        Ok((
            PgRef::from_raw(m2.cast()).ok_or_else(|| SiftError::invariant("missing input tracker"))?,
            PgRef::from_raw(m3.cast()).ok_or_else(|| SiftError::invariant("missing window tracker"))?,
        ))
    }
}
