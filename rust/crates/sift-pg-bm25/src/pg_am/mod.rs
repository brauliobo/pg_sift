//! Port of `postgres/am/text/match.c` to Rust (`sift-pg-bm25::pg_am`).

#![allow(clippy::too_many_arguments)]

mod hooks_maint;
pub(crate) mod requests_build;
mod requests_build_types;
mod requests_fb;
mod requests_plan;
mod requests_scan;
mod requests_wbuf;
pub(crate) mod text_host;
pub use hooks_maint::bm25_sql_call;

use crate::bm25::{sift_errctx_pop, sift_errctx_push};
#[cfg(feature = "testing")]
use crate::bm25::{sift_mem_assert_within, sift_mem_budget_bytes, sift_mem_init_sub};
use crate::index_access::custom_scan::{
    cscan_begin_call, cscan_dsm_call, cscan_end_call, cscan_exec_call, cscan_explain_call, cscan_rescan_call,
};
use crate::index_access::doc::sift_bm25_slot_doc;
use crate::index_access::fallback::{fb_begin_call, fb_end_call, fb_exec_call, fb_plan_call, fb_rescan_call};
use crate::index_access::scan_exec::CScanHead;
use crate::parallel::CSiftPar;
use crate::planner_maintenance::exports_plan::sift_is_score_expr;
use crate::planner_maintenance::pg_syms::sift_attr_datum;
use crate::rank_api::sift_rank_dead_tid;
use crate::seg_abi::{CItemPointerData, SIFT_ATTR_MAXCOLS};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{SiftAnalyzer, SiftQuery, Varlena};
use sift_abi::{HostRel, HostSlot, SiftErrBuf, SiftStatus};
use sift_pg_base::abi::engine::{CErrCtx, CSiftVis};
use sift_pg_base::pg::SqlCall;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_sys::pg::{
    self, CustomExecMethods, CustomPath, CustomPathMethods, CustomScan, CustomScanMethods, CustomScanState, Datum,
    EState, ExplainState, ExprState, IndexInfo, List, Node, NodeTag, ParallelContext, Plan, RelabelType, Scan,
    ScanState, SortSupportData, TableScanDesc, TargetEntry, TupleTableSlot, Tuplestorestate, Var, shm_toc,
};

pub(super) const BM25_COL_VAR: c_int = 0;
pub(super) const BM25_COL_SCORE: c_int = 1;
pub(super) const BM25_COL_MAX_SCORE: c_int = 2;
pub(super) const BM25_COL_COUNT: c_int = 3;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(super) struct ScanColDesc {
    pub(super) kind: c_int,
    pub(super) attno: c_int,
    pub(super) gidx: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct KeyedScanRow {
    pub(super) tid: CItemPointerData,
    pub(super) score: f32,
    pub(super) key: *mut Datum,
    pub(super) isnull: *mut bool,
}

#[repr(C)]
#[derive(Debug)]
pub(super) struct Bm25aWrapState {
    pub(super) css: CustomScanState,
    pub(super) rs: *mut u8,
    pub(super) next_cb: Option<unsafe extern "C" fn(*mut u8) -> *mut TupleTableSlot>,
}

#[repr(C)]
pub(super) struct Bm25ScanPg {
    pub(super) hd: CScanHead,
    pub(super) node: *mut CustomScanState,
    pub(super) heap_opened: bool,
    pub(super) iinfo: *mut IndexInfo,
    pub(super) loadslot: *mut TupleTableSlot,
    pub(super) rowslot: *mut TupleTableSlot,
    pub(super) queries: *mut List,
    pub(super) semi: *mut List,
    pub(super) query_any: *mut bool,
    pub(super) cuts: *mut ExprState,
    pub(super) secure_expr: *mut ExprState,
    pub(super) attr_param: *mut *mut ExprState,
    pub(super) attr_ptype: *mut pg::Oid,
    pub(super) col: *mut ScanColDesc,
    pub(super) gattno: [pg::AttrNumber; SIFT_ATTR_MAXCOLS],
    pub(super) gtype: [pg::Oid; SIFT_ATTR_MAXCOLS],
    pub(super) keyexpr: *mut *mut ExprState,
    pub(super) keysort: *mut SortSupportData,
    pub(super) keylen: *mut i16,
    pub(super) keytype: *mut pg::Oid,
    pub(super) keyinclude: *mut c_int,
    pub(super) keybyval: *mut bool,
    pub(super) vis: CSiftVis,
    pub(super) par: CSiftPar,
    pub(super) kkey: *mut Datum,
    pub(super) knull: *mut bool,
    pub(super) kbytes: pg::Size,
    pub(super) nclause: c_int,
    pub(super) fb_doc: *mut *mut ExprState,
    pub(super) fb_query: *mut *mut ExprState,
    pub(super) fb_any: *mut bool,
    pub(super) fb_index: *mut pg::Oid,
    pub(super) fb_an: *mut *mut SiftAnalyzer,
    pub(super) fb_q: *mut *mut SiftQuery,
    pub(super) fb_rows: *mut Tuplestorestate,
    pub(super) fb_scan: TableScanDesc,
    pub(super) fb_saved_slot: *mut TupleTableSlot,
}

#[repr(transparent)]
struct SyncExecMethods(CustomExecMethods);
// SAFETY: static immutable PostgreSQL method table.
unsafe impl Sync for SyncExecMethods {}

#[repr(transparent)]
#[derive(Debug)]
pub struct SyncPathMethods(pub CustomPathMethods);
// SAFETY: static immutable PostgreSQL method table.
unsafe impl Sync for SyncPathMethods {}

#[repr(transparent)]
#[derive(Debug)]
pub struct SyncScanMethods(pub CustomScanMethods);
// SAFETY: static immutable PostgreSQL method table.
unsafe impl Sync for SyncScanMethods {}

#[repr(C)]
struct TableFormatOpsHead {
    format_major: u16,
    name: *const c_char,
    tam: *const pg::TableAmRoutine,
    stages_rows: bool,
    slot_getattr_single: Option<unsafe extern "C" fn(*mut TupleTableSlot, c_int, *mut bool) -> Datum>,
}

#[repr(C)]
pub(super) struct SiftOptionsHead {
    pub(super) maint: sift_host::sift_abi_types::CSiftMaintOptions,
    pub(super) k1: f64,
    pub(super) b: f64,
    pub(super) stemmer: c_int,
    pub(super) case_folding: bool,
    pub(super) accent_folding: bool,
    pub(super) accent_folding_set: bool,
    pub(super) _pad0: u8,
    pub(super) write_buffer_limit: c_int,
    pub(super) mutable_limit: c_int,
    pub(super) vacuum_segments: c_int,
    pub(super) merge_fanin: c_int,
    pub(super) build_segments: c_int,
    pub(super) prefix_index: c_int,
    pub(super) fields: c_int,
    pub(super) analyzer: c_int,
    pub(super) positions: bool,
    pub(super) dead_rewrite_pct: c_int,
    pub(super) vacuum_truncate: bool,
}

unsafe extern "C" {
    #[link_name = "sift_tbl_ops"]
    fn bm25_tbl_format_ops(rel: *mut HostRel) -> *const TableFormatOpsHead;
    pub(super) fn sift_filter_build(
        tbm: *mut pg::TIDBitmap,
        maxbytes: pg::Size,
        cx: *mut sift_abi::HostMemCtx,
    ) -> *mut u8;
    pub(super) fn sift_agg_rescan_propagate(node: *mut CustomScanState);
    pub(super) fn sift_index_options(index: *mut HostRel) -> *const SiftOptionsHead;
    pub(super) static sift_prefetch: bool;
    #[cfg(feature = "testing")]
    pub(super) static sift_test_export_gate: bool;
}

#[cfg(feature = "testing")]
unsafe extern "C-unwind" {
    pub fn sift_test_wait(key: c_int);
}

macro_rules! bm25_req_exports {
    ($($(#[$meta:meta])* $name:ident($arg:ident: &mut $ty:ty) => $body:expr;)*) => {
        $(
            $(#[$meta])*
            #[unsafe(no_mangle)]
            #[allow(unused_braces)]
            pub extern "C" fn $name($arg: &mut $ty, err: &mut SiftErrBuf) -> SiftStatus {
                // SAFETY: caller provides live request struct and writable error buffer.
                unsafe { sift_pg_base::pg::pg_try_eb(err, || { $body; }) }
            }
        )*
    };
}
pub(super) use bm25_req_exports;

macro_rules! bm25_c_exports {
    ($($(#[$meta:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            $(#[$meta])*
            #[unsafe(no_mangle)]
            #[allow(unused_braces, unused_unsafe)]
            pub(crate) extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller upholds PostgreSQL FFI contract.
                unsafe { $body }
            }
        )*
    };
}
pub(super) use bm25_c_exports;

macro_rules! bm25_unwind_cbs {
    ($($(#[$meta:meta])* $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            $(#[$meta])*
            #[allow(unused_braces, unused_unsafe)]
            $vis extern "C-unwind" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: PostgreSQL invokes this callback with live backend state.
                unsafe { $body }
            }
        )*
    };
}
pub(super) use bm25_unwind_cbs;

macro_rules! bm25_helpers {
    ($($vis:vis $name:ident $(<$lt:lifetime>)? ($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[inline]
            #[allow(unused_braces, unused_unsafe)]
            $vis fn $name $(<$lt>)? ($($arg: $ty),*) -> $ret {
                // SAFETY: caller upholds the PostgreSQL FFI contract for this helper.
                unsafe { $body }
            }
        )*
    };
}

macro_rules! pg_alloc_arr {
    ($ty:ty, $n:expr) => {
        pg::palloc((($n) as usize * size_of::<$ty>()) as pg::Size).cast::<$ty>()
    };
    (zero $ty:ty, $n:expr) => {
        pg::palloc0((($n) as usize * size_of::<$ty>()) as pg::Size).cast::<$ty>()
    };
}
pub(super) use pg_alloc_arr;

#[inline]
pub(super) fn attr_to_datum(t: pg::Oid, v: i64) -> Datum {
    match t {
        pg::BOOLOID => usize::from(v != 0),
        pg::INT2OID => pg::Int16GetDatum(v as i16),
        pg::INT4OID | pg::DATEOID => pg::Int32GetDatum(v as i32),
        _ => v as Datum,
    }
}

bm25_helpers! {
    pub(super) tbl_slot_getattr(rel: &HostRel, slot: &mut TupleTableSlot, attnum: c_int, isnull: &mut bool) -> Datum => {
        let r = rel.as_ptr();
        if sift_pg_base::pg::externs::sift_tbl_is_table(r) {
            let ops = bm25_tbl_format_ops(r);
            if !ops.is_null() && let Some(f) = (*ops).slot_getattr_single {
                return f(slot, attnum, isnull);
            }
        }
        pg::slot_getattr(slot, attnum, isnull)
    };
    cscan_create_state<'a>(methods: &'static CustomExecMethods, cscan: &CustomScan) -> Option<PgRef<'a, Node>> => {
        let css = pg_alloc_arr!(zero Bm25aWrapState, 1).cast::<CustomScanState>();
        (*css).ss.ps.type_ = NodeTag::T_CustomScanState;
        (*css).methods = methods;
        (*css).flags = cscan.flags;
        (*css).slotOps = ptr::null();
        PgRef::from_raw(css.cast())
    };
}

bm25_unwind_cbs! {
    csc_begin(n: *mut CustomScanState, e: *mut EState, f: c_int) -> () => pg_global::result(|| {
        (*n.cast::<Bm25aWrapState>()).rs = cscan_begin_call(&*n.cast(), &*e.cast(), f).map(|r| r.map_or(ptr::null_mut(), PgRef::as_ptr))?;
        Ok(())
    });
    csc_exec(n: *mut CustomScanState) -> *mut TupleTableSlot => pg_global::result_out(ptr::null_mut(), |s| {
        *s = cscan_exec_call(&*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs))?.map_or(ptr::null_mut(), |p| p.as_ptr().cast());
        Ok(())
    });
    csc_end(n: *mut CustomScanState) -> () => pg_global::result(|| cscan_end_call(&*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs)));
    csc_rescan(n: *mut CustomScanState) -> () => pg_global::result(|| cscan_rescan_call(&*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs)));
    csc_explain(n: *mut CustomScanState, a: *mut List, e: *mut ExplainState) -> () => pg_global::result(|| {
        cscan_explain_call(&*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs), a.cast::<sift_abi::PgList>().as_ref(), &*e.cast())
    });
    csc_est_dsm(n: *mut CustomScanState, p: *mut ParallelContext) -> pg::Size => pg_global::result_out(0, |sz| {
        *sz = cscan_dsm_call(0, &*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs), PgRef::from_raw(p.cast()), None)?;
        Ok(())
    });
    csc_init_dsm(n: *mut CustomScanState, p: *mut ParallelContext, c: *mut c_void) -> () => pg_global::result(|| {
        let _ = cscan_dsm_call(1, &*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs), PgRef::from_raw(p.cast()), PgRef::from_raw(c.cast()))?;
        Ok(())
    });
    csc_reinit_dsm(n: *mut CustomScanState, p: *mut ParallelContext, c: *mut c_void) -> () => pg_global::result(|| {
        let _ = cscan_dsm_call(2, &*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs), PgRef::from_raw(p.cast()), PgRef::from_raw(c.cast()))?;
        Ok(())
    });
    csc_init_wkr(n: *mut CustomScanState, t: *mut shm_toc, c: *mut c_void) -> () => pg_global::result(|| {
        let _ = cscan_dsm_call(3, &*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs), PgRef::from_raw(t.cast()), PgRef::from_raw(c.cast()))?;
        Ok(())
    });
    fb_begin_cb(n: *mut CustomScanState, e: *mut EState, f: c_int) -> () => pg_global::result(|| {
        (*n.cast::<Bm25aWrapState>()).rs = fb_begin_call(&*n.cast(), &*e.cast(), f)?.map_or(ptr::null_mut(), PgRef::as_ptr);
        Ok(())
    });
    fb_exec_cb(n: *mut CustomScanState) -> *mut TupleTableSlot => pg_global::result_out(ptr::null_mut(), |s| {
        *s = fb_exec_call(&*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs))?.map_or(ptr::null_mut(), |p| p.as_ptr().cast());
        Ok(())
    });
    fb_end_cb(n: *mut CustomScanState) -> () => pg_global::result(|| fb_end_call(PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs)));
    fb_rescan_cb(n: *mut CustomScanState) -> () => pg_global::result(|| fb_rescan_call(&*n.cast(), PgRef::from_raw((*n.cast::<Bm25aWrapState>()).rs)));
    fb_create_state(cscan: *mut CustomScan) -> *mut Node => cscan_create_state(&BM25A_FB_METHODS.0, &*cscan).map_or(ptr::null_mut(), PgRef::as_ptr);
    fb_plan_cb(r: *mut pg::PlannerInfo, rel: *mut pg::RelOptInfo, b: *mut CustomPath, tl: *mut List, cl: *mut List, _cp: *mut List) -> *mut Plan => {
        pg_global::result_out(ptr::null_mut(), |p| {
            let best = PgRef::from_raw(b).ok_or_else(|| sift_host::SiftError::invariant("null fallback path"))?;
            *p = fb_plan_call(&*r.cast(), &*rel.cast(), best, tl.cast::<sift_abi::PgList>().as_ref(), cl.cast::<sift_abi::PgList>().as_ref(), (*r).qual_security_level)?
                .map_or(ptr::null_mut(), PgRef::as_ptr);
            Ok(())
        })
    };
    csc_exec_tramp(s: *mut ScanState) -> *mut TupleTableSlot => {
        let w = &*s.cast::<Bm25aWrapState>();
        w.next_cb.map_or(ptr::null_mut(), |cb| cb(w.rs))
    };
    csc_recheck(_s: *mut ScanState, _sl: *mut TupleTableSlot) -> bool => true;
    #[unsafe(no_mangle)]
    pub sift_create_scan_state(cscan: *mut CustomScan) -> *mut Node => cscan_create_state(&BM25A_CSCAN_METHODS.0, &*cscan).map_or(ptr::null_mut(), PgRef::as_ptr);
}

const NO_EXEC_METHODS: CustomExecMethods = CustomExecMethods {
    CustomName: ptr::null(),
    BeginCustomScan: None,
    ExecCustomScan: None,
    EndCustomScan: None,
    ReScanCustomScan: None,
    MarkPosCustomScan: None,
    RestrPosCustomScan: None,
    EstimateDSMCustomScan: None,
    InitializeDSMCustomScan: None,
    ReInitializeDSMCustomScan: None,
    InitializeWorkerCustomScan: None,
    ShutdownCustomScan: None,
    ExplainCustomScan: None,
};

static BM25A_CSCAN_METHODS: SyncExecMethods = SyncExecMethods(CustomExecMethods {
    CustomName: c"Sift BM25 Search".as_ptr(),
    BeginCustomScan: Some(csc_begin),
    ExecCustomScan: Some(csc_exec),
    EndCustomScan: Some(csc_end),
    ReScanCustomScan: Some(csc_rescan),
    EstimateDSMCustomScan: Some(csc_est_dsm),
    InitializeDSMCustomScan: Some(csc_init_dsm),
    ReInitializeDSMCustomScan: Some(csc_reinit_dsm),
    InitializeWorkerCustomScan: Some(csc_init_wkr),
    ExplainCustomScan: Some(csc_explain),
    ..NO_EXEC_METHODS
});

static BM25A_FB_METHODS: SyncExecMethods = SyncExecMethods(CustomExecMethods {
    CustomName: c"Sift BM25 Score Scan".as_ptr(),
    BeginCustomScan: Some(fb_begin_cb),
    ExecCustomScan: Some(fb_exec_cb),
    EndCustomScan: Some(fb_end_cb),
    ReScanCustomScan: Some(fb_rescan_cb),
    ..NO_EXEC_METHODS
});

#[unsafe(no_mangle)]
pub static sift_fallback_path_methods: SyncPathMethods = SyncPathMethods(CustomPathMethods {
    CustomName: c"Sift BM25 Score Scan".as_ptr(),
    PlanCustomPath: Some(fb_plan_cb),
    ReparameterizeCustomPathByChild: None,
});

#[unsafe(no_mangle)]
pub static sift_fallback_plan_methods: SyncScanMethods = SyncScanMethods(CustomScanMethods {
    CustomName: c"Sift BM25 Score Scan".as_ptr(),
    CreateCustomScanState: Some(fb_create_state),
});

bm25_helpers! {
    pub(super) csc_init_cols(h: &mut Bm25ScanPg, cs: &CustomScan, mode: c_int) -> () => {
        let tlist = cs.custom_scan_tlist;
        h.hd.ncols = pg::list_length(tlist);
        h.col = pg_alloc_arr!(zero ScanColDesc, h.hd.ncols.max(1));
        let cols = sift_pg_base::view::counted_mut(h.col, h.hd.ncols);
        for (c, te) in cols.iter_mut().zip(pg::foreach::<TargetEntry>(tlist)) {
            let mut e = (*te).expr.cast::<Node>();
            let mut is_max = false;
            while pg::nodeTag(e.cast()) == NodeTag::T_RelabelType {
                e = (*e.cast::<RelabelType>()).arg.cast();
            }
            match pg::nodeTag(e.cast()) {
                NodeTag::T_Var => {
                    *c = ScanColDesc { kind: BM25_COL_VAR, attno: c_int::from((*e.cast::<Var>()).varattno), gidx: -1 };
                    if mode == crate::consts::SIFT_MODE_COUNT {
                        for g in 0..h.hd.ngcols as usize {
                            if c_int::from(h.gattno[g]) == c.attno {
                                c.gidx = g as c_int;
                            }
                        }
                    }
                }
                NodeTag::T_Aggref => c.kind = BM25_COL_COUNT,
                _ if sift_is_score_expr(e.cast::<sift_abi::PgNode>().as_ref(), cs.scan.scanrelid, Some(&mut is_max)) => {
                    c.kind = if is_max { BM25_COL_MAX_SCORE } else { BM25_COL_SCORE };
                }
                _ => {}
            }
        }
    };
    pub(super) csc_fill_slot<'a>(h: &mut Bm25ScanPg, sc: f32, max_sc: f32) -> Option<PgRef<'a, TupleTableSlot>> => {
        let sl = (*h.node).ss.ss_ScanTupleSlot;
        pg::ExecClearTuple(sl);
        let (heap, hslot) = (&*h.hd.heap, &mut *h.hd.heapslot.cast::<TupleTableSlot>());
        let (cols, tts_n, tts_v) = (
            sift_pg_base::view::slice_i32(h.col, h.hd.ncols),
            sift_pg_base::view::counted_mut((*sl).tts_isnull, h.hd.ncols),
            sift_pg_base::view::counted_mut((*sl).tts_values, h.hd.ncols),
        );
        for ((c, isnull), val) in cols.iter().zip(tts_n).zip(tts_v) {
            *isnull = false;
            if c.kind == BM25_COL_VAR {
                *val = if c.attno > 0 {
                    tbl_slot_getattr(heap, hslot, c.attno, isnull)
                } else if c.attno == 0 {
                    pg::ExecFetchSlotHeapTupleDatum(hslot)
                } else {
                    pg::slot_getsysattr(hslot, c.attno, isnull)
                };
            } else if c.kind == BM25_COL_SCORE || c.kind == BM25_COL_MAX_SCORE {
                *val = sift_pg_base::pg::float4::datum(f64::from(if c.kind == BM25_COL_SCORE { sc } else { max_sc }));
            }
        }
        PgRef::from_raw(pg::ExecStoreVirtualTuple(sl))
    };
    pub(super) csc_index_text<'a>(h: &mut Bm25ScanPg) -> Option<PgRef<'a, Varlena>> => {
        let es = (*h.node).ss.ps.state;
        pg::ResetPerTupleExprContext(es);
        PgRef::from_raw(sift_bm25_slot_doc(&*h.hd.heap, &*h.hd.index, &*h.iinfo.cast(), &*h.hd.heapslot, &*es.cast()))
    };
    pub(super) csc_ranked_vis(h: &mut Bm25ScanPg, tid: &mut CItemPointerData) -> bool => {
        let (mut ag, mut ad) = (false, false);
        h.vis.heap_checks += 1;
        if pg::table_index_fetch_tuple(
            h.vis.fetch,
            ptr::from_mut(tid).cast(),
            h.vis.snapshot.cast(),
            h.hd.heapslot.cast(),
            &raw mut ag,
            &raw mut ad,
        ) {
            return true;
        }
        if ad && !h.hd.rank.is_null() {
            sift_rank_dead_tid(&mut *h.hd.rank, &*tid);
        }
        false
    };
}

bm25_c_exports! {
    bm25a_csc_fill_slot(h: &mut Bm25ScanPg, sc: f32, max_sc: f32) -> *mut TupleTableSlot => csc_fill_slot(h, sc, max_sc).map_or(ptr::null_mut(), PgRef::as_ptr);
    bm25a_csc_ranked_vis(h: &mut Bm25ScanPg, tid: &mut CItemPointerData) -> bool => csc_ranked_vis(h, tid);
    bm25a_csc_verify_kept(arg: &mut Bm25ScanPg, tid: &mut CItemPointerData, wd: bool, doc: &mut *mut Varlena) -> bool => {
        if !wd { return true; }
        if !csc_ranked_vis(arg, tid) { return false; }
        *doc = csc_index_text(arg).map_or(ptr::null_mut(), PgRef::as_ptr);
        !(*doc).is_null()
    };
    bm25a_csc_group_verify(h: &mut Bm25ScanPg, tid: &mut CItemPointerData, wd: bool, doc: &mut *mut Varlena, ks: &mut i64, nm: &mut u8) -> bool => {
        let ec = (*h.node).ss.ps.ps_ExprContext;
        let mut m = 0u8;
        if !csc_ranked_vis(h, tid) { return false; }
        if !h.hd.quals.is_null() {
            pg::ResetExprContext(ec);
            (*ec).ecxt_scantuple = h.hd.heapslot.cast();
            if !pg::ExecQual(h.hd.quals.cast(), ec) { return false; }
        }
        if wd {
            *doc = csc_index_text(h).map_or(ptr::null_mut(), PgRef::as_ptr);
            if (*doc).is_null() { return false; }
        }
        let (heap, hslot) = (&*h.hd.heap, &mut *h.hd.heapslot.cast::<TupleTableSlot>());
        for (i, slot) in sift_pg_base::view::counted_mut(ptr::from_mut(ks), h.hd.ngcols).iter_mut().enumerate() {
            let mut isn = false;
            let d = tbl_slot_getattr(heap, hslot, c_int::from(h.gattno[i]), &mut isn);
            *slot = if isn { 0 } else { sift_attr_datum(h.gtype[i], d) };
            if isn { m |= 1u8 << i; }
        }
        *nm = m;
        true
    };
    bm25a_cscan_exec_leaf_try(
        node: &mut CustomScanState, idxoid: pg::Oid, h: &mut Bm25ScanPg,
        ncb: Option<unsafe extern "C" fn(*mut u8) -> *mut TupleTableSlot>,
        ecb: unsafe extern "C" fn(*mut u8) -> *mut TupleTableSlot,
        epq_out: &mut bool, sl_out: &mut *mut HostSlot, err: &mut SiftErrBuf,
    ) -> SiftStatus => sift_pg_base::pg::pg_try_eb(err, || {
        let is_epq = pg::epq_has_sub((*node.ss.ps.state).es_epq_active, (*node.ss.ps.plan.cast::<Scan>()).scanrelid);
        let mut ctx = core::mem::MaybeUninit::<CErrCtx>::uninit();
        let w = &mut *ptr::from_mut(node).cast::<Bm25aWrapState>();
        *epq_out = is_epq;
        w.next_cb = ncb;
        if idxoid != 0 { sift_errctx_push(ctx.as_mut_ptr(), idxoid); }
        let slot = if is_epq { ecb(w.rs) } else { pg::ExecScan(&raw mut node.ss, Some(csc_exec_tramp), Some(csc_recheck)) };
        *sl_out = slot.cast();
        if idxoid != 0 {
            sift_errctx_pop(ctx.as_mut_ptr());
            #[cfg(feature = "testing")]
            if slot.is_null() || ((*slot).tts_flags & pg::TTS_FLAG_EMPTY as u16) != 0 {
                let mut tr = [0usize; 32];
                let bud = sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::WORK_MEM.as_raw(), 1, 1);
                sift_mem_init_sub(tr.as_mut_ptr().cast(), c"bm25_search".as_ptr(), h.hd.cxt, false, bud);
                sift_mem_assert_within(tr.as_mut_ptr().cast());
            }
            #[cfg(not(feature = "testing"))]
            let _ = h;
        }
    });
}

/// SQL function implementations forwarded from `sift-ffi/src/entries.rs`.
pub mod sql_entries {
    use super::*;
    use crate::index_access::facets::facet_counts_call;
    use crate::index_access::funcs::{
        build_info_call, field_query_call, highlight_call, key_equal_call, match_any_call, match_support_call,
        match_text_call, matchsel_call, parse_query_call, score_only_call,
    };
    #[cfg(feature = "testing")]
    use crate::index_access::ts::test_syn_lookup;
    use sift_pg_base::pg::PgError;
    use sift_pg_base::pg::sql_call::SqlText;

    pub fn parse_query(call: &SqlCall<'_>) -> Result<Option<u64>, PgError> {
        Ok(parse_query_call(call.host_call())?)
    }
    pub fn field_query(call: &SqlCall<'_>) -> Result<Option<u64>, PgError> {
        Ok(field_query_call(call.host_call())?)
    }
    pub fn highlight(call: &SqlCall<'_>) -> Result<Option<u64>, PgError> {
        Ok(highlight_call(call.host_call())?)
    }
    pub fn match_text(call: &SqlCall<'_>, with_index: bool) -> Result<bool, PgError> {
        Ok(match_text_call(call.host_call(), with_index)?)
    }
    pub fn match_any(call: &SqlCall<'_>) -> Result<bool, PgError> {
        Ok(match_any_call(call.host_call())?)
    }
    pub fn key_equal(call: &SqlCall<'_>) -> Result<bool, PgError> {
        Ok(key_equal_call(call.host_call())?)
    }
    pub fn version() -> Result<SqlText, PgError> {
        Ok(SqlText::new(b"6.0")?)
    }
    pub fn score(call: &SqlCall<'_>, is_max: bool) -> Result<f32, PgError> {
        score_only_call(call.host_call(), is_max)?;
        Ok(0.0)
    }
    pub fn build_info(call: &SqlCall<'_>) -> Result<(), PgError> {
        Ok(build_info_call(call.host_call())?)
    }
    pub fn facet_counts(call: &SqlCall<'_>) -> Result<(), PgError> {
        Ok(facet_counts_call(call.host_call())?)
    }
    pub fn match_support(call: &SqlCall<'_>) -> Result<u64, PgError> {
        Ok(match_support_call(call.value(0))?)
    }
    pub fn matchsel(call: &SqlCall<'_>) -> Result<f64, PgError> {
        Ok(matchsel_call(call.host_call())?)
    }

    #[cfg(feature = "testing")]
    #[repr(C)]
    struct SynDict {
        map: *mut c_char,
        filter: bool,
    }

    #[cfg(feature = "testing")]
    pub fn test_syn_init(call: &SqlCall<'_>) -> Result<u64, PgError> {
        let opts = pg::DatumGetPointer::<List>(call.value::<u64>(0) as usize);
        let mut bad_ptr: *const c_char = ptr::null();
        let dict = sift_pg_base::pg::guard(|| unsafe {
            let d = pg_alloc_arr!(zero SynDict, 1);
            for e in pg::foreach::<pg::DefElem>(opts) {
                let name = sift_pg_base::cstr::opt_c_str((*e).defname).map_or(&[][..], core::ffi::CStr::to_bytes);
                if name == b"map" {
                    (*d).map = pg::defGetString(e);
                } else if name == b"filter" {
                    (*d).filter = pg::defGetBoolean(e);
                } else {
                    bad_ptr = (*e).defname;
                    break;
                }
            }
            d
        })?;
        if !bad_ptr.is_null() {
            let name = unsafe { sift_pg_base::cstr::opt_c_str(bad_ptr) }
                .map(|c| c.to_string_lossy().into_owned())
                .unwrap_or_default();
            return Err(sift_host::SiftError::invalid(format!("unrecognized synonym parameter: \"{name}\"")).into());
        }
        Ok(pg::PointerGetDatum(dict) as u64)
    }

    #[cfg(feature = "testing")]
    pub fn test_syn_lexize(call: &SqlCall<'_>) -> Result<u64, PgError> {
        let (d, input, len) = (
            pg::DatumGetPointer::<SynDict>(call.value::<u64>(0) as usize),
            pg::DatumGetPointer::<u8>(call.value::<u64>(1) as usize),
            call.value::<i32>(2),
        );
        if d.is_null() || input.is_null() || len < 0 {
            return Ok(0);
        }
        let res = sift_pg_base::pg::guard(|| unsafe {
            let map = sift_pg_base::cstr::opt_c_str((*d).map).map_or(&[][..], core::ffi::CStr::to_bytes);
            let Some(val) = test_syn_lookup(map, sift_pg_base::guard::opt_slice(input, len as usize)) else {
                return ptr::null_mut();
            };
            let (lex, buf) = (pg::pnstrdup(val.as_ptr().cast(), val.len()), pg::palloc0(pg::ts_lexeme_size() * 2));
            pg::fill_ts_lexeme(buf, lex, (*d).filter);
            buf
        })?;
        Ok(if res.is_null() { 0 } else { pg::PointerGetDatum(res) as u64 })
    }
}
