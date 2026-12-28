use crate::SiftAnalyzerConfig;
use crate::analyze::sift_analyzer_config_default;
use crate::analyze_api::sift_analyzer_create;
#[cfg(feature = "testing")]
use crate::bm25::sift_mem_budget_bytes;
#[cfg(feature = "testing")]
use crate::bm25::sift_mem_init_sub;
use crate::bm25::sift_vis_fetch;
use crate::bm25::{
    sift_analyzer_config_lookup_index, sift_explain_begin, sift_explain_end, sift_explain_index,
    sift_explain_int,
};
use crate::consts::{SIFT_MODE_COUNT, SIFT_SEMI_MAX_SET, SIFT_SEMI_OVER};
use crate::dispatch::eval::eval_vis_sb_mask;
use crate::dispatch::pos_text_slice;
use crate::entry::cache_api::{sift_semi_cache_get, sift_semi_cache_put};
use crate::eval::sift_plan_stats;
use crate::eval_abi::CSiftPlanStats;
use crate::host::{pg_mcxt_reset, pg_mcxt_switch};
use crate::index_access::doc::sift_attr_array_set;
use crate::index_access::fallback::sift_rs_bm25a_fb_select_key_index;
use crate::index_access::guarded_call;
use crate::index_access::guarded_status;
use crate::index_access::host::scan::{bm25a_leaf_cscan, bm25a_leaf_fb};
use crate::index_access::host::system::{
    Bm25aCall, bm25a_check_interrupts_try, bm25a_limit, bm25a_rel_name,
};
use crate::index_access::ranges_exec::check_st;
use crate::index_access::scan_exec::{CScanHead, SIFT_MODE_RANKED};
use crate::index_access::scan_init::bm25a_csc_ranked_vis;
use crate::phrase_api::{sift_plan_recheck, sift_plan_recheck_possible};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, CreateExprContext, ExecDropSingleTupleTableSlot, ExecEndNode,
    ExplainPropertyBool, ExplainPropertyFloat, ExplainPropertyInteger, ExplainPropertyList,
    ExplainPropertyText, FreeExprContext, MemoryContextDelete, copyObjectImpl, deconstruct_array,
    index_close, index_open, lappend, lappend_int, lappend_oid, list_append_unique, list_concat,
    list_concat_copy, list_copy, makeTargetEntry, palloc, pfree, pg_detoast_datum_packed,
    pull_var_clause, sift_rel_must_exist, table_close, table_open, table_slot_create,
    tuplestore_end, tuplestore_rescan,
};
use crate::planner_maintenance::plan::ast::{list_len, list_nth, node_inspect};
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
use sift_pg_base::guard::opt_slice;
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
pub(crate) unsafe fn cscan_end_rs(pg_handles: *mut c_void, node: *mut c_void) {
    let _ = unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((pg_handles, node));
            let _ = bm25a_leaf_cscan(1, &mut a, ptr::null_mut());
            let (cxt, tmpcx, idx, heap, cps, heap_opened) =
                (a.p[2], a.p[3], a.p[4], a.p[5], a.p[6], a.b[0]);
            #[cfg(feature = "testing")]
            {
                let mut tr = [0usize; 32];
                let bud = sift_mem_budget_bytes(0, 1, 1);
                sift_mem_init_sub(
                    tr.as_mut_ptr().cast(),
                    c"bm25_search".as_ptr(),
                    cxt.cast(),
                    false,
                    bud,
                );
                crate::bm25::sift_mem_assert_within(tr.as_mut_ptr().cast());
            }
            let nps = list_len(cps.cast());
            for i in 0..nps {
                let ch = list_nth(cps.cast(), i);
                ExecEndNode(ch);
            }
            index_close(idx.cast(), 0);
            if heap_opened {
                table_close(heap.cast(), 0);
            }
            MemoryContextDelete(tmpcx.cast());
            MemoryContextDelete(cxt.cast());
            pfree(pg_handles);
        })
    };
}
pub(crate) struct CscanExplainRsArgs<'a0> {
    pub(crate) node: *mut c_void,
    pub(crate) pg_handles: *mut c_void,
    pub(crate) ancestors: *mut c_void,
    pub(crate) es: *mut sift_abi::PgExplainState,
    pub(crate) mode: c_int,
    pub(crate) k: i64,
    pub(crate) ties: bool,
    pub(crate) nattr_disp: c_int,
    pub(crate) gated: bool,
    pub(crate) gate: f64,
    pub(crate) gate_to: f64,
    pub(crate) secure: bool,
    pub(crate) nsearches: i64,
    pub(crate) nkeys: c_int,
    pub(crate) kpasses: i64,
    pub(crate) tot: &'a0 sift_bm25::planner_rules::CScanTotals,
}
pub(crate) unsafe fn cscan_explain_rs(
    CscanExplainRsArgs {
        node,
        pg_handles,
        ancestors,
        es,
        mode,
        k,
        ties,
        nattr_disp,
        gated,
        gate,
        gate_to,
        secure,
        nsearches,
        nkeys,
        kpasses,
        tot,
    }: CscanExplainRsArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::default();
            a.p[..4].copy_from_slice(&[node, pg_handles, ancestors, es.cast()]);
            a.i[0] = i64::from(mode);
            let mut eb = SiftErrBuf::default();
            check_st(bm25a_leaf_cscan(3, &mut a, &mut eb), &eb);
            let (idx, q_str, sf_str, ks_list, plan_p, idx_oid) = (
                a.p[0],
                a.p[1].cast::<c_char>(),
                a.p[2].cast::<c_char>(),
                a.p[3],
                a.p[4],
                a.u[0] as u32,
            );
            let (has_grp, has_bm, es_verbose, es_analyze) = (a.b[0], a.b[1], a.b[2], a.b[3]);
            ExplainPropertyText(c"Index".as_ptr(), bm25a_rel_name(idx.cast()), es);
            sift_explain_index(es, idx_oid);
            ExplainPropertyText(c"Query".as_ptr(), q_str, es);
            if !sf_str.is_null() {
                ExplainPropertyText(c"Score Filter".as_ptr(), sf_str, es);
            }
            if mode == SIFT_MODE_RANKED {
                let sl = lappend(ks_list.cast(), c"score DESC".as_ptr().cast_mut().cast());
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
                tt.heap_checks += a.i[1];
                tt.heap_pages += a.i[2];
                tt.filter_sbs += a.i[3];
                tt.filter_exact += a.i[4];
                tt.filter_lossy += a.i[5];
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
    pg_handles: *mut c_void,
    semi_idx: c_int,
    max_set: c_int,
    col_out: &mut c_int,
    set_out: &mut *mut i64,
    nset_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = Bm25aCall::new((pg_handles,)).ints([i64::from(semi_idx)]);
            let mut eb = SiftErrBuf::default();
            check_st(bm25a_leaf_fb(19, &mut a, &mut eb), &eb);
            let (roid, col, att) = (a.u[0] as u32, a.i[1] as i32, a.i[2] as i16);
            let (es, snap, qcxt, qs, key) =
                (a.p[1], a.p[2], a.p[3], a.p[4], a.p[5].cast::<c_char>());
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
                let old = pg_mcxt_switch(qcxt.cast());
                let dim = table_open(roid, ACCESS_SHARE_LOCK);
                let ec = CreateExprContext(es.cast());
                let sl = table_slot_create(dim, ptr::null_mut());
                let mut sc = Bm25aCall::new((
                    dim,
                    qs,
                    es,
                    ec,
                    sl,
                    snap,
                    ptr::null_mut::<c_void>(),
                    ptr::null_mut::<c_void>(),
                ));
                sc.i[0] = i64::from(att);
                sc.i[1] = i64::from(max_set);
                let mut vals: Vec<i64> = Vec::with_capacity(64);
                let mut over = false;
                check_st(bm25a_leaf_fb(31, &mut sc, &mut eb), &eb);
                let (scan, ql, kt) = (sc.p[6], sc.p[7], sc.u[0] as u32);
                loop {
                    check_st(bm25a_check_interrupts_try(&mut eb), &eb);
                    let mut stp = Bm25aCall::new((scan, sl, ec, ql))
                        .ints([i64::from(att)])
                        .uints([u64::from(kt)]);
                    check_st(bm25a_leaf_fb(32, &mut stp, &mut eb), &eb);
                    if !stp.b[0] {
                        break;
                    }
                    if stp.b[1] {
                        vals.push(stp.i[1]);
                        if vals.len() > (max_set as usize) * 2 {
                            over = true;
                            break;
                        }
                    }
                }
                let mut end_a = Bm25aCall::new((scan,));
                check_st(bm25a_leaf_fb(33, &mut end_a, &mut eb), &eb);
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
                        nset = vals.len() as i32;
                        let buf = palloc(vals.len() * core::mem::size_of::<i64>()).cast::<i64>();
                        sift_pg_base::guard::write_slice(buf, vals.as_ref());
                        set = buf;
                    }
                }
                let _ = pg_mcxt_switch(old);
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
    pg_handles: *mut c_void,
    idx: c_int,
    root_out: &mut *const crate::SiftQNode,
    k1_out: &mut f32,
    b_out: &mut f32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            *ok_out = false;
            let mut a = Bm25aCall::new((pg_handles,)).ints([i64::from(idx)]);
            let mut eb = SiftErrBuf::default();
            check_st(bm25a_leaf_fb(25, &mut a, &mut eb), &eb);
            if a.b[0] {
                return;
            }
            let (datum, cxt, idx_oid, is_any) = (a.u[0], a.p[1], a.u[1] as u32, a.b[1]);
            let old = pg_mcxt_switch(cxt.cast());
            let mut cfg = SiftAnalyzerConfig::default();
            let (mut k1, mut bv) = (SIFT_DEFAULT_K1, SIFT_DEFAULT_B);
            if idx_oid == 0 {
                sift_analyzer_config_default(&mut cfg);
            } else {
                let ix = index_open(sift_rel_must_exist(idx_oid), ACCESS_SHARE_LOCK);
                sift_analyzer_config_lookup_index(idx_oid, (&raw mut cfg).cast());
                let mut kb = Bm25aCall::new((ix,)).ints([-1]);
                check_st(bm25a_leaf_fb(25, &mut kb, &mut eb), &eb);
                k1 = kb.f[0] as f32;
                bv = kb.f[1] as f32;
                index_close(ix, ACCESS_SHARE_LOCK);
            }
            let an = sift_analyzer_create(&cfg, cxt.cast());
            let raw = if !is_any {
                let t = pg_detoast_datum_packed(datum as usize as *mut c_void);
                let (mut p, mut l) = (ptr::null(), 0i32);
                pos_text_slice(t, &mut p, &mut l);
                sift_query_parse(p, l)
            } else {
                let mut aa = Bm25aCall::new(()).uints([datum]);
                check_st(
                    crate::index_access::host::doc::bm25a_leaf_doc(6, &mut aa, &mut eb),
                    &eb,
                );
                let (mut es, mut ns, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
                deconstruct_array(
                    aa.p[0],
                    aa.u[1] as u32,
                    -1,
                    false,
                    b'i' as c_char,
                    &mut es,
                    &mut ns,
                    &mut n,
                );
                let cap = n.max(1) as usize;
                let src =
                    palloc(cap * core::mem::size_of::<*const c_char>()).cast::<*const c_char>();
                let ln = palloc(cap * core::mem::size_of::<c_int>()).cast::<c_int>();
                let mut m = 0usize;
                for j in 0..(n.max(0) as usize) {
                    if !*ns.add(j) {
                        let t = pg_detoast_datum_packed((*es.add(j)) as *mut c_void);
                        let (mut p, mut l) = (ptr::null(), 0i32);
                        pos_text_slice(t, &mut p, &mut l);
                        *src.add(m) = p;
                        *ln.add(m) = l;
                        m += 1;
                    }
                }
                if m > 0 {
                    sift_query_parse_any(src, ln, m as i32)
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
            let mut st_a = Bm25aCall::new((pg_handles, an, q));
            st_a.i[0] = -2;
            st_a.i[1] = i64::from(idx);
            check_st(bm25a_leaf_fb(25, &mut st_a, &mut eb), &eb);
            let _ = pg_mcxt_switch(old);
        })
    }
}
pub(crate) struct FbScanOpRsArgs<'a0, 'a1, 'a2> {
    pub(crate) op: c_int,
    pub(crate) pg_handles: *mut c_void,
    pub(crate) idx: c_int,
    pub(crate) keep: bool,
    pub(crate) score: f32,
    pub(crate) max_score: f32,
    pub(crate) ok_out: &'a0 mut bool,
    pub(crate) ptr_out: &'a1 mut *mut c_void,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn fb_scan_op_rs(
    FbScanOpRsArgs {
        op,
        pg_handles,
        idx,
        keep,
        score,
        max_score,
        ok_out,
        ptr_out,
        err,
    }: FbScanOpRsArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        if matches!(op, 0 | 1 | 2 | 4 | 6 | 9) {
            let mut a = Bm25aCall::new((pg_handles,));
            a.i = [i64::from(op), i64::from(idx), 0, 0, 0, 0];
            a.f = [f64::from(score), f64::from(max_score), 0.0, 0.0];
            a.b[0] = keep;
            let st = bm25a_leaf_fb(26, &mut a, err);
            if st == SiftStatus::Ok {
                (*ok_out, *ptr_out) = (a.b[1], a.p[1]);
            }
            return st;
        }
        guarded_status(err, || {
            *ok_out = false;
            *ptr_out = ptr::null_mut();
            let mut eb = SiftErrBuf::default();
            if op == 3 {
                let mut a = Bm25aCall::new((pg_handles,));
                a.i = [3, i64::from(idx), 0, 0, 0, 0];
                check_st(bm25a_leaf_fb(26, &mut a, &mut eb), &eb);
                if a.b[1] {
                    let old = pg_mcxt_switch(a.p[1].cast());
                    let t = pg_detoast_datum_packed(a.u[0] as usize as *mut c_void);
                    let (mut dp, mut dl) = (ptr::null(), 0i32);
                    pos_text_slice(t, &mut dp, &mut dl);
                    *ptr_out = sift_doc_open(a.p[2].cast(), dp, dl).cast();
                    let _ = pg_mcxt_switch(old);
                }
            } else if op == 5 || op == 7 || op == 8 {
                let mut a = Bm25aCall::new((pg_handles,)).ints([i64::from(op)]);
                check_st(bm25a_leaf_fb(26, &mut a, &mut eb), &eb);
                let (rows, cxt, rowslot) = (a.p[1], a.p[2], a.p[3]);
                if op == 5 {
                    if !rows.is_null() {
                        tuplestore_rescan(rows);
                    }
                } else {
                    if !rows.is_null() {
                        tuplestore_end(rows);
                    }
                    pg_mcxt_reset(cxt.cast());
                    if op == 8 {
                        ExecDropSingleTupleTableSlot(rowslot.cast());
                        MemoryContextDelete(cxt.cast());
                        pfree(pg_handles);
                    }
                }
            }
        })
    }
}
pub(crate) struct FbPlanBuildRsArgs<'a0> {
    pub(crate) root: *mut sift_abi::HostPlannerInfo,
    pub(crate) rel: *mut sift_abi::HostRelOptInfo,
    pub(crate) best: *mut c_void,
    pub(crate) tlist: *mut PgList,
    pub(crate) clauses: *mut PgList,
    pub(crate) order: *const c_int,
    pub(crate) bucket: *const u8,
    pub(crate) n: c_int,
    pub(crate) out_plan: &'a0 mut *mut c_void,
}
pub(crate) unsafe fn fb_plan_build_rs(
    FbPlanBuildRsArgs {
        root,
        rel,
        best,
        tlist,
        clauses,
        order,
        bucket,
        n,
        out_plan,
    }: FbPlanBuildRsArgs<'_>,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut eb = SiftErrBuf::default();
            let (mut sec, mut pln, mut cuts, mut ds, mut qs, mut any_l, mut ixs) = (
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            for i in 0..(n.max(0) as usize) {
                let b = *bucket.add(i);
                if b == 0 {
                    continue;
                }
                let mut a = Bm25aCall::new((rel, clauses));
                a.i[0] = i64::from(*order.add(i));
                check_st(bm25a_leaf_fb(28, &mut a, &mut eb), &eb);
                let cl = a.p[2];
                if b == 3 {
                    cuts = lappend(cuts, cl);
                    continue;
                }
                if b == 1 {
                    sec = lappend(sec, cl);
                } else {
                    pln = lappend(pln, cl);
                }
                if a.b[0] {
                    let mut ix = a.u[0] as u32;
                    if ix == 0 && !a.p[5].is_null() {
                        ix = sift_rs_bm25a_fb_select_key_index(
                            opt_slice(a.p[5].cast(), (a.i[1] as i32).max(0) as usize),
                            opt_slice(a.p[6].cast(), (a.i[1] as i32).max(0) as usize),
                            a.i[1] as i32,
                        );
                        pfree(a.p[5]);
                        pfree(a.p[6]);
                    }
                    ds = lappend(ds, copyObjectImpl(a.p[3].cast()).cast());
                    qs = lappend(qs, copyObjectImpl(a.p[4].cast()).cast());
                    any_l = lappend_int(any_l, c_int::from(a.b[1]));
                    ixs = lappend_oid(ixs, ix);
                }
            }
            let mut fin = Bm25aCall::new((
                root,
                rel,
                best,
                tlist,
                sec,
                pln,
                cuts,
                ptr::null_mut::<c_void>(),
            ));
            check_st(bm25a_leaf_fb(35, &mut fin, &mut eb), &eb);
            let (rel_exprs, rel_id, score_found) = (fin.p[4], fin.i[0], fin.p[5]);
            let vars = pull_var_clause(
                list_concat(
                    list_concat_copy(rel_exprs.cast(), list_concat_copy(sec, pln)),
                    list_copy(cuts),
                )
                .cast(),
                pg_layout().pvc_recurse_placeholders,
            );
            let nv = list_len(vars);
            let mut ex = ptr::null_mut();
            for i in 0..nv {
                let v = list_nth(vars, i);
                if node_inspect(v).kind == rel_id {
                    ex = list_append_unique(ex, v.cast());
                }
            }
            ex = list_concat(ex, score_found.cast());
            let ne = list_len(ex);
            let mut stl = ptr::null_mut();
            for i in 0..ne {
                let e = list_nth(ex, i);
                stl = lappend(
                    stl,
                    makeTargetEntry(e, (i + 1) as i16, ptr::null_mut(), false).cast(),
                );
            }
            let mut mk = Bm25aCall::new((root, rel, best, tlist, stl, any_l, ixs, ds));
            check_st(bm25a_leaf_fb(36, &mut mk, &mut eb), &eb);
            let mut mk2 = Bm25aCall::new((mk.p[0], ds, qs, sec, pln, cuts));
            check_st(bm25a_leaf_fb(37, &mut mk2, &mut eb), &eb);
            *out_plan = mk.p[0];
        })
    }
}
pub(crate) unsafe fn cscan_unordered_fetch_rs(
    pg_handles: *mut c_void,
    blk: u32,
    off: u16,
    need_recheck: bool,
    pass_out: &mut bool,
    slot_out: &mut *mut HostSlot,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let h = &*pg_handles.cast::<CScanHead>();
            let mut tid = CItemPointerData::new(blk, off);
            *pass_out = false;
            *slot_out = ptr::null_mut();
            if sift_vis_fetch(h.vis_ptr.cast(), (&raw mut tid).cast(), h.heapslot) {
                let mut eb = SiftErrBuf::default();
                let mut ok = true;
                if need_recheck {
                    let old = pg_mcxt_switch(h.tmpcx);
                    let mut dcall = Bm25aCall::new((pg_handles,)).ints([6]);
                    check_st(bm25a_leaf_cscan(20, &mut dcall, &mut eb), &eb);
                    ok = !dcall.p[1].is_null() && sift_plan_recheck(h.plan, dcall.p[1]);
                    let _ = pg_mcxt_switch(old);
                    pg_mcxt_reset(h.tmpcx);
                }
                if ok {
                    let mut q = Bm25aCall::new((pg_handles,)).ints([0]);
                    check_st(bm25a_leaf_cscan(10, &mut q, &mut eb), &eb);
                    *pass_out = q.b[1];
                    *slot_out = q.p[1].cast();
                }
            }
        })
    }
}
pub(crate) struct CscanRankCheckHitRsArgs<'a0, 'a1> {
    pub(crate) pg_handles: *mut c_void,
    pub(crate) blk: u32,
    pub(crate) off: u16,
    pub(crate) score: f32,
    pub(crate) max_score: f32,
    pub(crate) late: bool,
    pub(crate) kept_out: &'a0 mut bool,
    pub(crate) slot_out: &'a1 mut *mut HostSlot,
}
pub(crate) unsafe fn cscan_rank_check_hit_rs(
    CscanRankCheckHitRsArgs {
        pg_handles,
        blk,
        off,
        score,
        max_score,
        late,
        kept_out,
        slot_out,
    }: CscanRankCheckHitRsArgs<'_, '_>,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut tid = CItemPointerData::new(blk, off);
            *kept_out = false;
            *slot_out = ptr::null_mut();
            if bm25a_csc_ranked_vis(pg_handles, &mut tid) {
                let mut q = Bm25aCall::new((pg_handles,)).ints([1]);
                q.f = [f64::from(score), f64::from(max_score), 0.0, 0.0];
                q.b[0] = late;
                let mut eb = SiftErrBuf::default();
                check_st(bm25a_leaf_cscan(10, &mut q, &mut eb), &eb);
                *kept_out = q.b[1];
                *slot_out = q.p[1].cast();
            }
        })
    }
}
pub(crate) struct CscanVerifyLeafRsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) pg_handles: *mut c_void,
    pub(crate) blk_io: &'a0 mut u32,
    pub(crate) off_io: &'a1 mut u16,
    pub(crate) wd: bool,
    pub(crate) late: bool,
    pub(crate) isc: bool,
    pub(crate) vm_sb_io: &'a2 mut u32,
    pub(crate) allvis: *mut u64,
    pub(crate) _kept_only: bool,
    pub(crate) ok_out: &'a3 mut bool,
    pub(crate) doc_out: *mut *mut c_void,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn cscan_verify_leaf_rs(
    CscanVerifyLeafRsArgs {
        pg_handles,
        blk_io,
        off_io,
        wd,
        late,
        isc,
        vm_sb_io,
        allvis,
        _kept_only,
        ok_out,
        doc_out,
        err,
    }: CscanVerifyLeafRsArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let h = &*pg_handles.cast::<CScanHead>();
            let blk = *blk_io;
            let mut tid = CItemPointerData::new(blk, *off_io);
            let mut eb = SiftErrBuf::default();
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
                    check_st(eval_vis_sb_mask(h.vis_ptr, sb, allvis, &mut eb), &eb);
                }
                (((*allvis.add(pg / 64) >> (pg % 64)) & 1) != 0)
                    || bm25a_csc_ranked_vis(pg_handles, &mut tid)
            } else if !bm25a_csc_ranked_vis(pg_handles, &mut tid) {
                false
            } else if !h.quals.is_null() && !late {
                let mut q = Bm25aCall::new((pg_handles,)).ints([2]).flags([isc]);
                check_st(bm25a_leaf_cscan(10, &mut q, &mut eb), &eb);
                if q.b[1] && wd {
                    let mut d = Bm25aCall::new((pg_handles,)).ints([6]);
                    check_st(bm25a_leaf_cscan(20, &mut d, &mut eb), &eb);
                    doc = d.p[1];
                }
                q.b[1] && (!wd || !doc.is_null())
            } else if wd {
                let mut d = Bm25aCall::new((pg_handles,)).ints([6]);
                check_st(bm25a_leaf_cscan(20, &mut d, &mut eb), &eb);
                doc = d.p[1];
                !doc.is_null()
            } else {
                true
            };
            *blk_io = tid.block();
            *off_io = tid.ip_posid;
            *ok_out = ok;
            sift_pg_base::guard::write_opt(doc_out, doc);
        })
    }
}
pub(crate) unsafe fn cscan_epq_finish_rs(
    pg_handles: *mut c_void,
    score: f32,
    max_score: f32,
    slot_out: &mut *mut HostSlot,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut q = Bm25aCall::new((pg_handles,)).ints([3]);
        q.f = [f64::from(score), f64::from(max_score), 0.0, 0.0];
        let st = bm25a_leaf_cscan(10, &mut q, err);
        if st == SiftStatus::Ok {
            *slot_out = q.p[1].cast();
        }
        st
    }
}
pub(crate) unsafe fn cscan_eval_param_attrs_inner(
    pg_handles: *mut c_void,
) -> (bool, *mut CSiftAttrTest, c_int) {
    unsafe {
        let h = &*pg_handles.cast::<CScanHead>();
        let src = h.attr_ptr.cast::<CSiftAttrTest>();
        let at = palloc((h.nattr as usize) * core::mem::size_of::<CSiftAttrTest>())
            .cast::<CSiftAttrTest>();
        let mut m = 0usize;
        let mut eb = SiftErrBuf::default();
        for i in 0..(h.nattr as usize) {
            let mut t = *src.add(i);
            if (i as i32) < h.nattr_base {
                let mut ev = Bm25aCall::new((pg_handles,));
                ev.i = [2, i as i64, 0, 0, 0, 0];
                check_st(bm25a_leaf_cscan(20, &mut ev, &mut eb), &eb);
                if ev.b[0] {
                    let isn = ev.b[1];
                    let d = ev.u[0];
                    let pt = ev.u[1] as u32;
                    if t.op == SIFT_AT_IN || t.op == SIFT_AT_NOT_IN {
                        let (mut set, mut an) = (ptr::null_mut(), false);
                        let lim = bm25a_limit(7, SIFT_SEMI_MAX_SET) as i32;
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
                            return (true, at, m as i32);
                        }
                        if t.op == SIFT_AT_NOT_IN && kk == 0 {
                            continue;
                        }
                        t.set = set;
                        t.nset = kk;
                    } else if isn {
                        return (true, at, m as i32);
                    } else {
                        t.v = attr_datum_rs(pt, d);
                    }
                }
            }
            *at.add(m) = t;
            m += 1;
        }
        (false, at, m as i32)
    }
}
