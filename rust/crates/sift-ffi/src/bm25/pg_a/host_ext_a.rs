//! CustomScan, Keyed, ScoreFallback, and Facet leaf wrappers over
//! `bm25a_leaf_cscan` and `bm25a_leaf_facet` in `src/host_pg/bm25_pg_a_ext.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25::eval_abi::{CSiftGroupCounts, CSiftPageMatch};
use crate::bm25::pg_a::host_a::{Bm25aCall, leaf_try};
use crate::bm25::pg_a::host_b::{
    Bm25aCScanPlanInfo, Bm25aColDesc, Bm25aHybridBatch, Bm25aScanStats,
};
pub(crate) use crate::bm25::pg_a::host_facet::*;
use crate::bm25_engine::SiftQNode;

unsafe extern "C" {
    pub(crate) fn bm25a_leaf_cscan(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_leaf_fb(op: c_int, a: *mut Bm25aCall, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn bm25a_leaf_facet(
        op: c_int,
        a: *mut Bm25aCall,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_cscan_exec_leaf_try(
        node: *mut c_void,
        indexoid: u32,
        pg_handles: *mut c_void,
        scan_next_cb: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        epq_cb: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
        epq_active_out: *mut bool,
        slot_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_start_op_try(
    op: c_int,
    pg_handles: *mut c_void,
    mode: c_int,
    k: i64,
    ties: bool,
    nkeys: c_int,
    need_max: bool,
    verify_cb: Option<
        unsafe extern "C" fn(*mut c_void, *const c_void, bool, *mut *mut c_void) -> bool,
    >,
    verify_arg: *mut c_void,
    empty_io: *mut bool,
    need_heap_out: *mut bool,
    max_score_out: *mut f32,
    plan_docs_out: *mut f64,
    stats_out: *mut Bm25aScanStats,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust CScan startup/teardown orchestrator.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_start_op_rs(
            op,
            pg_handles,
            mode,
            k,
            ties,
            nkeys,
            need_max,
            verify_cb,
            verify_arg,
            empty_io,
            need_heap_out,
            max_score_out,
            plan_docs_out,
            stats_out,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_eval_chunk_try(
    heap: *mut c_void,
    index: *mut c_void,
    plan: *mut c_void,
    collectcx: *mut c_void,
    lo_sb: u32,
    page_cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    page_arg: *mut c_void,
    total_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust facet chunk evaluator.
    unsafe {
        crate::bm25::pg_a::facet_exec::facet_eval_chunk_rs(
            heap, index, plan, collectcx, lo_sb, page_cb, page_arg, total_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_facet_wbuf_scan_try(
    fst: *mut c_void,
    cb: unsafe extern "C" fn(*mut c_void, u32, u16, *const u8, c_int) -> SiftStatus,
    cb_ctx: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust wbuf facet scanner.
    unsafe { crate::bm25::pg_a::facet_exec::facet_wbuf_scan_rs(fst, cb, cb_ctx, err) }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_facet_f2_chunk_run_try(
    heap: *mut c_void,
    index: *mut c_void,
    col_idx: *mut c_void,
    ops: *const c_void,
    tquals: *mut c_void,
    chunkcx: *mut c_void,
    query: *const u8,
    qlen: c_int,
    lo_sb: u32,
    leaf: c_int,
    page_cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
    page_arg: *mut c_void,
    rls_flush_cb: unsafe extern "C" fn(*mut c_void) -> SiftStatus,
    rls_flush_arg: *mut c_void,
    sink_cb: unsafe extern "C" fn(*mut c_void, *const Bm25aHybridBatch),
    sink_arg: *mut c_void,
    br_slot: *mut *mut c_void,
    rc_slot: *mut *mut c_void,
    ntids_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust F2 facet chunk runner.
    unsafe {
        crate::bm25::pg_a::facet_exec::facet_f2_chunk_run_rs(
            heap,
            index,
            col_idx,
            ops,
            tquals,
            chunkcx,
            query,
            qlen,
            lo_sb,
            leaf,
            page_cb,
            page_arg,
            rls_flush_cb,
            rls_flush_arg,
            sink_cb,
            sink_arg,
            br_slot,
            rc_slot,
            ntids_out,
            err,
        )
    }
}

#[inline]
unsafe fn csc_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_cscan(op, &mut a, ptr::null_mut()) };
    a
}
#[inline]
unsafe fn fb_nf(op: c_int, mut a: Bm25aCall) -> Bm25aCall {
    let _ = unsafe { bm25a_leaf_fb(op, &mut a, ptr::null_mut()) };
    a
}

/* ---- CScan / Keyed / Fallback leaves (bm25a_leaf_cscan) ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_begin_leaf_try(
    node: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
    info_out: *mut Bm25aCScanPlanInfo,
    pg_handles_out: *mut *mut c_void,
    cols_out: *mut Bm25aColDesc,
    cols_cap: c_int,
    limit_vals_out: *mut i64,
    limit_nulls_out: *mut bool,
    limit_n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.set_p(&[
        node,
        estate,
        info_out.cast(),
        cols_out.cast(),
        limit_vals_out.cast(),
        limit_nulls_out.cast(),
    ]);
    a.i[0] = i64::from(eflags);
    a.i[1] = i64::from(cols_cap);
    let st = unsafe { bm25a_leaf_cscan(0, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *pg_handles_out = a.p[6];
            *limit_n_out = a.i[2] as c_int;
        }
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_end_leaf(pg_handles: *mut c_void, node: *mut c_void) {
    unsafe { crate::bm25::pg_a::scan_exec_b::cscan_end_rs(pg_handles, node) };
}
pub(crate) unsafe fn bm25a_cscan_rescan_leaf(pg_handles: *mut c_void, node: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = node;
    unsafe { csc_nf(2, a) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_explain_leaf_try(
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
        crate::bm25::pg_a::scan_exec_b::cscan_explain_rs(
            node, pg_handles, ancestors, es, mode, k, ties, nattr_disp, gated, gate, gate_to,
            secure, nsearches, nkeys, kpasses, tot, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_dsm_op_try(
    op: c_int,
    node: *mut c_void,
    pg_handles: *mut c_void,
    pcxt_or_toc: *mut c_void,
    coord: *mut c_void,
    mode: c_int,
    size_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust DSM orchestrator.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_dsm_op_rs(
            op,
            node,
            pg_handles,
            pcxt_or_toc,
            coord,
            mode,
            size_out,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_fill_slot_try(
    pg_handles: *mut c_void,
    score: f32,
    max_score: f32,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.f[0] = f64::from(score);
    a.f[1] = f64::from(max_score);
    let st = unsafe { bm25a_leaf_cscan(5, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *slot_out = a.p[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_iter_next_try(
    pg_handles: *mut c_void,
    need_heap: bool,
    pm_out: *mut CSiftPageMatch,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust iterator/prefetch ring.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_iter_next_rs(pg_handles, need_heap, pm_out, ok_out, err)
    }
}
pub(crate) unsafe fn bm25a_cscan_vis_filter_page_try(
    pg_handles: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    vm_sb_io: *mut u32,
    allvis: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust visibility page filter.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_vis_filter_page_rs(
            pg_handles, blk, offmask, vm_sb_io, allvis, err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_unordered_fetch_try(
    pg_handles: *mut c_void,
    blk: u32,
    off: u16,
    need_recheck: bool,
    pass_out: *mut bool,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::scan_exec_b::cscan_unordered_fetch_rs(
            pg_handles,
            blk,
            off,
            need_recheck,
            pass_out,
            slot_out,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_rank_next_try(
    pg_handles: *mut c_void,
    late: bool,
    nread: i64,
    nkept: i64,
    want: i64,
    blk_out: *mut u32,
    off_out: *mut u16,
    score_out: *mut f32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust ranker advance.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_rank_next_rs(
            pg_handles, late, nread, nkept, want, blk_out, off_out, score_out, ok_out, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_rank_check_hit_try(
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
        crate::bm25::pg_a::scan_exec_b::cscan_rank_check_hit_rs(
            pg_handles, blk, off, score, max_score, late, kept_out, slot_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_rank_reopen(pg_handles: *mut c_void) {
    // SAFETY: delegates to Rust rank reopen.
    unsafe { crate::bm25::pg_a::scan_exec::cscan_rank_reopen_rs(pg_handles) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_verify_leaf_try(
    pg_handles: *mut c_void,
    blk_io: *mut u32,
    off_io: *mut u16,
    want_doc: bool,
    late: bool,
    is_count: bool,
    vm_sb_io: *mut u32,
    allvis: *mut u64,
    kept_only: bool,
    ok_out: *mut bool,
    doc_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::scan_exec_b::cscan_verify_leaf_rs(
            pg_handles, blk_io, off_io, want_doc, late, is_count, vm_sb_io, allvis, kept_only,
            ok_out, doc_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_count_try(
    pg_handles: *mut c_void,
    empty: bool,
    grouped: bool,
    gcounts_out: *mut CSiftGroupCounts,
    scalar_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust count evaluator.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_count_rs(
            pg_handles,
            empty,
            grouped,
            gcounts_out,
            scalar_out,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_count_slot_try(
    pg_handles: *mut c_void,
    grouped: bool,
    gcounts: *const CSiftGroupCounts,
    idx: c_int,
    scalar_n: i64,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = gcounts.cast_mut().cast();
    a.b[0] = grouped;
    a.i[0] = i64::from(idx);
    a.i[1] = scalar_n;
    let st = unsafe { bm25a_leaf_cscan(14, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *slot_out = a.p[2] };
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_count_tuples(pg_handles: *mut c_void, n: i64) {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.i[0] = n;
    unsafe { csc_nf(15, a) };
}
pub(crate) unsafe fn bm25a_cscan_epq_fetch_try(
    pg_handles: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    let st = unsafe { bm25a_leaf_cscan(16, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[0] };
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_epq_eval_doc_try(
    pg_handles: *mut c_void,
    score_out: *mut f32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates to Rust EPQ doc evaluator.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_epq_eval_doc_rs(pg_handles, score_out, ok_out, err)
    }
}
pub(crate) unsafe fn bm25a_cscan_epq_finish_try(
    pg_handles: *mut c_void,
    score: f32,
    max_score: f32,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::scan_exec_b::cscan_epq_finish_rs(
            pg_handles, score, max_score, slot_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_semi_scan_try(
    pg_handles: *mut c_void,
    semi_idx: c_int,
    max_set: c_int,
    col_out: *mut c_int,
    set_out: *mut *mut i64,
    nset_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::scan_exec_b::cscan_semi_scan_rs(
            pg_handles, semi_idx, max_set, col_out, set_out, nset_out, err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_attr_append(
    pg_handles: *mut c_void,
    col: c_int,
    set: *mut i64,
    nset: c_int,
) {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = set.cast();
    a.i[0] = i64::from(col);
    a.i[1] = i64::from(nset);
    unsafe { fb_nf(20, a) };
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_cscan_keyed_op_try(
    op: c_int,
    pg_handles: *mut c_void,
    round_cx: *mut c_void,
    pa: *mut c_void,
    pb: *mut c_void,
    tid_io: *mut u64,
    score_io: *mut f32,
    mask: *const u64,
    held: usize,
    out_ptr: *mut *mut c_void,
    out_int: *mut c_int,
    out_bool: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: delegates hitspill/filter/rank keyed ops to Rust.
    unsafe {
        crate::bm25::pg_a::scan_exec::cscan_keyed_op_rs(
            op, pg_handles, round_cx, pa, pb, tid_io, score_io, mask, held, out_ptr, out_int,
            out_bool, err,
        )
    }
}
pub(crate) unsafe fn bm25a_cscan_rank_next_k(k: i64) -> i64 {
    crate::bm25::rank_search::sift_rank_next_k(k)
}
pub(crate) unsafe fn bm25a_cscan_keyed_row_bytes(nkeys: c_int) -> usize {
    crate::bm25::pg_a::scan_exec::cscan_keyed_row_bytes_rs(nkeys)
}
pub(crate) unsafe fn bm25a_fb_begin_leaf_try(
    node: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
    nclause_out: *mut c_int,
    need_max_out: *mut bool,
    pg_handles_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::scan_init::fb_begin_rs(
            node,
            estate,
            eflags,
            nclause_out,
            need_max_out,
            pg_handles_out,
            err,
        )
    }
}
pub(crate) unsafe fn bm25a_fb_bind_clause_try(
    pg_handles: *mut c_void,
    idx: c_int,
    root_out: *mut *const SiftQNode,
    k1_out: *mut f32,
    b_out: *mut f32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::bm25::pg_a::scan_exec_b::fb_bind_clause_rs(
            pg_handles, idx, root_out, k1_out, b_out, ok_out, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_fb_scan_op_try(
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
    unsafe {
        crate::bm25::pg_a::scan_exec_b::fb_scan_op_rs(
            op, pg_handles, idx, keep, score, max_score, ok_out, ptr_out, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_fb_plan_leaf_try(
    root: *mut c_void,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    n_out: *mut c_int,
    levels: *mut u32,
    pseudo: *mut bool,
    rscore: *mut bool,
    cap: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p = [
        root,
        rel,
        best,
        tlist,
        clauses,
        levels.cast(),
        pseudo.cast(),
        rscore.cast(),
    ];
    a.i[0] = i64::from(cap);
    let st = unsafe { bm25a_leaf_fb(27, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *n_out = a.i[1] as c_int };
    }
    st
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_fb_plan_build_try(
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
        crate::bm25::pg_a::scan_exec_b::fb_plan_build_rs(
            root, rel, best, tlist, clauses, order, bucket, n, out_plan, err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn bm25a_fb_publish_leaf_try(
    root: *mut c_void,
    rel: *mut c_void,
    seq_total_out: *mut f64,
    rel_tuples_out: *mut f64,
    rel_rows_out: *mut f64,
    cpu_op_out: *mut f64,
    cpu_tuple_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        leaf_try(
            bm25a_leaf_fb,
            29,
            err,
            |a| {
                a.p[0] = root;
                a.p[1] = rel;
            },
            |a| {
                *seq_total_out = a.f[0];
                *rel_tuples_out = a.f[1];
                *rel_rows_out = a.f[2];
                *cpu_op_out = a.f[3];
                *cpu_tuple_out = f64::from_bits(a.u[0]);
            },
        )
    }
}
pub(crate) unsafe fn bm25a_fb_publish_finish_try(
    rel: *mut c_void,
    startup: f64,
    total: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = rel;
    a.f[0] = startup;
    a.f[1] = total;
    unsafe { bm25a_leaf_fb(30, &mut a, err) }
}
