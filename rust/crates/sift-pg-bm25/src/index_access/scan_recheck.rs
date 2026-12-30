use crate::SiftAnalyzerConfig;
use crate::analyze::sift_analyzer_config_default;
use crate::analyze_api::sift_analyzer_create;
use crate::bm25::{
    sift_analyzer_config_lookup_index, sift_explain_begin, sift_explain_end, sift_explain_index,
    sift_explain_int, sift_vis_fetch,
};
#[cfg(feature = "testing")]
use crate::bm25::{sift_mem_budget_bytes, sift_mem_init_sub};
use crate::consts::{SIFT_MODE_COUNT, SIFT_SEMI_MAX_SET, SIFT_SEMI_OVER};
use crate::dispatch::eval::eval_vis_sb_mask;
use crate::dispatch::pos_text_slice;
use crate::entry::cache_api::{sift_semi_cache_get, sift_semi_cache_put};
use crate::eval::sift_plan_stats;
use crate::eval_abi::CSiftPlanStats;
use crate::guard::opt_slice;
use crate::host::pg_mcxt_reset;
use crate::index_access::doc::sift_attr_array_set;
use crate::index_access::fallback::sift_rs_bm25a_fb_select_key_index;
use crate::index_access::guarded_status;
use crate::index_access::host::system::{bm25a_check_interrupts_try, bm25a_limit, bm25a_rel_name};
use crate::index_access::ranges_exec::check_st;
use crate::index_access::requests::Request;
use crate::index_access::scan_exec::{CScanHead, SIFT_MODE_RANKED};
use crate::index_access::scan_init::bm25a_csc_ranked_vis;
use crate::index_access::{guarded_call, requests};
use crate::phrase_api::{sift_plan_recheck, sift_plan_recheck_possible};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, CreateExprContext, ExecDropSingleTupleTableSlot, ExecEndNode,
    ExplainPropertyBool, ExplainPropertyFloat, ExplainPropertyInteger, ExplainPropertyList,
    ExplainPropertyText, FreeExprContext, MemoryContextDelete, copyObjectImpl, index_close,
    index_open, lappend, lappend_int, lappend_oid, list_append_unique, list_concat,
    list_concat_copy, list_copy, makeTargetEntry, palloc, pfree, pg_detoast_datum_packed,
    pull_var_clause, sift_rel_must_exist, table_close, table_open, table_slot_create,
    tuplestore_end, tuplestore_rescan,
};
use crate::planner_maintenance::plan::ast::node_inspect;
use crate::query_api::{sift_doc_open, sift_query_analyze, sift_query_parse, sift_query_parse_any};
use crate::rank_api::sift_rank_tied;
use crate::seg_abi::{
    CItemPointerData, CSiftAttrTest, SIFT_AT_IN, SIFT_AT_NOT_IN, SIFT_SB_PAGES, SIFT_SB_SHIFT,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostSlot, PgList, SiftErrBuf, SiftStatus};
use sift_bm25::{SIFT_DEFAULT_B, SIFT_DEFAULT_K1};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_XI_KEEP;
use sift_pg_base::abi::engine::CSiftVis;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::sys::pg_layout;
const SIFT_XI_SUB: c_int = 2;
#[inline]
fn attr_datum_rs(typid: u32, d: u64) -> i64 {
    match typid {
        16 => i64::from((d & 0xFF) != 0),
        21 => i64::from(d as i16),
        23 | 1082 => i64::from(d as i32),
        _ => d as i64,
    }
}
pub(crate) unsafe fn cscan_end_rs(pg_handles: *mut CScanHead, node: *mut sift_abi::PgNode) {
    let _ = unsafe {
        guarded_call(|| {
            let a = requests::InspectScan::run_infallible(|r| {
                r.scan = pg_handles.cast();
                r.node = node.cast();
            });
            let (cxt, tmpcx, idx, heap, cps, heap_opened) =
                (a.context, a.temporary, a.index, a.heap, a.slot, a.flag);
            #[cfg(feature = "testing")]
            {
                let mut tr = [0usize; 32];
                let bud =
                    sift_mem_budget_bytes(sift_pg_base::pg::BudgetKind::WORK_MEM.as_raw(), 1, 1);
                sift_mem_init_sub(
                    tr.as_mut_ptr().cast(),
                    c"bm25_search".as_ptr(),
                    cxt.cast(),
                    false,
                    bud,
                );
                crate::bm25::sift_mem_assert_within(tr.as_mut_ptr().cast());
            }
            for ch in list_iter_ptr::<c_void>(cps.cast()) {
                ExecEndNode(ch.cast());
            }
            index_close(idx.cast(), sift_pg_base::pg::LockMode::NO_LOCK.as_raw());
            if heap_opened {
                table_close(heap.cast(), 0);
            }
            MemoryContextDelete(tmpcx.cast());
            MemoryContextDelete(cxt.cast());
            pfree(pg_handles.cast());
        })
    };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_explain_rs(
    node: *mut sift_abi::PgNode,
    pg_handles: *mut CScanHead,
    ancestors: *mut c_void,
    es: *mut sift_abi::PgExplainState,
    mode: c_int,
    k: i64,
    ties: bool,
    nattr_disp: c_int,
    gated: bool,
    gate: f64,
    gate_to: f64,
    secure: bool,
    nsearches: i64,
    nkeys: c_int,
    kpasses: i64,
    tot: &sift_bm25::planner_rules::CScanTotals,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let a = requests::ExplainScan::run_checked(|r| {
                r.node = node.cast();
                r.scan = pg_handles.cast();
                r.state = ancestors.cast();
                r.explain = es.cast();
                r.kind = i64::from(mode);
            });
            let (idx, q_str, sf_str, ks_list, plan_p, idx_oid) = (
                a.node,
                a.scan.cast::<c_char>(),
                a.state.cast::<c_char>(),
                a.explain,
                a.info,
                a.value as u32,
            );
            let (has_grp, has_bm, es_verbose, es_analyze) =
                (a.verbose, a.analyze, a.costs, a.buffers);
            ExplainPropertyText(c"Index".as_ptr(), bm25a_rel_name(idx.cast()), es);
            sift_explain_index(es, idx_oid);
            ExplainPropertyText(c"Query".as_ptr(), q_str, es);
            if !sf_str.is_null() {
                ExplainPropertyText(c"Score Filter".as_ptr(), sf_str, es);
            }
            if mode == SIFT_MODE_RANKED {
                let sl = lappend(
                    ks_list.cast(),
                    crate::host::ffi_input(c"score DESC".as_ptr()),
                );
                ExplainPropertyList(c"Sort Key".as_ptr(), sl.cast(), es);
                if k > 0 {
                    ExplainPropertyInteger(c"Candidate Limit Hint".as_ptr(), ptr::null(), k, es);
                }
                if ties {
                    ExplainPropertyBool(c"Includes Ties".as_ptr(), true, es);
                }
                if has_grp {
                    ExplainPropertyBool(c"Shared Score Threshold".as_ptr(), true, es);
                }
                if nattr_disp > 0 {
                    ExplainPropertyInteger(
                        c"Included-Column and Join Tests".as_ptr(),
                        ptr::null(),
                        i64::from(nattr_disp),
                        es,
                    );
                }
                if has_bm && gated && es_verbose {
                    ExplainPropertyFloat(
                        c"Filter Mask Match Threshold".as_ptr(),
                        ptr::null(),
                        gate,
                        0,
                        es,
                    );
                    if !gate_to.is_infinite() {
                        ExplainPropertyFloat(
                            c"Filter Mask Match Cap".as_ptr(),
                            ptr::null(),
                            gate_to,
                            0,
                            es,
                        );
                    }
                }
            }
            if es_analyze && !secure {
                let mut tt = *tot;
                if !plan_p.is_null() {
                    let ps: &CSiftPlanStats = &*sift_plan_stats(plan_p.cast());
                    tt.searches += ps.searches;
                    tt.sb_scanned += ps.sb_scanned;
                    tt.blocks_scored += ps.blocks_scored;
                    tt.blocks_skipped += ps.blocks_skipped;
                    tt.candidates += ps.candidates;
                    tt.verified += ps.verified;
                }
                tt.heap_checks += a.count;
                tt.heap_pages += a.limit;
                tt.filter_sbs += a.keys;
                tt.filter_exact += a.rows;
                tt.filter_lossy += a.mode;
                let mut ln = [0usize; 16];
                let lp = ln.as_mut_ptr().cast();
                sift_explain_begin(lp, es, c"Search Work".as_ptr());
                sift_explain_int(
                    lp,
                    c"Index Searches".as_ptr(),
                    ptr::null(),
                    c"index searches".as_ptr(),
                    nsearches,
                    SIFT_XI_KEEP,
                );
                if nkeys > 0 {
                    sift_explain_int(
                        lp,
                        c"Key Passes".as_ptr(),
                        ptr::null(),
                        c"key passes".as_ptr(),
                        kpasses,
                        SIFT_XI_KEEP,
                    );
                }
                sift_explain_int(
                    lp,
                    c"Superblocks Scanned".as_ptr(),
                    ptr::null(),
                    c"superblocks".as_ptr(),
                    tt.sb_scanned,
                    SIFT_XI_KEEP,
                );
                let emit = |items: &[(&core::ffi::CStr, &core::ffi::CStr, i64, c_int)]| {
                    for &(lbl, key, val, fl) in items {
                        sift_explain_int(lp, lbl.as_ptr(), ptr::null(), key.as_ptr(), val, fl);
                    }
                };
                if mode == SIFT_MODE_RANKED {
                    if tt.searches > 1 {
                        emit(&[(
                            c"Ranking Searches",
                            c"ranking searches",
                            tt.searches,
                            SIFT_XI_KEEP,
                        )]);
                    }
                    emit(&[
                        (
                            c"Blocks Scored",
                            c"blocks scored",
                            tt.blocks_scored,
                            SIFT_XI_KEEP,
                        ),
                        (
                            c"Blocks Skipped",
                            c"skipped",
                            tt.blocks_skipped,
                            SIFT_XI_SUB | SIFT_XI_KEEP,
                        ),
                    ]);
                }
                if mode != SIFT_MODE_COUNT || tt.candidates > 0 {
                    emit(&[(
                        c"Candidate Rows",
                        c"candidate rows",
                        tt.candidates,
                        SIFT_XI_KEEP,
                    )]);
                }
                emit(&[
                    (c"Heap Checks", c"heap checks", tt.heap_checks, 0),
                    (c"Heap Pages", c"heap pages", tt.heap_pages, 0),
                ]);
                sift_explain_end(lp);
                if has_bm {
                    sift_explain_begin(lp, es, c"Filter Mask".as_ptr());
                    emit(&[
                        (
                            c"Filter Superblocks",
                            c"superblocks",
                            tt.filter_sbs,
                            SIFT_XI_KEEP,
                        ),
                        (
                            c"Exact Filter Pages",
                            c"exact pages",
                            tt.filter_exact,
                            SIFT_XI_KEEP,
                        ),
                        (
                            c"Lossy Filter Pages",
                            c"lossy pages",
                            tt.filter_lossy,
                            SIFT_XI_KEEP,
                        ),
                    ]);
                    sift_explain_end(lp);
                }
            }
        })
    }
}
pub(crate) unsafe fn cscan_semi_scan_rs(
    pg_handles: *mut CScanHead,
    semi_idx: c_int,
    max_set: c_int,
    col_out: &mut c_int,
    set_out: &mut *mut i64,
    nset_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let a = requests::SemiInfo::run_checked(|r| {
                r.index = i64::from(semi_idx);
                r.scan = pg_handles.cast();
            });
            let mut eb = SiftErrBuf::zero();
            let (roid, col, att) = (a.relid as u32, a.column as c_int, a.attribute as i16);
            let (es, snap, qcxt, qs, key) = (
                a.estate,
                a.snapshot,
                a.context,
                a.quals,
                a.key.cast::<c_char>(),
            );
            let mut set = ptr::null_mut();
            let mut nset: c_int = 0;
            let hit = !key.is_null()
                && sift_semi_cache_get(
                    roid,
                    att,
                    key,
                    snap.cast(),
                    qcxt.cast(),
                    &mut set,
                    &mut nset,
                );
            if !hit {
                let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(qcxt.cast());
                let dim = table_open(roid, ACCESS_SHARE_LOCK);
                let ec = CreateExprContext(es.cast());
                let sl = table_slot_create(dim, ptr::null_mut());
                let sc = requests::SemiBegin::run_checked(|r| {
                    r.column = i64::from(att);
                    r.heap = dim.cast();
                    r.quals = qs.cast();
                    r.estate = es.cast();
                    r.snapshot = snap.cast();
                });
                let mut vals: Vec<i64> = Vec::with_capacity(64);
                let mut over = false;
                let (scan, ql, kt) = (sc.scan, sc.qual, sc.type_id as u32);
                loop {
                    check_st(bm25a_check_interrupts_try(&mut eb), &eb);
                    let stp = requests::SemiNext::run_checked(|r| {
                        r.value = u64::from(kt);
                        r.column = i64::from(att);
                        r.scan = scan.cast();
                        r.slot = sl.cast();
                        r.context = ec.cast();
                        r.qual = ql.cast();
                    });
                    if !stp.found {
                        break;
                    }
                    if stp.valid {
                        vals.push(stp.index);
                        if vals.len() > (max_set as usize) * 2 {
                            over = true;
                            break;
                        }
                    }
                }
                requests::SemiEnd { scan: scan.cast() }.invoke_checked();
                ExecDropSingleTupleTableSlot(sl);
                FreeExprContext(ec, true);
                table_close(dim, ACCESS_SHARE_LOCK);
                if over {
                    nset = SIFT_SEMI_OVER;
                } else if !vals.is_empty() {
                    vals.sort_unstable();
                    vals.dedup();
                    if vals.len() > max_set as usize {
                        nset = SIFT_SEMI_OVER;
                    } else {
                        nset = vals.len() as c_int;
                        let buf = palloc(vals.len() * core::mem::size_of::<i64>()).cast::<i64>();
                        sift_pg_base::guard::write_slice(buf, vals.as_ref());
                        set = buf;
                    }
                }
                drop(_old_mcxt);
                if !key.is_null() {
                    sift_semi_cache_put(roid, att, key, snap.cast(), set, nset);
                }
            }
            *col_out = col;
            *set_out = set;
            *nset_out = nset;
        })
    }
}
pub(crate) unsafe fn fb_bind_clause_rs(
    pg_handles: *mut CScanHead,
    idx: c_int,
    root_out: &mut *const crate::SiftQNode,
    k1_out: &mut f32,
    b_out: &mut f32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            *ok_out = false;
            let a = requests::BindClause::run_checked(|r| {
                r.action = i64::from(idx);
                r.scan = pg_handles.cast();
            });
            if a.valid {
                return;
            }
            let (datum, cxt, idx_oid, is_any) = (a.value, a.clause, a.type_id as u32, a.flag);
            let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(cxt.cast());
            let mut cfg = SiftAnalyzerConfig::default();
            let (mut k1, mut bv) = (SIFT_DEFAULT_K1, SIFT_DEFAULT_B);
            if idx_oid == 0 {
                sift_analyzer_config_default(&mut cfg);
            } else {
                let ix = index_open(sift_rel_must_exist(idx_oid), ACCESS_SHARE_LOCK);
                sift_analyzer_config_lookup_index(idx_oid, (&raw mut cfg).cast());
                let kb = requests::BindClause::run_checked(|r| {
                    r.action = -1;
                    r.scan = ix.cast();
                });
                k1 = kb.k1 as f32;
                bv = kb.b as f32;
                index_close(ix, ACCESS_SHARE_LOCK);
            }
            let an = sift_analyzer_create(&cfg, cxt.cast());
            let raw = if !is_any {
                let t =
                    pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(datum as usize));
                let (mut p, mut l) = (ptr::null(), 0i32);
                pos_text_slice(t.cast(), &mut p, &mut l);
                sift_query_parse(p, l)
            } else {
                let (es, ns, n) = super::scan_init::query_array(datum);
                let cap = n.max(1) as usize;
                let src =
                    palloc(cap * core::mem::size_of::<*const c_char>()).cast::<*const c_char>();
                let ln = palloc(cap * core::mem::size_of::<c_int>()).cast::<c_int>();
                let mut m = 0usize;
                let count = n.max(0) as usize;
                for (&value, &is_null) in opt_slice(es, count).iter().zip(opt_slice(ns, count)) {
                    if !is_null {
                        let t = pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(
                            value as usize,
                        ));
                        let (mut p, mut l) = (ptr::null(), 0i32);
                        pos_text_slice(t.cast(), &mut p, &mut l);
                        src.add(m).write(p);
                        ln.add(m).write(l);
                        m += 1;
                    }
                }
                if m > 0 {
                    sift_query_parse_any(src, ln, m as c_int)
                } else {
                    ptr::null_mut()
                }
            };
            let q = if !raw.is_null() {
                let aq = sift_query_analyze(raw, an);
                *root_out = (*aq).root;
                *k1_out = k1;
                *b_out = bv;
                *ok_out = true;
                aq
            } else {
                ptr::null_mut()
            };
            requests::BindClause::run_checked(|r| {
                r.action = -2;
                r.index = i64::from(idx);
                r.scan = pg_handles.cast();
                r.clause = an.cast();
                r.data = q.cast();
            });
            drop(_old_mcxt);
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn fb_scan_op_rs(
    op: c_int,
    pg_handles: *mut CScanHead,
    idx: c_int,
    keep: bool,
    score: f32,
    max_score: f32,
    ok_out: &mut bool,
    ptr_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if matches!(op, 0 | 1 | 2 | 4 | 6 | 9) {
        let mut a = requests::FallbackScan {
            action: i64::from(op),
            count: i64::from(idx),
            score: score.into(),
            max_score: max_score.into(),
            valid: keep,
            scan: pg_handles.cast(),
            ..Default::default()
        };
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            (*ok_out, *ptr_out) = (a.matched, a.slot.cast());
        }
        return st;
    }
    unsafe {
        guarded_status(err, || {
            *ok_out = false;
            *ptr_out = ptr::null_mut();
            if op == 3 {
                let a = requests::FallbackScan::run_checked(|r| {
                    r.action = 3;
                    r.count = i64::from(idx);
                    r.scan = pg_handles.cast();
                });
                if a.matched {
                    let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(a.slot.cast());
                    let t = pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(
                        a.value as usize,
                    ));
                    let (mut dp, mut dl) = (ptr::null(), 0i32);
                    pos_text_slice(t.cast(), &mut dp, &mut dl);
                    *ptr_out = sift_doc_open(a.context.cast(), dp, dl).cast();
                    drop(_old_mcxt);
                }
            } else if op == 5 || op == 7 || op == 8 {
                let a = requests::FallbackScan::run_checked(|r| {
                    r.action = i64::from(op);
                    r.scan = pg_handles.cast();
                });
                let (rows, cxt, rowslot) = (a.slot, a.context, a.data);
                if op == 5 {
                    if !rows.is_null() {
                        tuplestore_rescan(rows.cast());
                    }
                } else {
                    if !rows.is_null() {
                        tuplestore_end(rows.cast());
                    }
                    pg_mcxt_reset(cxt.cast());
                    if op == 8 {
                        ExecDropSingleTupleTableSlot(rowslot.cast());
                        MemoryContextDelete(cxt.cast());
                        pfree(pg_handles.cast());
                    }
                }
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn fb_plan_build_rs(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    best: *mut c_void,
    tlist: *mut PgList,
    clauses: *mut PgList,
    order: *const c_int,
    bucket: *const u8,
    n: c_int,
    out_plan: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let (mut sec, mut pln, mut cuts, mut ds, mut qs, mut any_l, mut ixs) = (
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let count = n.max(0) as usize;
            for (&b, &index) in opt_slice(bucket, count).iter().zip(opt_slice(order, count)) {
                if b == 0 {
                    continue;
                }
                let a = requests::InspectClause::run_checked(|r| {
                    r.index = i64::from(index);
                    r.relation = rel.cast();
                    r.clauses = clauses.cast();
                });
                let cl = a.document;
                if b == 3 {
                    cuts = lappend(cuts, cl);
                    continue;
                }
                if b == 1 {
                    sec = lappend(sec, cl);
                } else {
                    pln = lappend(pln, cl);
                }
                if a.valid {
                    let mut ix = a.oid as u32;
                    if ix == 0 && !a.args.is_null() {
                        let n = a.kind.max(0) as usize;
                        ix = sift_rs_bm25a_fb_select_key_index(
                            crate::guard::opt_slice(a.args.cast(), n),
                            crate::guard::opt_slice(a.output.cast(), n),
                            a.kind as c_int,
                        );
                        pfree(a.args.cast());
                        pfree(a.output.cast());
                    }
                    ds = lappend(ds, copyObjectImpl(a.query.cast()).cast());
                    qs = lappend(qs, copyObjectImpl(a.expression.cast()).cast());
                    any_l = lappend_int(any_l, c_int::from(a.flag));
                    ixs = lappend_oid(ixs, ix);
                }
            }
            let fin = requests::ScoreReferences::run_checked(|r| {
                r.root = root.cast();
                r.relation = rel.cast();
                r.target = best.cast();
                r.expressions = tlist.cast();
                r.refs = sec.cast();
                r.output = pln.cast();
                r.node = cuts.cast();
            });
            let (rel_exprs, rel_id, score_found) = (fin.refs, fin.count, fin.output);
            let vars = pull_var_clause(
                list_concat(
                    list_concat_copy(rel_exprs.cast(), list_concat_copy(sec, pln)),
                    list_copy(cuts),
                )
                .cast(),
                pg_layout().pvc_recurse_placeholders,
            );
            let mut ex = ptr::null_mut();
            for v in list_iter_ptr::<sift_abi::PgNode>(vars.cast()) {
                if node_inspect(v).kind == rel_id {
                    ex = list_append_unique(ex, v.cast());
                }
            }
            ex = list_concat(ex, score_found.cast());
            let mut stl = ptr::null_mut();
            for (i, e) in list_iter_ptr::<sift_abi::PgNode>(ex.cast()).enumerate() {
                stl = lappend(
                    stl,
                    makeTargetEntry(e.cast(), (i + 1) as i16, ptr::null_mut(), false).cast(),
                );
            }
            let mk = requests::MakeScan {
                root: root.cast(),
                relation: rel.cast(),
                target: best.cast(),
                clauses: tlist.cast(),
                expressions: stl.cast(),
                scan: any_l.cast(),
                output: ixs.cast(),
            }
            .invoke_checked();
            let mut exprs = ptr::null_mut();
            for p in [ds.cast(), qs.cast(), sec.cast(), pln.cast(), cuts.cast()] {
                exprs = crate::pg::server::lappend(exprs, p);
            }
            sift_pg_base::sys::pg_set_cscan_custom_exprs(mk.root.cast(), exprs.cast());
            *out_plan = mk.root.cast();
        })
    }
}
pub(crate) unsafe fn cscan_unordered_fetch_rs(
    pg_handles: *mut CScanHead,
    blk: u32,
    off: u16,
    need_recheck: bool,
    pass_out: &mut bool,
    slot_out: &mut *mut HostSlot,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = &*pg_handles;
            let mut tid = CItemPointerData::new(blk, off);
            *pass_out = false;
            *slot_out = ptr::null_mut();
            if sift_vis_fetch(h.vis_ptr.cast(), (&raw mut tid).cast(), h.heapslot) {
                let mut ok = true;
                if need_recheck {
                    let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(h.tmpcx);
                    let dcall = requests::ScanAction::run_checked(|r| {
                        r.action = 6;
                        r.scan = pg_handles.cast();
                    });
                    ok = !dcall.state.is_null() && sift_plan_recheck(h.plan, dcall.state.cast());
                    drop(_old_mcxt);
                    pg_mcxt_reset(h.tmpcx);
                }
                if ok {
                    let q = requests::ScanExpression::run_checked(|r| {
                        r.action = 0;
                        r.scan = pg_handles.cast();
                    });
                    *pass_out = q.matched;
                    *slot_out = q.result.cast();
                }
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_rank_check_hit_rs(
    pg_handles: *mut CScanHead,
    blk: u32,
    off: u16,
    score: f32,
    max_score: f32,
    late: bool,
    kept_out: &mut bool,
    slot_out: &mut *mut HostSlot,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut tid = CItemPointerData::new(blk, off);
            *kept_out = false;
            *slot_out = ptr::null_mut();
            if bm25a_csc_ranked_vis(pg_handles.cast(), &mut tid) {
                let q = requests::ScanExpression::run_checked(|r| {
                    r.action = 1;
                    r.scan = pg_handles.cast();
                    r.score = score.into();
                    r.max_score = max_score.into();
                    r.valid = late;
                });
                *kept_out = q.matched;
                *slot_out = q.result.cast();
            }
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_verify_leaf_rs(
    pg_handles: *mut CScanHead,
    blk_io: &mut u32,
    off_io: &mut u16,
    wd: bool,
    late: bool,
    isc: bool,
    vm_sb_io: &mut u32,
    allvis: *mut u64,
    _kept_only: bool,
    ok_out: &mut bool,
    doc_out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let h = &*pg_handles;
            let blk = *blk_io;
            let mut tid = CItemPointerData::new(blk, *off_io);
            let mut doc = ptr::null_mut();
            let ok = if late && !wd && !sift_plan_recheck_possible(&*h.plan) {
                true
            } else if !wd
                && !h.rank.is_null()
                && sift_rank_tied(&*h.rank)
                && h.quals.is_null()
                && (*h.vis_ptr.cast::<CSiftVis>()).use_vm
                && h.heap_is_pg_heap
            {
                let sb = blk >> SIFT_SB_SHIFT;
                let pg = (blk as usize) & (SIFT_SB_PAGES - 1);
                if sb != *vm_sb_io {
                    *vm_sb_io = sb;
                    crate::host::unwrap_or_raise(eval_vis_sb_mask(h.vis_ptr, sb, allvis));
                }
                (((*allvis.add(pg / 64) >> (pg % 64)) & 1) != 0)
                    || bm25a_csc_ranked_vis(pg_handles.cast(), &mut tid)
            } else if !bm25a_csc_ranked_vis(pg_handles.cast(), &mut tid) {
                false
            } else if !h.quals.is_null() && !late {
                let q = requests::ScanExpression::run_checked(|r| {
                    r.valid = isc;
                    r.action = 2;
                    r.scan = pg_handles.cast();
                });
                if q.matched && wd {
                    doc = requests::ScanAction::run_checked(|r| {
                        r.action = 6;
                        r.scan = pg_handles.cast();
                    })
                    .state;
                }
                q.matched && (!wd || !doc.is_null())
            } else if wd {
                doc = requests::ScanAction::run_checked(|r| {
                    r.action = 6;
                    r.scan = pg_handles.cast();
                })
                .state;
                !doc.is_null()
            } else {
                true
            };
            *blk_io = tid.block();
            *off_io = tid.ip_posid;
            *ok_out = ok;
            sift_pg_base::guard::write_opt(doc_out, doc.cast());
        })
    }
}
pub(crate) unsafe fn cscan_epq_finish_rs(
    pg_handles: *mut CScanHead,
    score: f32,
    max_score: f32,
    slot_out: &mut *mut HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut q = requests::ScanExpression {
            action: 3,
            scan: pg_handles.cast(),
            score: score.into(),
            max_score: max_score.into(),
            ..Default::default()
        };
        let st = q.call(err);
        if st == SiftStatus::Ok {
            *slot_out = q.result.cast();
        }
        st
    }
}
pub(crate) unsafe fn cscan_eval_param_attrs_inner(
    pg_handles: *mut CScanHead,
) -> (bool, *mut CSiftAttrTest, c_int) {
    unsafe {
        let h = &*pg_handles;
        let src = h.attr_ptr.cast::<CSiftAttrTest>();
        if h.nattr <= 0 || src.is_null() {
            return (false, ptr::null_mut(), 0);
        }
        let (base, count) = (h.nattr_base, h.nattr as usize);
        let at = palloc(count * core::mem::size_of::<CSiftAttrTest>()).cast::<CSiftAttrTest>();
        let mut m = 0usize;
        for i in 0..count {
            let mut t = src.add(i).read();
            if (i as c_int) < base {
                let ev = requests::ScanAction::run_checked(|r| {
                    r.action = 2;
                    r.index = i as i64;
                    r.scan = pg_handles.cast();
                });
                if ev.is_null {
                    let isn = ev.is_array;
                    let d = ev.value;
                    let pt = ev.size as u32;
                    if t.op == SIFT_AT_IN || t.op == SIFT_AT_NOT_IN {
                        let mut set = ptr::null_mut();
                        let mut an = false;
                        let lim = bm25a_limit(7, SIFT_SEMI_MAX_SET) as c_int;
                        let kk = if isn {
                            0
                        } else {
                            sift_attr_array_set(d, lim, &mut set, &mut an)
                        };
                        if isn || (t.op == SIFT_AT_IN && kk == 0) || (t.op == SIFT_AT_NOT_IN && an)
                        {
                            if !set.is_null() {
                                pfree(set.cast());
                            }
                            return (true, at, m as c_int);
                        }
                        if t.op == SIFT_AT_NOT_IN && kk == 0 {
                            continue;
                        }
                        t.set = set;
                        t.nset = kk;
                    } else if isn {
                        return (true, at, m as c_int);
                    } else {
                        t.v = attr_datum_rs(pt, d);
                    }
                }
            }
            at.add(m).write(t);
            m += 1;
        }
        (false, at, m as c_int)
    }
}
