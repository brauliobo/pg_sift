//! Write-buffer, maintenance, and planner node-info `bm25_pg_*` handlers ported from `postgres/am/text/wbuf.c`.

use super::hooks_maint::{
    pg_b_ed_with, pg_b_speculating, sift_count_path_methods, sift_count_plan_methods, sift_scan_path_methods,
    sift_scan_plan_methods, worker_errctx_with,
};
use super::*;
use crate::bm25::sift_maint_kind_backoff_ms;
use crate::planner_maintenance::exports::{bm25_stamp_failure, bm25_wbuf_dsm_init_cb};
use sift_abi::handles::SiftMetaPageData as AbiMetaPage;
use sift_page::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageOpaque, page_layout_ok, page_set_used, page_used};
use sift_pg_sys::pg::{
    self, AggSplit, Aggref, Append, AppendPath, BitmapAndPath, BitmapHeapPath, BitmapIndexScan, BitmapOrPath, BoolExpr,
    Const, CustomPath, CustomPathMethods, CustomScan, CustomScanMethods, ErrorData, FuncExpr, GatherPath, IndexInfo,
    IndexPath, ItemPointer, Limit, ModifyTable, Node, NodeTag, NullTest, OpExpr, Param, Plan, ProjectionPath,
    RelabelType, RestrictInfo, ScalarArrayOpExpr, SortPath, SubqueryScan, TargetEntry, Var,
};

#[repr(C)]
struct BitmapAndOr {
    plan: Plan,
    bitmapplans: *mut pg::List,
}

const PG_CACHE_LINE_SIZE: usize = 128;
const SIFT_LANES: usize = 8;
const SIFT_WBUF_SUMMARY_OFF: usize = 104; // MAXALIGN(8 + 8 * 12) = MAXALIGN(104) = 104
const SIFT_WBUF_SUMMARY_SIZE: usize = 24;
const SIFT_WBUF_PAGE_HDR_SIZE: usize = 48;
const SIFT_WBUF_WIDE_HDR_SIZE: usize = 1072;
const SIFT_WBUF_FIELD_HDR_SIZE: usize = 1136;
const SIFT_WBUF_FORMAT_FIELDS: u64 = 8;
const SIFT_PT_WBUFHEADER: u32 = 3;
const SIFT_BUF_LOCK_SHARE: c_int = 1;
const SIFT_GOAL_VACUUM: i64 = 2;
const HEAP_TABLE_AM_OID: pg::Oid = 2;
const AGGKIND_NORMAL: c_char = b'n' as c_char;
const ERRCODE_CONFIGURATION_LIMIT_EXCEEDED: c_int = 0x0500_0000;

#[repr(C)]
struct FailureNoteCb {
    err: *const ErrorData,
    p0_drain: bool,
    next_retry: i64,
}

#[repr(C)]
struct MetaFailureView {
    _head: [u8; 20],
    flags: u32,
    _mid: [u8; 32],
    maint_requested_at: i64,
    maint_failed_at: i64,
    maint_errcode: u32,
    maint_errmsg: [u8; 128],
    _tail: [u8; 560],
    failures_total: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct Bm25NodeInfo {
    pub child: *mut u8,
    pub detail: *mut u8,
    pub extra: *mut u8,
    pub lists: *mut u8,
    pub right: *mut u8,
    pub tag: i64,
    pub kind: i64,
    pub number: i64,
    pub level: i64,
    pub oid: u64,
    pub value: u64,
    pub collation: u64,
    pub is_null: bool,
    pub float_cast: bool,
    pub row_test: bool,
    pub use_or: bool,
    pub simple_agg: bool,
    pub junk: bool,
    pub parallel_safe: bool,
    pub constant_qual: bool,
    pub parallel_aware: bool,
    pub count_all: bool,
    pub count_any: bool,
    pub rows: f64,
    pub startup: f64,
    pub total: f64,
}

#[repr(C)]
pub struct JoinWbuf {
    pub base: *mut u8,
    pub stride: u64,
}

#[repr(C)]
pub struct ReadLane {
    pub data: *mut u8,
    pub buffer: i64,
    pub page_type: u64,
    pub generation: u64,
    pub used: u64,
    pub valid: bool,
}

#[repr(C)]
pub struct ReadHeader {
    pub data: *mut u8,
    pub buffer: i64,
    pub page_type: u64,
    pub pages: u64,
    pub used: u64,
    pub valid: bool,
}

#[repr(C)]
pub struct WbufOptions {
    pub options: *mut u8,
    pub narrow: bool,
    pub positions: bool,
    pub fields: bool,
}

#[repr(C)]
pub struct WbufLimit {
    pub limit: u64,
    pub unique: bool,
}

#[repr(C)]
pub struct EditPage {
    pub edit: *mut u8,
    pub page: *mut u8,
    pub data: *mut u8,
    pub used: u64,
}

#[repr(C)]
pub struct InsertInfo {
    pub cache: *mut u8,
    pub context: *mut u8,
    pub amcache: *mut u8,
    pub index_context: *mut u8,
    pub relid: u64,
    pub unique: bool,
    pub positions: bool,
    pub narrow: bool,
    pub speculating: bool,
}

#[repr(C)]
pub struct NoteDecoded {
    pub now: i64,
    pub naptime: i64,
    pub oid: u64,
    pub enabled: bool,
}

#[repr(C)]
pub struct WorkerConnect {
    pub start: i64,
    pub relid: u64,
    pub stay: bool,
}

#[repr(C)]
pub struct MergeOptions {
    pub fanin: i64,
    pub rewrite_pct: i64,
    pub vacuum_segments: i64,
    pub input_limit: i64,
    pub buffer_limit: u64,
    pub budget: u64,
}

#[cfg(feature = "testing")]
#[repr(C)]
pub struct WbufIoUsage {
    pub counts: [i64; 7],
}

#[repr(C)]
pub struct CatalogOut {
    pub am: pg::Oid,
    pub match_op: pg::Oid,
    pub match_func: pg::Oid,
    pub match_idx_func: pg::Oid,
    pub score_func: pg::Oid,
    pub max_score_func: pg::Oid,
}

#[repr(C)]
struct WbufLaneData {
    head: u32,
    tail: u32,
    npages: u32,
}

#[repr(C)]
struct WbufHeaderData {
    gen_id: u64,
    lanes: [WbufLaneData; SIFT_LANES],
}

unsafe extern "C" {
    static sift_hybrid_plan_methods: CustomScanMethods;
    static sift_fallback_path_methods: CustomPathMethods;
    static sift_test_wbuf_narrow: bool;
    static sift_maintenance_naptime: c_int;
    static sift_async_maintenance: bool;
    static mut sift_xlog_pages_written: i64;
    #[cfg(feature = "testing")]
    static sift_test_no_heap_positions: bool;
    fn sift_dsm_join(name: &c_char, size: usize, init: Option<extern "C" fn(&mut u8, usize)>) -> Option<&mut u8>;
    fn sift_lane_read_locked(index: &HostRel, blk: u32, mode: c_int) -> i32;
    fn sift_store_check_page(index: &HostRel, buf: i32, ptype: u32, generation: u64);
    #[link_name = "sift_page_edit_begin"]
    fn bm25_page_edit_begin(e: &mut u8, buf: i32, headlen: usize);
    #[link_name = "sift_page_edit_extra"]
    fn bm25_page_edit_extra(e: &mut u8, off: usize, len: usize);
    fn sift_cwbuf_decoded_note(index: &HostRel, gen_id: u64, rows: u64);
    fn sift_maint_worker_connect(main_arg: usize, errctx: &mut pg::ErrorContextCallback) -> pg::Oid;
    fn sift_maint_stay_begin(indexoid: pg::Oid, kind: u32) -> bool;
    fn sift_maint_f1_has_sealed(index: Option<&HostRel>) -> bool;
    fn sift_meta_update(index: &HostRel, mutator: extern "C" fn(&mut u8, &mut u8) -> bool, arg: &mut u8);
    fn sift_maint_schedule_f1_retry(index: Option<&HostRel>, not_before: i64);
    fn sift_vacuum_rewrite_budget(aggressive: bool) -> u64;
    fn bm25_pg_merge_input_limit() -> i64;
}

#[inline]
const fn align_up(n: usize, a: usize) -> usize {
    (n + a - 1) & !(a - 1)
}

bm25_c_exports! {
    wbuf_dsm_init_cb(ptr_dsm: &mut u8, _bytes: usize) -> () => {
        let aligned = align_up(ptr::from_mut(ptr_dsm) as usize, PG_CACHE_LINE_SIZE) as *mut u8;
        bm25_wbuf_dsm_init_cb(aligned.cast(), PG_CACHE_LINE_SIZE);
    };
    stamp_failure_tramp(meta_raw: &mut u8, arg: &mut u8) -> bool => {
        let fn_cb = &mut *ptr::from_mut(arg).cast::<FailureNoteCb>();
        let meta = &mut *ptr::from_mut(meta_raw).cast::<MetaFailureView>();
        bm25_stamp_failure(&mut meta.flags, &mut meta.failures_total);
        let now = pg::GetCurrentTimestamp();
        meta.maint_requested_at = now;
        meta.maint_failed_at = now;
        meta.maint_errcode = (*fn_cb.err).sqlerrcode as u32;
        let bytes = sift_pg_base::guard::opt_cstr_bytes((*fn_cb.err).message);
        let n = bytes.len().min(meta.maint_errmsg.len() - 1);
        meta.maint_errmsg[..n].copy_from_slice(&bytes[..n]);
        meta.maint_errmsg[n] = 0;
        let backoff = sift_maint_kind_backoff_ms(Some(&*ptr::from_mut(meta_raw).cast::<AbiMetaPage>()), fn_cb.p0_drain);
        fn_cb.next_retry = now + backoff * 1000;
        true
    };
    bm25_pg_start_xact_cmd() -> () => {
        pg::SetCurrentStatementStartTimestamp();
        pg::StartTransactionCommand();
    };
    bm25_make_bytea(p: *const u8, n: usize) -> *mut pg::varlena => {
        let b = pg::palloc(4 + n).cast::<u8>();
        if n > 0 && !p.is_null() {
            sift_pg_base::guard::opt_slice_mut(b, 4 + n)[4..].copy_from_slice(sift_pg_base::guard::opt_slice(p, n));
        }
        pg::SET_VARSIZE(b.cast(), 4 + n);
        b.cast()
    };
    bm25_make_bytea_try(p: *const u8, n: usize, out: &mut u64, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            *out = pg::PointerGetDatum(bm25_make_bytea(p, n)) as u64;
        })
    };
    bm25_pg_node_info(n: *mut Node) -> Bm25NodeInfo => {
        if n.is_null() {
            return Bm25NodeInfo::default();
        }
        let mut out = Bm25NodeInfo::default();
        match pg::nodeTag(n.cast()) {
            NodeTag::T_Var => {
                let v = &*n.cast::<Var>();
                (out.child, out.tag, out.kind, out.number, out.level, out.oid) =
                    (v.varnullingrels.cast(), 1, i64::from(v.varno), i64::from(v.varattno), i64::from(v.varlevelsup), u64::from(v.vartype));
            }
            NodeTag::T_Const => {
                let c = &*n.cast::<Const>();
                (out.tag, out.oid, out.value, out.collation, out.is_null) =
                    (2, u64::from(c.consttype), c.constvalue as u64, u64::from(c.constcollid), c.constisnull);
            }
            NodeTag::T_Param => {
                let p = &*n.cast::<Param>();
                (out.tag, out.kind, out.oid) = (3, i64::from(p.paramkind.0), u64::from(p.paramtype));
            }
            NodeTag::T_OpExpr => {
                let o = &*n.cast::<OpExpr>();
                (out.child, out.tag, out.oid) = (o.args.cast(), 4, u64::from(o.opno));
            }
            NodeTag::T_FuncExpr => {
                let f = &*n.cast::<FuncExpr>();
                (out.child, out.tag, out.oid, out.float_cast) = (f.args.cast(), 5, u64::from(f.funcid), f.funcid == pg::F_FLOAT8_FLOAT4);
            }
            NodeTag::T_BoolExpr => {
                let b = &*n.cast::<BoolExpr>();
                (out.child, out.tag, out.kind) = (b.args.cast(), 6, i64::from(b.boolop.0));
            }
            NodeTag::T_NullTest => {
                let nt = &*n.cast::<NullTest>();
                (out.child, out.tag, out.kind, out.row_test) = (nt.arg.cast(), 7, i64::from(nt.nulltesttype.0), nt.argisrow);
            }
            NodeTag::T_ScalarArrayOpExpr => {
                let s = &*n.cast::<ScalarArrayOpExpr>();
                (out.child, out.tag, out.oid, out.use_or) = (s.args.cast(), 8, u64::from(s.opno), s.useOr);
            }
            NodeTag::T_RelabelType => (out.child, out.tag) = ((*n.cast::<RelabelType>()).arg.cast(), 9),
            NodeTag::T_RestrictInfo => {
                let r = &*n.cast::<RestrictInfo>();
                (out.child, out.detail, out.tag, out.oid) = (r.clause.cast(), r.mergeopfamilies.cast(), 10, u64::from(r.security_level));
            }
            NodeTag::T_ArrayExpr => (out.child, out.tag) = ((*n.cast::<pg::ArrayExpr>()).elements.cast(), 11),
            NodeTag::T_Aggref => {
                let a = &*n.cast::<Aggref>();
                out.child = a.args.cast();
                out.tag = 12;
                out.simple_agg = a.aggdistinct.is_null() && a.aggorder.is_null() && a.aggfilter.is_null()
                    && a.aggkind == AGGKIND_NORMAL && a.agglevelsup == 0 && a.aggsplit == AggSplit(0);
                out.count_all = a.aggfnoid == pg::F_COUNT_;
                out.count_any = a.aggfnoid == pg::F_COUNT_ANY;
            }
            NodeTag::T_TargetEntry => {
                let t = &*n.cast::<TargetEntry>();
                (out.child, out.detail, out.tag, out.kind, out.junk) = (t.expr.cast(), t.resname.cast(), 13, i64::from(t.resno), t.resjunk);
            }
            NodeTag::T_Limit => {
                let l = &*n.cast::<Limit>();
                (out.child, out.detail, out.extra, out.lists, out.right, out.tag, out.kind) = (
                    l.plan.lefttree.cast(), l.plan.qual.cast(), l.limitCount.cast(), l.limitOffset.cast(),
                    l.plan.righttree.cast(), 14, i64::from(l.limitOption.0),
                );
            }
            NodeTag::T_CustomScan => {
                let c = &*n.cast::<CustomScan>();
                out.child = c.scan.plan.lefttree.cast();
                out.detail = c.scan.plan.qual.cast();
                out.extra = c.custom_private.cast();
                out.lists = c.custom_plans.cast();
                out.right = c.scan.plan.righttree.cast();
                out.tag = 15;
                out.kind = if c.methods == &raw const sift_scan_plan_methods.0 { 1 }
                    else if c.methods == &raw const sift_count_plan_methods.0 { 2 }
                    else if c.methods == &raw const sift_hybrid_plan_methods { 3 }
                    else { 0 };
            }
            NodeTag::T_CustomPath => {
                let c = &*n.cast::<CustomPath>();
                out.child = c.path.pathkeys.cast();
                out.detail = c.custom_private.cast();
                out.tag = 16;
                out.kind = if c.methods == &raw const sift_scan_path_methods.0 { 1 }
                    else if c.methods == &raw const sift_count_path_methods.0 { 2 }
                    else if c.methods == &raw const sift_fallback_path_methods { 4 }
                    else { 0 };
                out.number = i64::from(c.path.parallel_workers);
                out.oid = u64::from(c.flags);
                out.rows = c.path.rows;
                out.startup = c.path.startup_cost;
                out.total = c.path.total_cost;
                out.parallel_safe = c.path.parallel_safe;
                out.parallel_aware = c.path.parallel_aware;
            }
            NodeTag::T_ProjectionPath => (out.child, out.tag) = ((*n.cast::<ProjectionPath>()).subpath.cast(), 17),
            NodeTag::T_AppendPath => (out.child, out.tag) = ((*n.cast::<AppendPath>()).subpaths.cast(), 18),
            NodeTag::T_MergeAppendPath => (out.child, out.tag) = ((*n.cast::<pg::MergeAppendPath>()).subpaths.cast(), 19),
            NodeTag::T_SortPath => (out.child, out.tag) = ((*n.cast::<SortPath>()).subpath.cast(), 20),
            NodeTag::T_GatherPath => (out.child, out.tag) = ((*n.cast::<GatherPath>()).subpath.cast(), 21),
            NodeTag::T_BitmapHeapPath => {
                let b = &*n.cast::<BitmapHeapPath>();
                (out.child, out.detail, out.tag, out.startup, out.parallel_safe) =
                    (b.bitmapqual.cast(), b.path.param_info.cast(), 22, b.path.total_cost, b.path.parallel_safe);
            }
            NodeTag::T_BitmapAndPath => (out.child, out.tag) = ((*n.cast::<BitmapAndPath>()).bitmapquals.cast(), 23),
            NodeTag::T_BitmapOrPath => (out.child, out.tag) = ((*n.cast::<BitmapOrPath>()).bitmapquals.cast(), 24),
            NodeTag::T_IndexPath => {
                let i = &*n.cast::<IndexPath>();
                (out.child, out.detail, out.tag, out.rows) = (i.indexinfo.cast(), i.indexclauses.cast(), 25, i.indextotalcost);
            }
            NodeTag::T_Result => {
                let p = &*n.cast::<Plan>();
                (out.child, out.detail, out.right, out.tag, out.constant_qual) =
                    (p.lefttree.cast(), p.qual.cast(), p.righttree.cast(), 26, !(*n.cast::<pg::Result>()).resconstantqual.is_null());
            }
            NodeTag::T_Gather => {
                let p = &*n.cast::<Plan>();
                (out.child, out.detail, out.right, out.tag) = (p.lefttree.cast(), p.qual.cast(), p.righttree.cast(), 27);
            }
            NodeTag::T_GatherMerge => {
                let p = &*n.cast::<Plan>();
                (out.child, out.detail, out.right, out.tag) = (p.lefttree.cast(), p.qual.cast(), p.righttree.cast(), 28);
            }
            NodeTag::T_IncrementalSort => {
                let p = &*n.cast::<Plan>();
                (out.child, out.detail, out.right, out.tag) = (p.lefttree.cast(), p.qual.cast(), p.righttree.cast(), 29);
            }
            NodeTag::T_MergeAppend => {
                let m = &*n.cast::<pg::MergeAppend>();
                (out.child, out.detail, out.extra, out.right, out.tag) =
                    (m.plan.lefttree.cast(), m.plan.qual.cast(), m.mergeplans.cast(), m.plan.righttree.cast(), 30);
            }
            NodeTag::T_Append => {
                let a = &*n.cast::<Append>();
                (out.child, out.detail, out.extra, out.right, out.tag) =
                    (a.plan.lefttree.cast(), a.plan.qual.cast(), a.appendplans.cast(), a.plan.righttree.cast(), 31);
            }
            NodeTag::T_SubqueryScan => {
                let s = &*n.cast::<SubqueryScan>();
                (out.child, out.detail, out.extra, out.right, out.tag) =
                    (s.scan.plan.lefttree.cast(), s.scan.plan.qual.cast(), s.subplan.cast(), s.scan.plan.righttree.cast(), 32);
            }
            NodeTag::T_ModifyTable => {
                let m = &*n.cast::<ModifyTable>();
                (out.child, out.detail, out.lists, out.right, out.tag) =
                    (m.plan.lefttree.cast(), m.plan.qual.cast(), m.returningLists.cast(), m.plan.righttree.cast(), 33);
            }
            NodeTag::T_BitmapHeapScan => {
                let p = &*n.cast::<Plan>();
                (out.child, out.detail, out.right, out.tag) = (p.lefttree.cast(), p.qual.cast(), p.righttree.cast(), 34);
            }
            NodeTag::T_BitmapIndexScan => {
                let b = &*n.cast::<BitmapIndexScan>();
                (out.child, out.detail, out.right, out.tag, out.oid) =
                    (b.indexqualorig.cast(), b.scan.plan.qual.cast(), b.scan.plan.righttree.cast(), 35, u64::from(b.indexid));
            }
            NodeTag::T_BitmapAnd => {
                let b = &*n.cast::<BitmapAndOr>();
                (out.child, out.detail, out.right, out.tag) = (b.bitmapplans.cast(), b.plan.qual.cast(), b.plan.righttree.cast(), 36);
            }
            NodeTag::T_BitmapOr => {
                let b = &*n.cast::<BitmapAndOr>();
                (out.child, out.detail, out.right, out.tag) = (b.bitmapplans.cast(), b.plan.qual.cast(), b.plan.righttree.cast(), 37);
            }
            _ => {}
        }
        out
    };
    bm25_pg_join_wbuf(result: &mut JoinWbuf, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let raw = sift_dsm_join(&*c"sift_bm25_wbuf_open".as_ptr(), 257 * PG_CACHE_LINE_SIZE, Some(wbuf_dsm_init_cb))
                .map_or(ptr::null_mut(), ptr::from_mut);
            *result = JoinWbuf {
                base: align_up(raw as usize, PG_CACHE_LINE_SIZE) as *mut u8,
                stride: PG_CACHE_LINE_SIZE as u64,
            };
        })
    };
    bm25_pg_read_lane(index: &HostRel, block: u64, mode: i64, result: &mut ReadLane, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let hb = sift_lane_read_locked(index, block as u32, mode as c_int);
            let hp = pg::BufferGetPage(hb).cast::<u8>();
            let page = &*hp.cast::<[u8; BLCKSZ]>();
            let ok = page_layout_ok(page);
            let opaque = &*page[BLCKSZ - size_of::<SiftPageOpaque>()..].as_ptr().cast::<SiftPageOpaque>();
            *result = ReadLane {
                data: page[SIFT_PAGE_DATA_OFFSET..].as_ptr().cast_mut(),
                buffer: i64::from(hb),
                page_type: if ok { u64::from(opaque.page_type) } else { 0 },
                generation: if ok { opaque.generation } else { 0 },
                used: page_used(page) as u64,
                valid: ok,
            };
        })
    };
    bm25_pg_read_header(index: &HostRel, block: u64, generation: u64, result: &mut ReadHeader, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let hb = sift_lane_read_locked(index, block as u32, SIFT_BUF_LOCK_SHARE);
            let hp = pg::BufferGetPage(hb).cast::<u8>();
            let page = &*hp.cast::<[u8; BLCKSZ]>();
            let ok = page_layout_ok(page);
            sift_store_check_page(index, hb, SIFT_PT_WBUFHEADER, generation);
            let opaque = &*page[BLCKSZ - size_of::<SiftPageOpaque>()..].as_ptr().cast::<SiftPageOpaque>();
            let hdr = &*page[SIFT_PAGE_DATA_OFFSET..].as_ptr().cast::<WbufHeaderData>();
            let mut npages = 1u64;
            for l in &hdr.lanes {
                npages += u64::from(l.npages);
            }
            *result = ReadHeader {
                data: page[SIFT_PAGE_DATA_OFFSET..].as_ptr().cast_mut(),
                buffer: i64::from(hb),
                page_type: if ok { u64::from(opaque.page_type) } else { 0 },
                pages: npages,
                used: page_used(page) as u64,
                valid: ok,
            };
        })
    };
    bm25_pg_write_summary(index: *mut HostRel, summary: *const u8, buffer: i64, extend: bool, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let st = pg::GenericXLogStart(index.cast());
            let hp = pg::GenericXLogRegisterBuffer(st, buffer as i32, 0).cast::<u8>();
            let slice = sift_pg_base::guard::opt_slice_mut(hp, BLCKSZ);
            let off = SIFT_PAGE_DATA_OFFSET + SIFT_WBUF_SUMMARY_OFF;
            slice[off..off + SIFT_WBUF_SUMMARY_SIZE]
                .copy_from_slice(sift_pg_base::guard::opt_slice(summary, SIFT_WBUF_SUMMARY_SIZE));
            if extend {
                page_set_used(slice, SIFT_WBUF_SUMMARY_OFF + SIFT_WBUF_SUMMARY_SIZE);
            }
            let _ = pg::GenericXLogFinish(st);
            sift_xlog_pages_written += 1;
        })
    };
    bm25_pg_bool_arg(fcinfo: pg::FunctionCallInfo) -> bool => {
        ((*(*fcinfo).args.as_ptr()).value as u8) != 0
    };
    bm25_pg_wbuf_options(index: *mut HostRel) -> WbufOptions => {
        let idx = index.cast::<pg::RelationData>();
        let o = &*sift_index_options(index);
        #[cfg(feature = "testing")]
        let no_pos = sift_test_no_heap_positions;
        #[cfg(not(feature = "testing"))]
        let no_pos = false;
        let nkey = (*(*idx).rd_index).indnkeyatts;
        WbufOptions {
            options: ptr::from_ref(o).cast_mut().cast(),
            narrow: sift_test_wbuf_narrow,
            positions: o.positions && !no_pos,
            fields: nkey > 1 || *super::requests_build::sift_options_fields(o) != 0,
        }
    };
    bm25_pg_wbuf_limit(index: *mut HostRel) -> WbufLimit => {
        let idx = index.cast::<pg::RelationData>();
        let o = &*sift_index_options(index);
        WbufLimit {
            limit: o.write_buffer_limit as u64,
            unique: (*(*idx).rd_index).indisunique,
        }
    };
    bm25_pg_edit_page(format: u64, buffer: i64, result: &mut EditPage, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            pg_b_ed_with(|ed_buf| {
                let ed = ed_buf.as_mut_ptr().cast::<u8>();
                bm25_page_edit_begin(&mut *ed, buffer as i32, SIFT_PAGE_DATA_OFFSET + SIFT_WBUF_PAGE_HDR_SIZE);
                if format >= SIFT_WBUF_FORMAT_FIELDS {
                    bm25_page_edit_extra(&mut *ed, SIFT_PAGE_DATA_OFFSET + SIFT_WBUF_WIDE_HDR_SIZE, SIFT_WBUF_FIELD_HDR_SIZE - SIFT_WBUF_WIDE_HDR_SIZE);
                }
                let page = sift_pg_base::guard::opt_slice(ed_buf.as_ptr().cast::<*mut u8>(), ed_buf.len())[1];
                let slice = sift_pg_base::guard::opt_slice_mut(page, BLCKSZ);
                let used = page_used(slice) as u64;
                *result = EditPage {
                    edit: ed,
                    page,
                    data: slice[SIFT_PAGE_DATA_OFFSET..].as_mut_ptr(),
                    used,
                };
            });
        })
    };
    bm25_pg_insert_info(index: *mut HostRel, info: *mut IndexInfo) -> InsertInfo => {
        let idx = index.cast::<pg::RelationData>();
        let o = &*sift_index_options(index);
        #[cfg(feature = "testing")]
        let no_pos = sift_test_no_heap_positions;
        #[cfg(not(feature = "testing"))]
        let no_pos = false;
        InsertInfo {
            cache: (*info).ii_AmCache.cast(),
            context: (*info).ii_Context.cast(),
            amcache: (*idx).rd_amcache.cast(),
            index_context: (*idx).rd_indexcxt.cast(),
            relid: u64::from((*idx).rd_id),
            unique: (*(*idx).rd_index).indisunique,
            positions: o.positions,
            narrow: sift_test_wbuf_narrow || no_pos,
            speculating: pg_b_speculating() > 0,
        }
    };
    bm25_pg_set_insert_cache(info: *mut IndexInfo, cache: *mut u8) -> () => {
        (*info).ii_AmCache = cache.cast();
    };
    bm25_pg_heap_committed(relation: *mut HostRel, tid: ItemPointer, result: &mut bool, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let heap = relation.cast::<pg::RelationData>();
            if (*(*heap).rd_rel).relam != HEAP_TABLE_AM_OID {
                *result = false;
            } else {
                let blk = u32::from((*tid).ip_blkid.bi_hi) << 16 | u32::from((*tid).ip_blkid.bi_lo);
                let b = pg::ReadBuffer(heap, blk);
                pg::LockBuffer(b, pg::BufferLockMode(pg::BUFFER_LOCK_SHARE as c_int));
                let page = pg::BufferGetPage(b);
                let iid = pg::PageGetItemId(page, (*tid).ip_posid);
                let tup = pg::PageGetItem(page, iid).cast::<pg::HeapTupleHeaderData>();
                *result = (*tup).t_ctid.ip_posid != pg::SpecTokenOffsetNumber as u16;
                pg::UnlockReleaseBuffer(b);
            }
        })
    };
    bm25_pg_note_decoded(index: &HostRel, generation: u64, docs: u64, result: &mut NoteDecoded, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let idx = ptr::from_ref(index).cast::<pg::RelationData>();
            sift_cwbuf_decoded_note(index, generation, docs);
            *result = NoteDecoded {
                now: pg::GetCurrentTimestamp(),
                naptime: i64::from(sift_maintenance_naptime),
                oid: u64::from((*idx).rd_id),
                enabled: sift_async_maintenance && pg::IsUnderPostmaster && !pg::IsParallelWorker()
                    && !pg::RecoveryInProgress() && (*(*idx).rd_rel).relpersistence != b't' as c_char,
            };
        })
    };
    bm25_pg_worker_connect(arg: u64, kind: i64, result: &mut WorkerConnect, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let oid = worker_errctx_with(|errctx| sift_maint_worker_connect(arg as usize, errctx));
            *result = WorkerConnect {
                start: pg::GetCurrentTimestamp(),
                relid: u64::from(oid),
                stay: sift_maint_stay_begin(oid, kind as u32),
            };
        })
    };
    bm25_pg_record_failure(index: &HostRel, error: *const ErrorData, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let mut fn_cb = FailureNoteCb { err: error, p0_drain: sift_maint_f1_has_sealed(Some(index)), next_retry: 0 };
            sift_meta_update(index, stamp_failure_tramp, &mut *(&raw mut fn_cb).cast::<u8>());
            if (*error).sqlerrcode != ERRCODE_CONFIGURATION_LIMIT_EXCEEDED {
                sift_maint_schedule_f1_retry(Some(index), fn_cb.next_retry);
            }
        })
    };
    bm25_pg_claim_segment(index: *mut HostRel, generation: u64, wait: bool, result: &mut bool, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let tag = pg::set_locktag_object(pg::MyDatabaseId, (*index.cast::<pg::RelationData>()).rd_id, generation as u32, (generation >> 32) as u16);
            *result = pg::LockAcquire(&raw const tag, pg::ExclusiveLock as pg::LOCKMODE, false, !wait) != pg::LockAcquireResult::LOCKACQUIRE_NOT_AVAIL;
        })
    };
    bm25_pg_release_segment(index: *mut HostRel, generation: u64, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let tag = pg::set_locktag_object(pg::MyDatabaseId, (*index.cast::<pg::RelationData>()).rd_id, generation as u32, (generation >> 32) as u16);
            let _ = pg::LockRelease(&raw const tag, pg::ExclusiveLock as pg::LOCKMODE, false);
        })
    };
    bm25_pg_merge_options(index: *mut HostRel, goal: i64) -> MergeOptions => {
        let o = &*sift_index_options(index);
        MergeOptions {
            fanin: i64::from(o.merge_fanin),
            rewrite_pct: i64::from(o.dead_rewrite_pct),
            vacuum_segments: i64::from(o.vacuum_segments),
            input_limit: bm25_pg_merge_input_limit(),
            buffer_limit: o.write_buffer_limit as u64,
            budget: if goal == SIFT_GOAL_VACUUM { sift_vacuum_rewrite_budget(false) } else { u64::MAX },
        }
    };
    #[cfg(feature = "testing")]
    bm25_pg_io_usage() -> WbufIoUsage => {
        WbufIoUsage {
            counts: [
                pg::pgBufferUsage.shared_blks_hit,
                pg::pgBufferUsage.shared_blks_read,
                pg::pgBufferUsage.shared_blks_dirtied,
                pg::pgBufferUsage.shared_blks_written,
                pg::pgBufferUsage.temp_blks_read,
                pg::pgBufferUsage.temp_blks_written,
                pg::pgWalUsage.wal_bytes as i64,
            ],
        }
    };
    bm25_pg_catalog(result: &mut CatalogOut, err: &mut SiftErrBuf) -> SiftStatus => {
        sift_pg_base::pg::pg_try_eb(err, || {
            let cat = &*sift_pg_base::pg::externs::sift_catalog();
            *result = CatalogOut {
                am: cat.am,
                match_op: cat.match_op,
                match_func: cat.match_func,
                match_idx_func: cat.match_idx_func,
                score_func: cat.score_func,
                max_score_func: cat.max_score_func,
            };
        })
    };
}
