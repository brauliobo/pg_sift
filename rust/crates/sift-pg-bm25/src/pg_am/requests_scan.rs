//! Scan, explain, semi-join, and keyed-row `bm25_pg_*` request handlers.

use super::*;
use crate::bm25::{sift_mem_allocset_create, sift_quarantine_net, sift_vis_begin};
use crate::consts::{SIFT_MODE_COUNT, SIFT_MODE_RANKED};
use crate::dispatch::io::bm25_budget_check;
use crate::eval_abi::{CSiftGroupCounts, CSiftIndexState, sift_key_from_tid, sift_key_to_tid};
use crate::index_access::host::build::{Bm25aCScanPlanInfo, Bm25aColDesc};
use crate::index_access::requests::{
    AppendAttribute, CountSlot, CountTuples, ExplainScan, FetchEpq, InitScan, InspectScan, KeyAction, Rescan,
    ScanAction, ScanExpression, SemiBegin, SemiInfo, SemiNext,
};
use crate::rank_api::sift_rank_next;
use crate::seg_abi::{CSiftAttrTest, SIFT_AT_IN, SIFT_AT_NOT_IN};
use sift_bm25::plan_ast_consts::{
    SIFT_NPRIV, SIFT_PRIV_GATE, SIFT_PRIV_GATE_TO, SIFT_PRIV_GROUP, SIFT_PRIV_K, SIFT_PRIV_KEYOPS, SIFT_PRIV_LATE,
    SIFT_PRIV_MODE, SIFT_PRIV_TIES,
};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::server::sift_vis_nblocks;
use sift_pg_base::view::{counted_mut, slice_i32};
use sift_pg_sys::pg::{
    self, Const, CustomScan, CustomScanState, Datum, EState, ExplainState, Expr, ExprState, List, Node, NodeTag,
    ParallelContext, Plan, Scan, ScanDirection, SortSupportData, StringInfoData, TIDBitmap, Var,
};

const PRIV_INDEX_OID: usize = 0;
const PRIV_HEAP_OID: usize = 3;
const PRIV_ATTR: usize = 8;
const PRIV_SEMI: usize = 9;
const EXPR_ATTR_PARAMS: c_int = 5;
const EXPR_SECURE: c_int = 6;

#[repr(C)]
struct MetaPageFlagsHead {
    magic: u32,
    format_major: u16,
    format_minor: u16,
    k1: f32,
    b: f32,
    analyzer_hash: u32,
    flags: u32,
}

macro_rules! nth_ptr {
    ($l:expr, $i:expr, $t:ty) => {
        pg::lfirst::<$t>(pg::list_nth_cell($l, $i))
    };
}
macro_rules! nth_const {
    ($l:expr, $i:expr) => {
        (*nth_ptr!($l, $i, Const)).constvalue
    };
}
pub(super) use nth_ptr;

bm25_unwind_cbs! {
    csc_has_param(n: *mut Node, c: *mut c_void) -> bool => {
        !n.is_null() && (pg::nodeTag(n.cast()) == NodeTag::T_Param || pg::expression_tree_walker_impl(n, Some(csc_has_param), c))
    };
}

macro_rules! and_text {
    ($es:expr, $dc:expr) => {{
        let mut b = core::mem::MaybeUninit::<StringInfoData>::zeroed();
        pg::initStringInfo(b.as_mut_ptr());
        let bp = b.as_mut_ptr();
        for e in pg::foreach::<Node>($es) {
            if (*bp).len != 0 {
                pg::appendStringInfoString(bp, c" AND ".as_ptr());
            }
            pg::appendStringInfoString(bp, pg::deparse_expression(e, $dc, false, false));
        }
        (*bp).data
    }};
}

bm25_req_exports! {
    bm25_pg_init_scan(a: &mut InitScan) => {
        let (n, es, ef) = (a.node.cast::<CustomScanState>(), a.estate.cast::<EState>(), a.flags as c_int);
        let (cs, o, h) = (&*(*n).ss.ps.plan.cast::<CustomScan>(), &mut *a.scan.cast::<Bm25aCScanPlanInfo>(), &mut *pg_alloc_arr!(zero Bm25ScanPg, 1));
        let (cpriv, cexpr) = (cs.custom_private, cs.custom_exprs);
        let grp = pg::DatumGetInt32(nth_const!(cpriv, SIFT_PRIV_GROUP as usize));
        let flat = nth_ptr!(cpriv, PRIV_ATTR, List);
        let ap = if pg::list_length(cexpr) > EXPR_ATTR_PARAMS { nth_ptr!(cexpr, EXPR_ATTR_PARAMS as usize, List) } else { ptr::null_mut() };
        let (keys, kops) = (nth_ptr!(cexpr, 3, List), nth_ptr!(cpriv, SIFT_PRIV_KEYOPS as usize, List));
        (h.node, h.hd.vis_ptr, h.hd.par_ptr) = (n, (&raw mut h.vis).cast(), &raw mut h.par);
        let mode = pg::DatumGetInt32(nth_const!(cpriv, SIFT_PRIV_MODE as usize));
        let explain_only = (ef & pg::EXEC_FLAG_EXPLAIN_ONLY as c_int) != 0;
        let indexoid = pg::DatumGetObjectId(nth_const!(cpriv, PRIV_INDEX_OID));
        let heapoid = pg::DatumGetObjectId(nth_const!(cpriv, PRIV_HEAP_OID));
        let k_val = nth_const!(cpriv, SIFT_PRIV_K as usize) as i64;
        let late_rows = i64::from(pg::DatumGetInt32(nth_const!(cpriv, SIFT_PRIV_LATE as usize)));
        let gate = f64::from_bits(nth_const!(cpriv, SIFT_PRIV_GATE as usize) as u64);
        let gate_to = f64::from_bits(nth_const!(cpriv, SIFT_PRIV_GATE_TO as usize) as u64);
        let ties = pg::DatumGetInt32(nth_const!(cpriv, SIFT_PRIV_TIES as usize)) != 0;
        let qlist = nth_ptr!(cexpr, 0, List);
        h.queries = pg::ExecInitExprList(qlist, &raw mut (*n).ss.ps);
        let nq = pg::list_length(h.queries).max(1);
        h.query_any = pg_alloc_arr!(bool, nq);
        let qa = counted_mut(h.query_any, nq);
        for (qi, qn) in pg::foreach::<Node>(qlist).enumerate() {
            qa[qi] = pg::get_element_type(pg::exprType(qn)) != 0;
        }
        h.hd.quals = if mode == SIFT_MODE_COUNT { pg::ExecPrepareQual(nth_ptr!(cpriv, SIFT_NPRIV as usize, List), es).cast() } else { pg::ExecInitQual(nth_ptr!(cexpr, 1, List), &raw mut (*n).ss.ps).cast() };
        h.cuts = pg::ExecInitQual(nth_ptr!(cexpr, 4, List), &raw mut (*n).ss.ps);
        if !flat.is_null() {
            let (nt, mut hp) = (pg::list_length(flat) / 5, false);
            h.hd.attr_ptr = pg_alloc_arr!(zero CSiftAttrTest, nt);
            if !ap.is_null() { (h.attr_param, h.attr_ptype) = (pg_alloc_arr!(zero *mut ExprState, nt), pg_alloc_arr!(zero pg::Oid, nt)); }
            let (at_s, ap_s, pt_s) = (counted_mut(h.hd.attr_ptr, nt), counted_mut(h.attr_param, nt), counted_mut(h.attr_ptype, nt));
            for (na, cur) in at_s.iter_mut().enumerate() {
                let (bl, pi) = (nth_ptr!(flat, 5 * na + 3, Const), nth_const!(flat, 5 * na + 4) as i64 as c_int);
                (cur.col, cur.op, cur.v) = (nth_const!(flat, 5 * na) as i64 as c_int, nth_const!(flat, 5 * na + 1) as i64 as c_int, nth_const!(flat, 5 * na + 2) as i64);
                if pi >= 0 {
                    let pe = nth_ptr!(ap, pi as usize, Node);
                    let pt = pg::exprType(pe);
                    (ap_s[na], pt_s[na], hp) = (pg::ExecInitExpr(pe.cast(), &raw mut (*n).ss.ps), if cur.op == SIFT_AT_IN || cur.op == SIFT_AT_NOT_IN { pg::get_element_type(pt) } else { pt }, true);
                } else if !(*bl).constisnull {
                    let b = pg::pg_detoast_datum_packed(pg::DatumGetPointer((*bl).constvalue));
                    let (ln, dst) = (pg::VARSIZE_ANY_EXHDR(b.cast()), pg::palloc(pg::VARSIZE_ANY_EXHDR(b.cast()) as pg::Size));
                    sift_pg_base::guard::copy_opt(pg::VARDATA_ANY(b.cast()).cast::<u8>(), dst.cast::<u8>(), ln);
                    (cur.nset, cur.set) = ((ln / size_of::<i64>()) as c_int, dst.cast());
                }
            }
            if !hp { h.attr_param = ptr::null_mut(); }
            (h.hd.has_attr_param, h.hd.nattr, h.hd.nattr_base) = (hp, nt, nt);
        }
        h.semi = nth_ptr!(cpriv, PRIV_SEMI, List);
        if grp != 0 && !explain_only {
            let slot = pg::exec_param_slot(es, grp);
            if pg::DatumGetPointer::<f32>(*slot).is_null() {
                let p = pg::MemoryContextAlloc((*es).es_query_cxt, size_of::<f32>() as pg::Size).cast::<f32>();
                *p = f32::NEG_INFINITY;
                *slot = pg::PointerGetDatum(p);
            }
            h.hd.group_floor = pg::DatumGetPointer(*slot);
        }
        a.limit = 0;
        if k_val == 0 && !explain_only {
            let lm = pg::ExecInitExprList(nth_ptr!(cexpr, 2, List), &raw mut (*n).ss.ps);
            let nlm = pg::list_length(lm);
            a.limit = i64::from(nlm);
            let (lims, nulls) = (counted_mut(a.index.cast::<i64>(), nlm), counted_mut(a.heap.cast::<bool>(), nlm));
            for (li, le) in pg::foreach::<ExprState>(lm).enumerate() {
                lims[li] = pg::ExecEvalExprSwitchContext(le, (*n).ss.ps.ps_ExprContext, &raw mut nulls[li]) as i64;
            }
        }
        let heap = if !(*n).ss.ss_currentRelation.is_null() { (*n).ss.ss_currentRelation } else { h.heap_opened = true; pg::table_open(heapoid, pg::AccessShareLock as pg::LOCKMODE) };
        let index = pg::index_open(indexoid, pg::AccessShareLock as pg::LOCKMODE);
        (h.hd.heap, h.hd.heap_is_pg_heap, h.hd.index, h.iinfo) = (heap.cast(), (*(*heap).rd_rel).relam == pg::HEAP_TABLE_AM_OID, index.cast(), pg::BuildIndexInfo(index));
        h.hd.heapslot = pg::table_slot_create(heap, &raw mut (*es).es_tupleTable).cast();
        h.hd.cxt = sift_mem_allocset_create((*es).es_query_cxt.cast(), c"sift scan".as_ptr());
        h.hd.tmpcx = sift_mem_allocset_create((*es).es_query_cxt.cast(), c"sift recheck".as_ptr());
        if mode == SIFT_MODE_COUNT {
            let gl = nth_ptr!(cpriv, SIFT_NPRIV as usize + 1, List);
            h.hd.ngcols = pg::list_length(gl) / 3;
            for gi in 0..h.hd.ngcols as usize {
                h.hd.gcol[gi] = pg::DatumGetInt32(nth_const!(gl, 3 * gi));
                h.gattno[gi] = pg::DatumGetInt32(nth_const!(gl, 3 * gi + 1)) as pg::AttrNumber;
                h.gtype[gi] = pg::DatumGetObjectId(nth_const!(gl, 3 * gi + 2));
            }
        }
        csc_init_cols(h, cs, mode);
        h.hd.nkeys = pg::list_length(keys);
        if h.hd.nkeys > 0 {
            let nk = c_int::from((*(*index).rd_index).indnkeyatts);
            let ni = (c_int::from((*(*index).rd_index).indnatts) - nk).min(SIFT_ATTR_MAXCOLS as c_int);
            let nkeys = h.hd.nkeys;
            (h.keyexpr, h.keysort, h.keylen, h.keytype, h.keyinclude, h.keybyval) = (
                pg_alloc_arr!(*mut ExprState, nkeys), pg_alloc_arr!(zero SortSupportData, nkeys),
                pg_alloc_arr!(i16, nkeys), pg_alloc_arr!(pg::Oid, nkeys), pg_alloc_arr!(c_int, nkeys), pg_alloc_arr!(bool, nkeys),
            );
            let indkey = slice_i32((&raw const (*(*index).rd_index).indkey.values).cast::<i16>(), nk + ni);
            let cols = slice_i32(h.col, h.hd.ncols);
            let (ke_s, ks_s, kl_s, kt_s, ki_s, kb_s) = (
                counted_mut(h.keyexpr, nkeys), counted_mut(h.keysort, nkeys), counted_mut(h.keylen, nkeys),
                counted_mut(h.keytype, nkeys), counted_mut(h.keyinclude, nkeys), counted_mut(h.keybyval, nkeys),
            );
            for (i, ke) in pg::foreach::<Expr>(keys).enumerate() {
                let v = if pg::nodeTag(ke.cast()) == NodeTag::T_Var { ke.cast::<Var>() } else { ptr::null_mut() };
                (ke_s[i], kt_s[i], ki_s[i]) = (pg::ExecInitExpr(ke, &raw mut (*n).ss.ps), pg::exprType(ke.cast()), -1);
                if !v.is_null() && (*v).varno == pg::INDEX_VAR as c_int && (*v).varattno > 0 {
                    let cinfo = cols[((*v).varattno - 1) as usize];
                    if cinfo.kind == BM25_COL_VAR {
                        for c in 0..ni as usize {
                            if c_int::from(indkey[nk as usize + c]) == cinfo.attno { ki_s[i] = c as c_int; }
                        }
                    }
                }
                pg::get_typlenbyval(kt_s[i], &raw mut kl_s[i], &raw mut kb_s[i]);
                let ss = &mut ks_s[i];
                (ss.ssup_cxt, ss.ssup_collation, ss.ssup_nulls_first) = (pg::CurrentMemoryContext, pg::DatumGetObjectId(nth_const!(kops, 3 * i + 1)), nth_const!(kops, 3 * i + 2) != 0);
                pg::PrepareSortSupportFromOrderingOp(pg::DatumGetObjectId(nth_const!(kops, 3 * i)), ss);
            }
        }
        for ch in pg::foreach::<Plan>(cs.custom_plans) { (*n).custom_ps = pg::lappend((*n).custom_ps, pg::ExecInitNode(ch, es, ef).cast()); }
        if !(*n).custom_ps.is_null() { h.hd.bitmap = nth_ptr!((*n).custom_ps, 0, c_void); }
        if !explain_only { pg::PredicateLockRelation(heap, (*es).es_snapshot); }
        *o = Bm25aCScanPlanInfo {
            indexoid, heapoid, mode, k: k_val, late_rows, gate, gate_to, ties, group_id: grp,
            secure: pg::list_length(cexpr) > EXPR_SECURE, nqueries: pg::list_length(h.queries),
            nattrs: h.hd.nattr, nsemi: pg::list_length(h.semi) / 4, nkeys: h.hd.nkeys, ncols: h.hd.ncols, ngcols: h.hd.ngcols,
            has_quals: !h.hd.quals.is_null(), has_cuts: !h.cuts.is_null(), has_bitmap: !h.hd.bitmap.is_null(),
            has_param_attrs: h.hd.has_attr_param, explain_only,
        };
        for (dst, c) in counted_mut(a.context.cast::<Bm25aColDesc>(), h.hd.ncols.min(a.count as c_int).max(0)).iter_mut().zip(slice_i32(h.col, h.hd.ncols)) {
            *dst = Bm25aColDesc { kind: c.kind, attno: c.attno, gidx: c.gidx };
        }
        a.slot = ptr::from_mut(h).cast();
    };
    bm25_pg_inspect_scan(a: &mut InspectScan) => {
        let (h, n) = (&*a.scan.cast::<Bm25ScanPg>(), a.node.cast::<CustomScanState>());
        (a.context, a.temporary, a.index, a.heap, a.slot, a.flag) = (h.hd.cxt, h.hd.tmpcx.cast(), h.hd.index, h.hd.heap, (*n).custom_ps.cast(), h.heap_opened);
    };
    bm25_pg_rescan(a: &mut Rescan) => {
        let (h, node) = (&*a.scan.cast::<Bm25ScanPg>(), a.state.cast::<CustomScanState>());
        if !h.hd.group_floor.is_null() { *h.hd.group_floor = f32::NEG_INFINITY; }
        sift_agg_rescan_propagate(node);
        pg::ExecScanReScan(&raw mut (*node).ss);
    };
    bm25_pg_explain_scan(a: &mut ExplainScan) => {
        let (n, h, es) = (a.node.cast::<CustomScanState>(), &*a.scan.cast::<Bm25ScanPg>(), &*a.explain.cast::<ExplainState>());
        let cs = &*(*n).ss.ps.plan.cast::<CustomScan>();
        let dc = pg::set_deparse_context_plan(es.deparse_cxt, (*n).ss.ps.plan, a.state.cast());
        let mut ks: *mut List = ptr::null_mut();
        if a.kind == i64::from(SIFT_MODE_RANKED) {
            for (k, e) in slice_i32(h.keysort, h.hd.nkeys).iter().zip(pg::foreach::<Node>(nth_ptr!(cs.custom_exprs, 3, List))) {
                let dir = if k.ssup_reverse { c" DESC".as_ptr() } else { c"".as_ptr() };
                let nulls = if k.ssup_nulls_first == k.ssup_reverse { c"".as_ptr() } else if k.ssup_nulls_first { c" NULLS FIRST".as_ptr() } else { c" NULLS LAST".as_ptr() };
                ks = pg::lappend(ks, pg::psprintf(c"%s%s%s".as_ptr(), pg::deparse_expression(e, dc, false, false), dir, nulls).cast());
            }
        }
        let cut_list = nth_ptr!(cs.custom_exprs, 4, List);
        let (nsb, exact, lossy) = if !h.hd.bitmap.is_null() && !h.hd.filter.is_null() {
            let f = &*h.hd.filter;
            (i64::from(f.nsb), i64::from(f.exact_pages), i64::from(f.lossy_pages))
        } else { (0, 0, 0) };
        *a = ExplainScan {
            node: h.hd.index.cast(), scan: and_text!(nth_ptr!(cs.custom_exprs, 0, List), dc).cast(),
            state: if !cut_list.is_null() { and_text!(cut_list, dc).cast() } else { ptr::null_mut() },
            explain: ks.cast(), info: h.hd.plan.cast(), value: u64::from((*h.hd.index.cast::<pg::RelationData>()).rd_id), kind: 0,
            count: if h.hd.vis_open { h.vis.heap_checks } else { 0 }, limit: if h.hd.vis_open { h.vis.heap_pages } else { 0 },
            keys: nsb, rows: exact, mode: lossy, verbose: pg::DatumGetInt32(nth_const!(cs.custom_private, SIFT_PRIV_GROUP as usize)) != 0,
            analyze: !h.hd.bitmap.is_null(), costs: es.verbose, buffers: es.analyze,
        };
    };
    bm25_pg_scan_expression(a: &mut ScanExpression) => {
        let (h, sub) = (&mut *a.scan.cast::<Bm25ScanPg>(), a.action as c_int);
        let ec = (*h.node).ss.ps.ps_ExprContext;
        if sub != 0 { pg::ResetExprContext(ec); }
        (*ec).ecxt_scantuple = if sub == 2 && a.valid { h.hd.heapslot.cast() } else { csc_fill_slot(h, a.score as f32, a.max_score as f32).map_or(ptr::null_mut(), PgRef::as_ptr) };
        a.matched = match sub {
            0 => h.hd.quals.is_null() || pg::ExecQual(h.hd.quals.cast(), ec),
            1 => pg::ExecQual(h.cuts, ec) && (!a.valid || pg::ExecQual(h.hd.quals.cast(), ec)),
            2 => pg::ExecQual(h.hd.quals.cast(), ec),
            _ => pg::ExecQual(h.cuts, ec) && pg::ExecQual(h.hd.quals.cast(), ec),
        };
        a.result = if !a.matched { ptr::null_mut() } else if sub == 3 && !(*h.node).ss.ps.ps_ProjInfo.is_null() { pg::ExecProject((*h.node).ss.ps.ps_ProjInfo).cast() } else { (*ec).ecxt_scantuple.cast() };
    };
    bm25_pg_count_slot(a: &mut CountSlot) => {
        let (h, gc, idx) = (&mut *a.scan.cast::<Bm25ScanPg>(), &*a.counts.cast::<CSiftGroupCounts>(), a.index as usize);
        let sl = (*h.node).ss.ss_ScanTupleSlot;
        pg::ExecClearTuple(sl);
        let (ncols, ng) = (h.hd.ncols, h.hd.ngcols as usize);
        let (cols, tts_n, tts_v) = (slice_i32(h.col, ncols), counted_mut((*sl).tts_isnull, ncols), counted_mut((*sl).tts_values, ncols));
        let (gn, gc_cnt, gk) = (slice_i32(gc.nulls, gc.ngroups), slice_i32(gc.counts, gc.ngroups), slice_i32(gc.keys, gc.ngroups * h.hd.ngcols));
        for (i, c) in cols.iter().enumerate() {
            let g = c.gidx as usize;
            let isc = !a.found || c.kind == BM25_COL_COUNT;
            let isn = !isc && ((gn[idx] >> g) & 1) != 0;
            tts_n[i] = isn;
            tts_v[i] = if isc { (if a.found { gc_cnt[idx] } else { a.count }) as Datum } else if isn { 0 } else { attr_to_datum(h.gtype[g], gk[idx * ng + g]) };
        }
        a.slot = pg::ExecStoreVirtualTuple(sl).cast();
    };
    bm25_pg_count_tuples(a: &mut CountTuples) => pg::pgstat_count_index_tuples((*a.scan.cast::<Bm25ScanPg>()).hd.index.cast(), a.count);
    bm25_pg_fetch_epq(a: &mut FetchEpq) => {
        let h = &*a.scan.cast::<Bm25ScanPg>();
        let (epq, rti, mut test) = ((*(*h.node).ss.ps.state).es_epq_active, (*(*h.node).ss.ps.plan.cast::<Scan>()).scanrelid, ptr::null_mut::<TupleTableSlot>());
        a.found = false;
        if pg::epq_take_done(epq, rti, &raw mut test) {
            let nonempty = |s: *mut TupleTableSlot| !s.is_null() && ((*s).tts_flags & pg::TTS_FLAG_EMPTY as u16) == 0;
            let ok = if !test.is_null() { nonempty(test) } else { pg::EvalPlanQualFetchRowMark(epq, rti, h.hd.heapslot.cast()) && nonempty(h.hd.heapslot.cast()) };
            if ok {
                if !test.is_null() { pg::ExecCopySlot(h.hd.heapslot.cast(), test); }
                a.found = true;
            }
        }
    };
    bm25_pg_scan_action(a: &mut ScanAction) => {
        let (sub, h) = (a.action as c_int, a.scan.cast::<Bm25ScanPg>());
        match sub {
            0 => {
                let h = &*h;
                let tbm = { let _g = PgMcxtGuard::switch((*(*h.node).ss.ps.state).es_query_cxt.cast()); pg::MultiExecProcNode(h.hd.bitmap.cast()).cast::<TIDBitmap>() };
                a.state = sift_filter_build(tbm, (pg::work_mem as usize * 1024) as pg::Size, h.hd.cxt);
                pg::tbm_free(tbm);
            }
            1 if a.index < 0 => {
                let h = &*h;
                pg::pgstat_count_index_scan(h.hd.index.cast());
                sift_quarantine_net(h.hd.index, (*(*a.state.cast::<CSiftIndexState>()).dir.cast::<MetaPageFlagsHead>()).flags);
                a.count = i64::from(pg::list_length(h.queries));
            }
            1 => {
                let (h, idx) = (&*h, a.index as usize);
                a.value = pg::ExecEvalExprSwitchContext(nth_ptr!(h.queries, idx, ExprState), (*h.node).ss.ps.ps_ExprContext, &raw mut a.is_null) as u64;
                a.is_array = slice_i32(h.query_any, pg::list_length(h.queries).max(1))[idx];
            }
            2 => {
                let (h, idx) = (&*h, a.index as usize);
                let p = slice_i32(h.attr_param, h.hd.nattr)[idx];
                a.is_null = !p.is_null();
                if a.is_null {
                    a.value = pg::ExecEvalExprSwitchContext(p, (*h.node).ss.ps.ps_ExprContext, &raw mut a.is_array) as u64;
                    a.size = u64::from(slice_i32(h.attr_ptype, h.hd.nattr)[idx]);
                }
            }
            3 => { let h = &mut *h; sift_vis_begin(&raw mut h.vis, h.hd.heap, (*(*h.node).ss.ps.state).es_snapshot.cast(), h.hd.index, a.value as u32); }
            4 => match a.index as c_int {
                9 => {
                    #[cfg(feature = "testing")]
                    if sift_test_export_gate { sift_test_wait(5); }
                }
                0 => a.count = i64::from((*a.data.cast::<ParallelContext>()).nworkers),
                kind => {
                    let hh = &mut *a.state.cast::<Bm25ScanPg>();
                    hh.par = CSiftPar { sh: a.result.cast(), area: (*(*a.scan.cast::<CustomScanState>()).ss.ps.state).es_query_dsa.cast() };
                    a.count = if kind != 3 { i64::from((*a.data.cast::<ParallelContext>()).nworkers) } else { 0 };
                    a.value = if kind != 3 { u64::from(sift_vis_nblocks(hh.hd.heap)) } else { 0 };
                }
            },
            5 if a.index == 0 => a.is_null = sift_prefetch,
            5 => { pg::PrefetchBuffer(a.scan.cast(), pg::ForkNumber::MAIN_FORKNUM, a.value as pg::BlockNumber); a.is_null = false; }
            6 => a.state = csc_index_text(&mut *h).map_or(ptr::null_mut(), |p| p.as_ptr().cast()),
            7 => {
                let h = &mut *h;
                let fn_ptr: *const Option<unsafe extern "C" fn(*mut c_void, *mut CItemPointerData, bool, *mut *mut Varlena) -> bool> = (&raw const a.state).cast();
                (h.hd.vcb, h.hd.varg) = (fn_ptr.read(), a.data.cast());
            }
            _ => {}
        }
    };
    bm25_pg_semi_info(a: &mut SemiInfo) => {
        let (h, i) = (&*a.scan.cast::<Bm25ScanPg>(), a.index as usize);
        let (es, qs) = ((*h.node).ss.ps.state, nth_ptr!(h.semi, 4 * i + 3, List));
        let key = if !pg::contain_mutable_functions(qs.cast()) && !csc_has_param(qs.cast(), ptr::null_mut()) { pg::nodeToString(qs.cast()).cast() } else { ptr::null_mut() };
        *a = SemiInfo {
            scan: a.scan, estate: es.cast(), snapshot: (*es).es_snapshot.cast(), context: (*es).es_query_cxt.cast(), quals: qs.cast(), key,
            relid: u64::from(pg::DatumGetObjectId(nth_const!(h.semi, 4 * i))), index: 0,
            column: nth_const!(h.semi, 4 * i + 1) as i64, attribute: nth_const!(h.semi, 4 * i + 2) as i64,
        };
    };
    bm25_pg_semi_begin(a: &mut SemiBegin) => {
        let heap = a.heap.cast::<pg::RelationData>();
        a.scan = pg::table_beginscan(heap, a.snapshot.cast(), 0, ptr::null_mut()).cast();
        a.qual = pg::ExecPrepareQual(a.quals.cast(), a.estate.cast()).cast();
        a.type_id = u64::from((*pg::TupleDescAttr((*heap).rd_att, (a.column - 1) as usize)).atttypid);
    };
    bm25_pg_semi_next(a: &mut SemiNext) => {
        (a.found, a.valid) = (pg::table_scan_getnextslot(a.scan.cast(), ScanDirection::ForwardScanDirection, a.slot.cast()), false);
        if a.found {
            let (ec, mut isn) = (a.context.cast::<pg::ExprContext>(), false);
            pg::ResetExprContext(ec);
            (*ec).ecxt_scantuple = a.slot.cast();
            if pg::ExecQual(a.qual.cast(), ec) {
                let d = pg::slot_getattr(a.slot.cast(), a.column as c_int, &mut isn);
                if !isn { (a.valid, a.index) = (true, sift_attr_datum(a.value as pg::Oid, d)); }
            }
        }
    };
    bm25_pg_append_attribute(a: &mut AppendAttribute) => {
        let h = &mut *a.scan.cast::<Bm25ScanPg>();
        let needed = (h.hd.nattr as usize + 1) * size_of::<CSiftAttrTest>();
        let at = if h.hd.attr_ptr.is_null() { pg::MemoryContextAlloc((*(*h.node).ss.ps.state).es_query_cxt, needed as pg::Size) } else { pg::repalloc(h.hd.attr_ptr.cast(), needed as pg::Size) }.cast::<CSiftAttrTest>();
        h.hd.attr_ptr = at;
        let idx = h.hd.nattr as usize;
        h.hd.nattr += 1;
        counted_mut(at, h.hd.nattr)[idx] = CSiftAttrTest { col: a.column as c_int, op: SIFT_AT_IN, v: 0, set: a.data.cast(), nset: a.kind as c_int };
    };
    bm25_pg_key_action(a: &mut KeyAction) => {
        let h = &mut *a.scan.cast::<Bm25ScanPg>();
        let nk = h.hd.nkeys;
        match a.action as c_int {
            0 => {
                (h.kkey, h.knull, h.hd.kincluded, h.kbytes) = (pg_alloc_arr!(Datum, nk), pg_alloc_arr!(bool, nk), false, 0);
                h.hd.kincluded = slice_i32(h.keyinclude, nk).iter().any(|&v| v >= 0);
                *a = KeyAction { scan: a.scan, slot: h.kkey.cast(), key: h.knull.cast(), data: h.keyinclude.cast(), output: h.keytype.cast(), ..KeyAction::default() };
            }
            1 => {
                let ec = (*h.node).ss.ps.ps_ExprContext;
                let _g = PgMcxtGuard::switch((*ec).ecxt_per_tuple_memory.cast());
                let i = a.index as usize;
                counted_mut(h.kkey, nk)[i] = pg::ExecEvalExpr(slice_i32(h.keyexpr, nk)[i], ec, &raw mut counted_mut(h.knull, nk)[i]);
            }
            2 => {
                let (ra, rb) = (a.key.cast::<KeyedScanRow>(), &*a.data.cast::<KeyedScanRow>());
                let _g = PgMcxtGuard::switch((*(*h.node).ss.ps.ps_ExprContext).ecxt_per_tuple_memory.cast());
                let (ak, an) = if !ra.is_null() { (slice_i32((*ra).key, nk), slice_i32((*ra).isnull, nk)) } else { (slice_i32(h.kkey, nk), slice_i32(h.knull, nk)) };
                let (bk, bn, ks) = (slice_i32(rb.key, nk), slice_i32(rb.isnull, nk), counted_mut(h.keysort, nk));
                let mut cmp = 0;
                for i in 0..nk as usize {
                    cmp = pg::ApplySortComparator(ak[i], an[i], bk[i], bn[i], &raw mut ks[i]);
                    if cmp != 0 { break; }
                }
                a.index = i64::from(cmp);
            }
            3 => {
                let r = {
                    let _g = PgMcxtGuard::switch(h.hd.kcx);
                    let nkeys = nk as usize;
                    let r = pg::palloc((size_of::<KeyedScanRow>() + nkeys * (size_of::<Datum>() + size_of::<bool>())) as pg::Size).cast::<KeyedScanRow>();
                    ((*r).tid, (*r).key) = (sift_key_to_tid(a.value), r.add(1).cast());
                    (*r).isnull = (*r).key.add(nkeys).cast();
                    let (kn, kk, kb, kl) = (slice_i32(h.knull, nk), slice_i32(h.kkey, nk), slice_i32(h.keybyval, nk), slice_i32(h.keylen, nk));
                    let (rn, rk) = (counted_mut((*r).isnull, nkeys), counted_mut((*r).key, nkeys));
                    for i in 0..nkeys {
                        rn[i] = kn[i];
                        let v = if kn[i] { 0 } else { pg::datumCopy(kk[i], kb[i], c_int::from(kl[i])) };
                        rk[i] = v;
                        if !kb[i] && !kn[i] { h.kbytes += pg::GetMemoryChunkSpace(pg::DatumGetPointer(v)); }
                    }
                    r
                };
                let used = a.size as usize * (2 * (32 + nk as usize * 9) + 80) + h.kbytes;
                bm25_budget_check(used, pg::work_mem, c"a search ordered by keys and score".as_ptr(), c"work_mem".as_ptr(), c"add a LIMIT, or order by fewer matches".as_ptr());
                a.context = r.cast();
            }
            4 => {
                let r = a.key.cast::<KeyedScanRow>();
                for ((&bv, &isn), &kv) in slice_i32(h.keybyval, nk).iter().zip(slice_i32((*r).isnull, nk)).zip(slice_i32((*r).key, nk)) {
                    if !bv && !isn {
                        let p = pg::DatumGetPointer(kv);
                        h.kbytes -= pg::GetMemoryChunkSpace(p);
                        pg::pfree(p);
                    }
                }
                pg::pfree(r.cast());
            }
            11 => {
                let (mut tid, mut sc) = (CItemPointerData::default(), 0.0f32);
                a.flag = sift_rank_next(&mut *h.hd.rank, &mut tid, &mut sc);
                if a.flag { (a.value, a.score) = (sift_key_from_tid(tid), f64::from(sc)); }
            }
            _ => {}
        }
    };
}
