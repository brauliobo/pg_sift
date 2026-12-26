//! Rust orchestration for BM25 CScan/Fallback PG leaves (`end`, `explain`,
//! `semi_scan`, `fb_bind`, `fb_scan`, `fb_plan`, `keyed_page`), shrinking
//! `bm25_pg_a_scan.c` (937) + `bm25_pg_a_fb.c` (760) into <= 650 LOC inside
//! consolidated `src/host_pg/bm25_pg_c.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::eval::sift_plan_stats;
use crate::bm25::eval_abi::CSiftPlanStats;
use crate::bm25::host::{r3_host_mcxt_reset, r3_host_mcxt_switch};
use crate::bm25::host_ops::eval_ops::r3_eval_vis_sb_mask;
use crate::bm25::host_ops::r3_pos_text_slice;
use crate::bm25::pg_a::doc::sift_attr_array_set;
use crate::bm25::pg_a::fallback::sift_rs_bm25a_fb_select_key_index;
use crate::bm25::pg_a::guarded_status;
use crate::bm25::pg_a::host_a::{
    Bm25aCall, bm25a_check_interrupts_try, bm25a_limit, bm25a_rel_name,
};
use crate::bm25::pg_a::host_ext_a::{bm25a_leaf_cscan, bm25a_leaf_fb};
use crate::bm25::pg_a::ranges_exec::check_st;
use crate::bm25::pg_a::scan_exec::{CScanHead, SIFT_MODE_RANKED};
use crate::bm25::pg_a::scan_init::bm25a_csc_ranked_vis;
use crate::bm25::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, CreateExprContext, ExecDropSingleTupleTableSlot, ExecEndNode,
    ExplainPropertyBool, ExplainPropertyFloat, ExplainPropertyInteger, ExplainPropertyList,
    ExplainPropertyText, FreeExprContext, MemoryContextDelete, copyObjectImpl, deconstruct_array,
    index_close, index_open, lappend, lappend_int, lappend_oid, list_append_unique, list_concat,
    list_concat_copy, list_copy, makeTargetEntry, palloc, pfree, pg_detoast_datum_packed,
    pull_var_clause, sift_rel_must_exist, table_close, table_open, table_slot_create,
    tuplestore_end, tuplestore_rescan,
};
use crate::bm25::pg_b::plan_ast::{list_len, list_nth, node_inspect};
use crate::bm25::pg_cache_api::{sift_semi_cache_get, sift_semi_cache_put};
use crate::bm25::rank_api::sift_rank_tied;
use crate::bm25::seg_abi::{
    CItemPointerData, CSiftAttrTest, SIFT_AT_IN, SIFT_AT_NOT_IN, SIFT_SB_PAGES, SIFT_SB_SHIFT,
};
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::analyze::sift_analyzer_config_default;
use crate::bm25_engine::analyze_api::sift_analyzer_create;
use crate::bm25_engine::query_api::{
    sift_doc_open, sift_query_analyze, sift_query_parse, sift_query_parse_any,
};
use crate::flip1_bm25::phrase_api::{sift_plan_recheck, sift_plan_recheck_possible};
use crate::r3_core_ffi::crt::misc_host::sift_explain_index;
use crate::r3_core_ffi::crt::sql_misc::sift_analyzer_config_lookup_index;
use crate::r3_core_ffi::explain_json::{sift_explain_begin, sift_explain_end, sift_explain_int};
#[cfg(feature = "testing")]
use crate::r3_core_ffi::memtrack::{sift_mem_budget_bytes, sift_mem_init_sub};
use crate::r3_csys_ffi::vis::CSiftVis;
use crate::r3_csys_ffi::vis_entry::sift_vis_fetch;

use crate::abi::consts::SIFT_XI_KEEP;
use crate::agg_core::consts::PVC_RECURSE_PLACEHOLDERS;
use crate::bm25::consts::{SIFT_MODE_COUNT, SIFT_SEMI_MAX_SET, SIFT_SEMI_OVER};
use sift_bm25::{SIFT_DEFAULT_B, SIFT_DEFAULT_K1};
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
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            let mut a = Bm25aCall::default();
            a.p[0] = pg_handles;
            a.p[1] = node;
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
                    cxt,
                    false,
                    bud,
                );
                crate::r3_core_ffi::core_test::mem_leak::sift_mem_assert_within(
                    tr.as_mut_ptr().cast(),
                );
            }
            let nps = list_len(cps).unwrap_or(0);
            for i in 0..nps {
                if let Ok(ch) = list_nth(cps, i) {
                    ExecEndNode(ch);
                }
            }
            index_close(idx, 0);
            if heap_opened {
                table_close(heap, 0);
            }
            MemoryContextDelete(tmpcx);
            MemoryContextDelete(cxt);
            pfree(pg_handles);
        })
    };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_explain_rs(
    node: *mut c_void,
    pg_handles: *mut c_void,
    ancestors: *mut c_void,
    es: *mut c_void,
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
    tot: *const sift_bm25::planner_rules::CScanTotals,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[..4].copy_from_slice(&[node, pg_handles, ancestors, es]);
            a.i[0] = i64::from(mode);
            let mut eb = SiftErrBuf::zeroed();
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
            ExplainPropertyText(c"Index".as_ptr(), bm25a_rel_name(idx), es);
            sift_explain_index(es, idx_oid);
            ExplainPropertyText(c"Query".as_ptr(), q_str, es);
            if !sf_str.is_null() {
                ExplainPropertyText(c"Score Filter".as_ptr(), sf_str, es);
            }
            if mode == SIFT_MODE_RANKED {
                let sl = lappend(ks_list, c"score DESC".as_ptr().cast_mut().cast());
                ExplainPropertyList(c"Sort Key".as_ptr(), sl, es);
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
    col_out: *mut c_int,
    set_out: *mut *mut i64,
    nset_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = pg_handles;
            a.i[0] = i64::from(semi_idx);
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_fb(19, &mut a, &mut eb), &eb);
            let (roid, col, att) = (a.u[0] as u32, a.i[1] as c_int, a.i[2] as i16);
            let (es, snap, qcxt, qs, key) =
                (a.p[1], a.p[2], a.p[3], a.p[4], a.p[5].cast::<c_char>());
            let mut set: *mut i64 = ptr::null_mut();
            let mut nset: c_int = 0;
            let hit = !key.is_null()
                && sift_semi_cache_get(roid, att, key, snap, qcxt, &mut set, &mut nset);
            if !hit {
                let old = r3_host_mcxt_switch(qcxt);
                let dim = table_open(roid, ACCESS_SHARE_LOCK);
                let ec = CreateExprContext(es);
                let sl = table_slot_create(dim, ptr::null_mut());
                let mut sc = Bm25aCall::default();
                sc.p = [dim, qs, es, ec, sl, snap, ptr::null_mut(), ptr::null_mut()];
                sc.i[0] = i64::from(att);
                sc.i[1] = i64::from(max_set);
                let mut vals: Vec<i64> = Vec::with_capacity(64);
                let mut over = false;
                check_st(bm25a_leaf_fb(31, &mut sc, &mut eb), &eb);
                let (scan, ql, kt) = (sc.p[6], sc.p[7], sc.u[0] as u32);
                loop {
                    check_st(bm25a_check_interrupts_try(&mut eb), &eb);
                    let mut stp = Bm25aCall::default();
                    stp.p[0] = scan;
                    stp.p[1] = sl;
                    stp.p[2] = ec;
                    stp.p[3] = ql;
                    stp.i[0] = i64::from(att);
                    stp.u[0] = u64::from(kt);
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
                let mut end_a = Bm25aCall::default();
                end_a.p[0] = scan;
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
                        nset = vals.len() as c_int;
                        let buf = palloc(vals.len() * core::mem::size_of::<i64>()).cast::<i64>();
                        ptr::copy_nonoverlapping(vals.as_ptr(), buf, vals.len());
                        set = buf;
                    }
                }
                let _ = r3_host_mcxt_switch(old);
                if !key.is_null() {
                    sift_semi_cache_put(roid, att, key, snap, set, nset);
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
    root_out: *mut *const crate::bm25_engine::SiftQNode,
    k1_out: *mut f32,
    b_out: *mut f32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            *ok_out = false;
            let mut a = Bm25aCall::default();
            a.p[0] = pg_handles;
            a.i[0] = i64::from(idx);
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_fb(25, &mut a, &mut eb), &eb);
            if a.b[0] {
                return;
            }
            let (datum, cxt, idx_oid, is_any) = (a.u[0], a.p[1], a.u[1] as u32, a.b[1]);
            let old = r3_host_mcxt_switch(cxt);
            let mut cfg = SiftAnalyzerConfig::zeroed();
            let (mut k1, mut bv) = (SIFT_DEFAULT_K1, SIFT_DEFAULT_B);
            if idx_oid == 0 {
                sift_analyzer_config_default(&mut cfg);
            } else {
                let ix = index_open(sift_rel_must_exist(idx_oid), ACCESS_SHARE_LOCK);
                sift_analyzer_config_lookup_index(idx_oid, (&raw mut cfg).cast());
                let mut kb = Bm25aCall::default();
                kb.p[0] = ix;
                kb.i[0] = -1;
                check_st(bm25a_leaf_fb(25, &mut kb, &mut eb), &eb);
                k1 = kb.f[0] as f32;
                bv = kb.f[1] as f32;
                index_close(ix, ACCESS_SHARE_LOCK);
            }
            let an = sift_analyzer_create(&cfg, cxt);
            let raw = if !is_any {
                let t = pg_detoast_datum_packed(datum as usize as *mut c_void);
                let (mut p, mut l) = (ptr::null(), 0i32);
                r3_pos_text_slice(t, &mut p, &mut l);
                sift_query_parse(p, l)
            } else {
                let mut aa = Bm25aCall::default();
                aa.u[0] = datum;
                check_st(
                    crate::bm25::pg_a::host_doc::bm25a_leaf_doc(6, &mut aa, &mut eb),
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
                        r3_pos_text_slice(t, &mut p, &mut l);
                        *src.add(m) = p;
                        *ln.add(m) = l;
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
                aq.cast()
            } else {
                ptr::null_mut()
            };
            let mut st_a = Bm25aCall::default();
            st_a.p = [
                pg_handles,
                an.cast(),
                q,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ];
            st_a.i[0] = -2;
            st_a.i[1] = i64::from(idx);
            check_st(bm25a_leaf_fb(25, &mut st_a, &mut eb), &eb);
            let _ = r3_host_mcxt_switch(old);
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn fb_scan_op_rs(
    op: c_int,
    pg_handles: *mut c_void,
    idx: c_int,
    keep: bool,
    score: f32,
    max_score: f32,
    ok_out: *mut bool,
    ptr_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if matches!(op, 0 | 1 | 2 | 4 | 6 | 9) {
        let mut a = Bm25aCall::default();
        a.p[0] = pg_handles;
        a.i = [i64::from(op), i64::from(idx), 0, 0, 0, 0];
        a.f = [f64::from(score), f64::from(max_score), 0.0, 0.0];
        a.b[0] = keep;
        let st = unsafe { bm25a_leaf_fb(26, &mut a, err) };
        if st == SiftStatus::Ok {
            unsafe { (*ok_out, *ptr_out) = (a.b[1], a.p[1]) };
        }
        return st;
    }
    unsafe {
        guarded_status(err, || {
            *ok_out = false;
            *ptr_out = ptr::null_mut();
            let mut eb = SiftErrBuf::zeroed();
            if op == 3 {
                let mut a = Bm25aCall::default();
                a.p[0] = pg_handles;
                a.i = [3, i64::from(idx), 0, 0, 0, 0];
                check_st(bm25a_leaf_fb(26, &mut a, &mut eb), &eb);
                if a.b[1] {
                    let old = r3_host_mcxt_switch(a.p[1]);
                    let t = pg_detoast_datum_packed(a.u[0] as usize as *mut c_void);
                    let (mut dp, mut dl) = (ptr::null(), 0i32);
                    r3_pos_text_slice(t, &mut dp, &mut dl);
                    *ptr_out = sift_doc_open(a.p[2].cast(), dp, dl).cast();
                    let _ = r3_host_mcxt_switch(old);
                }
            } else if op == 5 || op == 7 || op == 8 {
                let mut a = Bm25aCall::default();
                a.p[0] = pg_handles;
                a.i[0] = i64::from(op);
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
                    r3_host_mcxt_reset(cxt);
                    if op == 8 {
                        ExecDropSingleTupleTableSlot(rowslot);
                        MemoryContextDelete(cxt);
                        pfree(pg_handles);
                    }
                }
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn fb_plan_build_rs(
    root: *mut c_void,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    order: *const c_int,
    bucket: *const u8,
    n: c_int,
    out_plan: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut eb = SiftErrBuf::zeroed();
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
                let mut a = Bm25aCall::default();
                a.p = [
                    rel,
                    clauses,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ];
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
                            a.p[5].cast(),
                            a.p[6].cast(),
                            a.i[1] as c_int,
                        );
                        pfree(a.p[5]);
                        pfree(a.p[6]);
                    }
                    ds = lappend(ds, copyObjectImpl(a.p[3]));
                    qs = lappend(qs, copyObjectImpl(a.p[4]));
                    any_l = lappend_int(any_l, c_int::from(a.b[1]));
                    ixs = lappend_oid(ixs, ix);
                }
            }
            let mut fin = Bm25aCall::default();
            fin.p = [root, rel, best, tlist, sec, pln, cuts, ptr::null_mut()];
            check_st(bm25a_leaf_fb(35, &mut fin, &mut eb), &eb);
            let (rel_exprs, rel_id, score_found) = (fin.p[4], fin.i[0], fin.p[5]);
            let vars = pull_var_clause(
                list_concat(
                    list_concat_copy(rel_exprs, list_concat_copy(sec, pln)),
                    list_copy(cuts),
                ),
                PVC_RECURSE_PLACEHOLDERS as c_int,
            );
            let nv = list_len(vars).unwrap_or(0);
            let mut ex = ptr::null_mut();
            for i in 0..nv {
                if let Ok(v) = list_nth(vars, i)
                    && let Ok(vi) = node_inspect(v)
                    && vi.i[2] == rel_id
                {
                    ex = list_append_unique(ex, v);
                }
            }
            ex = list_concat(ex, score_found);
            let ne = list_len(ex).unwrap_or(0);
            let mut stl = ptr::null_mut();
            for i in 0..ne {
                if let Ok(e) = list_nth(ex, i) {
                    stl = lappend(
                        stl,
                        makeTargetEntry(e, (i + 1) as i16, ptr::null_mut(), false),
                    );
                }
            }
            let mut mk = Bm25aCall::default();
            mk.p = [root, rel, best, tlist, stl, any_l, ixs, ds];
            check_st(bm25a_leaf_fb(36, &mut mk, &mut eb), &eb);
            let mut mk2 = Bm25aCall::default();
            mk2.p = [
                mk.p[0],
                ds,
                qs,
                sec,
                pln,
                cuts,
                ptr::null_mut(),
                ptr::null_mut(),
            ];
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
    pass_out: *mut bool,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let h = &*pg_handles.cast::<CScanHead>();
            let mut tid = CItemPointerData::new(blk, off);
            *pass_out = false;
            *slot_out = ptr::null_mut();
            if sift_vis_fetch(h.vis_ptr.cast(), (&raw mut tid).cast(), h.heapslot) {
                let mut eb = SiftErrBuf::zeroed();
                let mut ok = true;
                if need_recheck {
                    let old = r3_host_mcxt_switch(h.tmpcx);
                    let mut dcall = Bm25aCall::default();
                    dcall.p[0] = pg_handles;
                    dcall.i[0] = 6;
                    check_st(bm25a_leaf_cscan(20, &mut dcall, &mut eb), &eb);
                    ok = !dcall.p[1].is_null() && sift_plan_recheck(h.plan, dcall.p[1]);
                    let _ = r3_host_mcxt_switch(old);
                    r3_host_mcxt_reset(h.tmpcx);
                }
                if ok {
                    let mut q = Bm25aCall::default();
                    q.p[0] = pg_handles;
                    q.i[0] = 0;
                    check_st(bm25a_leaf_cscan(10, &mut q, &mut eb), &eb);
                    *pass_out = q.b[1];
                    *slot_out = q.p[1];
                }
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_rank_check_hit_rs(
    pg_handles: *mut c_void,
    blk: u32,
    off: u16,
    score: f32,
    max_score: f32,
    late: bool,
    kept_out: *mut bool,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut tid = CItemPointerData::new(blk, off);
            *kept_out = false;
            *slot_out = ptr::null_mut();
            if bm25a_csc_ranked_vis(pg_handles, &mut tid) {
                let mut q = Bm25aCall::default();
                q.p[0] = pg_handles;
                q.i[0] = 1;
                q.f = [f64::from(score), f64::from(max_score), 0.0, 0.0];
                q.b[0] = late;
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_cscan(10, &mut q, &mut eb), &eb);
                *kept_out = q.b[1];
                *slot_out = q.p[1];
            }
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn cscan_verify_leaf_rs(
    pg_handles: *mut c_void,
    blk_io: *mut u32,
    off_io: *mut u16,
    wd: bool,
    late: bool,
    isc: bool,
    vm_sb_io: *mut u32,
    allvis: *mut u64,
    _kept_only: bool,
    ok_out: *mut bool,
    doc_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let h = &*pg_handles.cast::<CScanHead>();
            let blk = *blk_io;
            let mut tid = CItemPointerData::new(blk, *off_io);
            let mut eb = SiftErrBuf::zeroed();
            let mut doc = ptr::null_mut();
            let ok = if late && !wd && !sift_plan_recheck_possible(h.plan) {
                true
            } else if !wd
                && !h.rank.is_null()
                && sift_rank_tied(h.rank)
                && h.quals.is_null()
                && (*h.vis_ptr.cast::<CSiftVis>()).use_vm
                && h.heap_is_pg_heap
            {
                let sb = blk >> SIFT_SB_SHIFT;
                let pg = (blk as usize) & (SIFT_SB_PAGES - 1);
                if sb != *vm_sb_io {
                    *vm_sb_io = sb;
                    check_st(r3_eval_vis_sb_mask(h.vis_ptr, sb, allvis, &mut eb), &eb);
                }
                (((*allvis.add(pg / 64) >> (pg % 64)) & 1) != 0)
                    || bm25a_csc_ranked_vis(pg_handles, &mut tid)
            } else if !bm25a_csc_ranked_vis(pg_handles, &mut tid) {
                false
            } else if !h.quals.is_null() && !late {
                let mut q = Bm25aCall::default();
                q.p[0] = pg_handles;
                q.i[0] = 2;
                q.b[0] = isc;
                check_st(bm25a_leaf_cscan(10, &mut q, &mut eb), &eb);
                if q.b[1] && wd {
                    let mut d = Bm25aCall::default();
                    d.p[0] = pg_handles;
                    d.i[0] = 6;
                    check_st(bm25a_leaf_cscan(20, &mut d, &mut eb), &eb);
                    doc = d.p[1];
                }
                q.b[1] && (!wd || !doc.is_null())
            } else if wd {
                let mut d = Bm25aCall::default();
                d.p[0] = pg_handles;
                d.i[0] = 6;
                check_st(bm25a_leaf_cscan(20, &mut d, &mut eb), &eb);
                doc = d.p[1];
                !doc.is_null()
            } else {
                true
            };
            *blk_io = tid.block();
            *off_io = tid.ip_posid;
            *ok_out = ok;
            if !doc_out.is_null() {
                *doc_out = doc;
            }
        })
    }
}

pub(crate) unsafe fn cscan_epq_finish_rs(
    pg_handles: *mut c_void,
    score: f32,
    max_score: f32,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut q = Bm25aCall::default();
        q.p[0] = pg_handles;
        q.i[0] = 3;
        q.f = [f64::from(score), f64::from(max_score), 0.0, 0.0];
        let st = bm25a_leaf_cscan(10, &mut q, err);
        if st == SiftStatus::Ok {
            *slot_out = q.p[1];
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
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..(h.nattr as usize) {
            let mut t = *src.add(i);
            if (i as c_int) < h.nattr_base {
                let mut ev = Bm25aCall::default();
                ev.p[0] = pg_handles;
                ev.i = [2, i as i64, 0, 0, 0, 0];
                check_st(bm25a_leaf_cscan(20, &mut ev, &mut eb), &eb);
                if ev.b[0] {
                    let isn = ev.b[1];
                    let d = ev.u[0];
                    let pt = ev.u[1] as u32;
                    if t.op == SIFT_AT_IN || t.op == SIFT_AT_NOT_IN {
                        let mut set: *mut i64 = ptr::null_mut();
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
            *at.add(m) = t;
            m += 1;
        }
        (false, at, m as c_int)
    }
}
