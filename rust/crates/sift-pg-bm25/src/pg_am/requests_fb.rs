//! Fallback scan and planner `bm25_pg_*` request handlers.

use super::requests_scan::nth_ptr;
use super::*;
use crate::index_access::requests::{
    BindClause, CostScan, FallbackInit, FallbackScan, InspectClause, MakeScan, PlanClauses, PublishPath,
    ScoreReferences,
};
use crate::planner_maintenance::exports_plan::{
    CScoreRefs, reads_score_of, score_exprs, score_outputs, score_walker, sift_index_matches_key,
};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::view::{counted_mut, slice_i32};
use sift_pg_sys::pg::{
    self, Const, CustomPath, CustomScan, CustomScanState, EState, ExprState, FuncExpr, IndexOptInfo, List, Node,
    NodeTag, OpExpr, Path, PlannerInfo, RelOptInfo, RestrictInfo, ScalarArrayOpExpr, ScanDirection,
};

bm25_req_exports! {
    bm25_pg_fallback_init(a: &mut FallbackInit) => {
        if a.action == 1 {
            let h = &mut *a.scan.cast::<Bm25ScanPg>();
            (h.hd.heapslot, h.loadslot, h.rowslot, h.hd.cxt) = (a.heap_slot.cast(), a.load_slot.cast(), a.row_slot.cast(), a.context);
        } else {
            let (n, es) = (a.scan.cast::<CustomScanState>(), a.heap_slot.cast::<EState>());
            let (cs, h) = (&*(*n).ss.ps.plan.cast::<CustomScan>(), &mut *pg_alloc_arr!(zero Bm25ScanPg, 1));
            let (cexpr, cpriv) = (cs.custom_exprs, cs.custom_private);
            let ds = pg::ExecInitExprList(nth_ptr!(cexpr, 0, List), &raw mut (*n).ss.ps);
            let qs = pg::ExecInitExprList(nth_ptr!(cexpr, 1, List), &raw mut (*n).ss.ps);
            let sec = nth_ptr!(cexpr, 2, List);
            let nclause = pg::list_length(ds);
            let nc = nclause.max(1);
            h.hd.heap = (*n).ss.ss_currentRelation.cast();
            h.hd.quals = pg::ExecInitQual(pg::list_concat_copy(sec, nth_ptr!(cexpr, 3, List)), &raw mut (*n).ss.ps).cast();
            (h.node, h.secure_expr, h.cuts, h.nclause) = (n, pg::ExecInitQual(sec, &raw mut (*n).ss.ps), pg::ExecInitQual(nth_ptr!(cexpr, 4, List), &raw mut (*n).ss.ps), nclause);
            (h.fb_doc, h.fb_query, h.fb_any, h.fb_index, h.fb_an, h.fb_q) = (
                pg_alloc_arr!(zero *mut ExprState, nc), pg_alloc_arr!(zero *mut ExprState, nc), pg_alloc_arr!(zero bool, nc),
                pg_alloc_arr!(zero pg::Oid, nc), pg_alloc_arr!(zero *mut SiftAnalyzer, nc), pg_alloc_arr!(zero *mut SiftQuery, nc),
            );
            let (p0, p1) = (nth_ptr!(cpriv, 0, List), nth_ptr!(cpriv, 1, List));
            let (fd, fq, fa, fi) = (counted_mut(h.fb_doc, nclause), counted_mut(h.fb_query, nclause), counted_mut(h.fb_any, nclause), counted_mut(h.fb_index, nclause));
            for i in 0..nclause as usize {
                (fd[i], fq[i], fa[i], fi[i]) = (nth_ptr!(ds, i, ExprState), nth_ptr!(qs, i, ExprState), (*pg::list_nth_cell(p0, i)).int_value != 0, (*pg::list_nth_cell(p1, i)).oid_value);
            }
            csc_init_cols(h, cs, 0);
            let need_max = slice_i32(h.col, h.hd.ncols).iter().any(|c| c.kind == BM25_COL_MAX_SCORE);
            *a = FallbackInit {
                scan: ptr::from_mut(h).cast(), heap_slot: h.hd.heap.cast(), load_slot: (&raw mut (*es).es_tupleTable).cast(),
                row_slot: (*es).es_query_cxt.cast(), context: (*es).es_snapshot.cast(), node: (&raw const pg::TTSOpsMinimalTuple).cast_mut().cast(),
                action: 0, count: i64::from(h.nclause), valid: need_max,
            };
        }
    };
    bm25_pg_bind_clause(a: &mut BindClause) => {
        if a.action == -1 {
            let o = &*sift_index_options(a.scan.cast());
            (a.k1, a.b) = (f64::from(o.k1 as f32), f64::from(o.b as f32));
        } else if a.action == -2 {
            let (h, idx) = (&mut *a.scan.cast::<Bm25ScanPg>(), a.index as usize);
            (counted_mut(h.fb_an, h.nclause)[idx], counted_mut(h.fb_q, h.nclause)[idx]) = (a.clause.cast(), a.data.cast());
        } else {
            let (h, idx, mut isn) = (&*a.scan.cast::<Bm25ScanPg>(), a.action as usize, false);
            let d = pg::ExecEvalExprSwitchContext(slice_i32(h.fb_query, h.nclause)[idx], (*h.node).ss.ps.ps_ExprContext, &raw mut isn);
            *a = BindClause { scan: a.scan, clause: h.hd.cxt.cast(), value: d as u64, type_id: u64::from(slice_i32(h.fb_index, h.nclause)[idx]), valid: isn, flag: slice_i32(h.fb_any, h.nclause)[idx], ..BindClause::default() };
        }
    };
    bm25_pg_fallback_scan(a: &mut FallbackScan) => {
        let (h, sub) = (&mut *a.scan.cast::<Bm25ScanPg>(), a.action as c_int);
        let ec = (*h.node).ss.ps.ps_ExprContext;
        (a.matched, a.slot) = (false, ptr::null_mut());
        match sub {
            0 => {
                if a.valid { let _g = PgMcxtGuard::switch(h.hd.cxt); h.fb_rows = pg::tuplestore_begin_heap(true, false, pg::work_mem); }
                (h.fb_saved_slot, h.hd.heapslot) = (h.hd.heapslot.cast(), h.loadslot.cast());
                h.fb_scan = pg::table_beginscan(h.hd.heap.cast(), (*(*h.node).ss.ps.state).es_snapshot, 0, ptr::null_mut());
            }
            1 => {
                while pg::table_scan_getnextslot(h.fb_scan, ScanDirection::ForwardScanDirection, h.loadslot) {
                    pg::CHECK_FOR_INTERRUPTS();
                    pg::ResetExprContext(ec);
                    (*ec).ecxt_scantuple = csc_fill_slot(h, 0.0, 0.0).map_or(ptr::null_mut(), PgRef::as_ptr);
                    if !pg::ExecQual(h.secure_expr, ec) { continue; }
                    if a.valid && pg::ExecQual(h.hd.quals.cast(), ec) {
                        pg::ExecClearTuple(h.rowslot);
                        (*(*h.rowslot).tts_values, *(*h.rowslot).tts_isnull) = (pg::PointerGetDatum(&raw mut (*h.loadslot).tts_tid), false);
                        pg::tuplestore_puttupleslot(h.fb_rows, pg::ExecStoreVirtualTuple(h.rowslot));
                    }
                    a.matched = true;
                    break;
                }
            }
            2 => {
                if !h.fb_scan.is_null() { pg::table_endscan(h.fb_scan); }
                (h.fb_scan, h.hd.heapslot) = (ptr::null_mut(), h.fb_saved_slot.cast());
                pg::ExecClearTuple(h.loadslot);
            }
            3 => {
                let (idx, mut isn) = (a.count as usize, false);
                let d = pg::ExecEvalExprSwitchContext(slice_i32(h.fb_doc, h.nclause)[idx], ec, &raw mut isn);
                *a = FallbackScan { scan: a.scan, slot: (*ec).ecxt_per_tuple_memory.cast(), context: slice_i32(h.fb_an, h.nclause)[idx].cast(), value: d as u64, valid: false, matched: !isn, ..FallbackScan::default() };
            }
            4 if !h.fb_rows.is_null() && pg::tuplestore_gettupleslot(h.fb_rows, true, false, h.rowslot) => {
                let mut isn = false;
                let mut tid = *pg::DatumGetPointer::<pg::ItemPointerData>(pg::slot_getattr(h.rowslot, 1, &mut isn));
                let sv = h.hd.heapslot;
                if !pg::table_tuple_fetch_row_version(h.hd.heap.cast(), &raw mut tid, (*(*h.node).ss.ps.state).es_snapshot, h.loadslot) {
                    pg::raise(|| { let _ = pg::errmsg_internal(c"sift: the score scan lost a row it kept".as_ptr()); });
                }
                h.hd.heapslot = h.loadslot.cast();
                pg::ResetExprContext(ec);
                (*ec).ecxt_scantuple = csc_fill_slot(h, 0.0, 0.0).map_or(ptr::null_mut(), PgRef::as_ptr);
                (h.hd.heapslot, a.matched) = (sv, true);
            }
            5 | 7 | 8 => {
                let rows = h.fb_rows;
                if sub != 5 { h.fb_rows = ptr::null_mut(); }
                *a = FallbackScan { scan: a.scan, slot: rows.cast(), context: h.hd.cxt, data: h.rowslot.cast(), ..FallbackScan::default() };
            }
            6 => {
                let sl = (*h.node).ss.ss_ScanTupleSlot;
                let vals = counted_mut((*sl).tts_values, h.hd.ncols);
                for (i, c) in slice_i32(h.col, h.hd.ncols).iter().enumerate() {
                    if c.kind == BM25_COL_SCORE || c.kind == BM25_COL_MAX_SCORE {
                        let v = if c.kind == BM25_COL_SCORE { a.score } else { a.max_score };
                        vals[i] = sift_pg_base::pg::float4::datum(f64::from(v as f32));
                    }
                }
                a.matched = pg::ExecQual(h.cuts, ec);
                a.slot = if a.matched { sl.cast() } else { ptr::null_mut() };
            }
            9 => (*ec).ecxt_scantuple = csc_fill_slot(h, 0.0, 0.0).map_or(ptr::null_mut(), PgRef::as_ptr),
            _ => {}
        }
    };
    bm25_pg_plan_clauses(a: &mut PlanClauses) => {
        let (rel, cap, mut n) = (&*a.relation.cast::<RelOptInfo>(), a.capacity as usize, 0usize);
        let (secs, ps, rs) = (counted_mut(a.security_levels.cast::<pg::Index>(), cap), counted_mut(a.pseudo.cast::<bool>(), cap), counted_mut(a.reads_score.cast::<bool>(), cap));
        for ri in pg::foreach::<RestrictInfo>(a.clauses.cast()) {
            if n < cap {
                (secs[n], ps[n], rs[n]) = ((*ri).security_level, (*ri).pseudoconstant, reads_score_of((*ri).clause.cast::<sift_abi::PgNode>().as_ref(), rel.relid));
            }
            n += 1;
        }
        (a.count, a.security_level) = (n as i64, u64::from((*a.root.cast::<PlannerInfo>()).qual_security_level));
    };
    bm25_pg_inspect_clause(a: &mut InspectClause) => {
        let rel = &*a.relation.cast::<RelOptInfo>();
        let c = (*nth_ptr!(a.clauses.cast::<List>(), a.index as usize, RestrictInfo)).clause.cast::<Node>();
        let cat = &*sift_pg_base::pg::externs::sift_catalog();
        let (mut doc, mut q, mut ix, mut ia) = (ptr::null_mut::<Node>(), ptr::null_mut::<Node>(), 0 as pg::Oid, false);
        let args = match pg::nodeTag(c.cast()) {
            NodeTag::T_OpExpr if (*c.cast::<OpExpr>()).opno == cat.match_op => (*c.cast::<OpExpr>()).args,
            NodeTag::T_FuncExpr if (*c.cast::<FuncExpr>()).funcid == cat.match_func => (*c.cast::<FuncExpr>()).args,
            NodeTag::T_FuncExpr if (*c.cast::<FuncExpr>()).funcid == cat.match_idx_func => {
                let al = (*c.cast::<FuncExpr>()).args;
                let third = nth_ptr!(al, 2, Node);
                if pg::nodeTag(third.cast()) == NodeTag::T_Const && !(*third.cast::<Const>()).constisnull {
                    ix = pg::DatumGetObjectId((*third.cast::<Const>()).constvalue);
                    al
                } else { ptr::null_mut() }
            }
            NodeTag::T_ScalarArrayOpExpr if (*c.cast::<ScalarArrayOpExpr>()).useOr && (*c.cast::<ScalarArrayOpExpr>()).opno == cat.match_op => {
                ia = true;
                (*c.cast::<ScalarArrayOpExpr>()).args
            }
            _ => ptr::null_mut(),
        };
        let m = if !args.is_null() {
            (doc, q) = (nth_ptr!(args, 0, Node), nth_ptr!(args, 1, Node));
            !pg::contain_var_clause(q) && !pg::contain_volatile_functions(q) && !pg::contain_volatile_functions(doc)
        } else { false };
        let (mut os, mut fs, mut k) = (ptr::null_mut::<pg::Oid>(), ptr::null_mut::<bool>(), 0i64);
        if m && ix == 0 && pg::list_length(rel.indexlist) > 0 {
            let cap = pg::list_length(rel.indexlist);
            (os, fs) = (pg_alloc_arr!(pg::Oid, cap), pg_alloc_arr!(bool, cap));
            let (os_s, fs_s) = (counted_mut(os, cap), counted_mut(fs, cap));
            for ii in pg::foreach::<IndexOptInfo>(rel.indexlist) {
                if !(*ii).hypothetical && ((*ii).indpred.is_null() || (*ii).predOK) && sift_index_matches_key(ii.cast::<sift_abi::HostIndexOptInfo>().as_ref(), doc.cast::<sift_abi::PgNode>().as_ref()) {
                    (os_s[k as usize], fs_s[k as usize]) = ((*ii).indexoid, (*ii).indpred.is_null());
                    k += 1;
                }
            }
        }
        *a = InspectClause { relation: a.relation, clauses: a.clauses, document: c.cast(), query: doc.cast(), expression: q.cast(), args: os.cast(), output: fs.cast(), oid: u64::from(ix), index: 0, kind: k, valid: m, flag: ia };
    };
    bm25_pg_score_references(a: &mut ScoreReferences) => {
        let rel = &*a.relation.cast::<RelOptInfo>();
        let mut refs = CScoreRefs { relid: rel.relid, found: score_exprs(a.root.as_ref(), a.relation.cast::<sift_abi::HostRelOptInfo>().as_ref()) };
        score_walker(a.node.as_ref(), &mut refs);
        *a = ScoreReferences { root: ptr::null_mut(), relation: ptr::null_mut(), target: ptr::null_mut(), expressions: ptr::null_mut(), refs: (*rel.reltarget).exprs.cast(), output: refs.found.cast(), count: i64::from(rel.relid), node: ptr::null_mut() };
    };
    bm25_pg_make_scan(a: &mut MakeScan) => {
        let cs = pg::newNode::<CustomScan>(NodeTag::T_CustomScan);
        (*cs).scan.plan.targetlist = score_outputs(a.root.as_ref(), a.relation.cast::<sift_abi::HostRelOptInfo>().as_ref(), a.clauses.cast::<sift_abi::PgList>().as_ref()).cast();
        ((*cs).scan.scanrelid, (*cs).flags, (*cs).custom_scan_tlist, (*cs).methods) = ((*a.relation.cast::<RelOptInfo>()).relid, (*a.target.cast::<CustomPath>()).flags, a.expressions.cast(), &sift_fallback_plan_methods.0);
        (*cs).custom_private = pg::list_make2_impl(NodeTag::T_List, pg::ListCell { ptr_value: a.scan.cast() }, pg::ListCell { ptr_value: a.output.cast() });
        a.root = (&raw mut (*cs).scan.plan).cast();
    };
    bm25_pg_cost_scan(a: &mut CostScan) => {
        let rel = a.relation.cast::<RelOptInfo>();
        let mut seq = core::mem::MaybeUninit::<Path>::zeroed();
        let sp = seq.as_mut_ptr();
        ((*sp).type_, (*sp).parent, (*sp).pathtarget) = (NodeTag::T_Path, rel, (*rel).reltarget);
        pg::cost_seqscan(sp, a.root.cast(), rel, ptr::null_mut());
        *a = CostScan { total_cost: (*sp).total_cost, tuples: (*rel).tuples, rows: (*rel).rows, operator_cost: pg::cpu_operator_cost, root: ptr::null_mut(), relation: ptr::null_mut(), tuple_cost_bits: pg::cpu_tuple_cost.to_bits() };
    };
    bm25_pg_publish_path(a: &mut PublishPath) => {
        let (rel, cp) = (a.relation.cast::<RelOptInfo>(), pg::newNode::<CustomPath>(NodeTag::T_CustomPath));
        ((*cp).path.pathtype, (*cp).path.parent, (*cp).path.pathtarget, (*cp).path.rows) = (NodeTag::T_CustomScan, rel, (*rel).reltarget, (*rel).rows);
        ((*cp).path.startup_cost, (*cp).path.total_cost, (*cp).flags, (*cp).methods) = (a.startup, a.total, pg::CUSTOMPATH_SUPPORT_PROJECTION, &sift_fallback_path_methods.0);
        (*rel).pathlist = pg::list_make1_impl(NodeTag::T_List, pg::ListCell { ptr_value: cp.cast() });
        (*rel).partial_pathlist = ptr::null_mut();
    };
}
