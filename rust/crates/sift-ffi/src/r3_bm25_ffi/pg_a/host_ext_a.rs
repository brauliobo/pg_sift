//! CustomScan, Keyed, ScoreFallback, and Facet leaf wrappers over
//! `bm25a_leaf_cscan` and `bm25a_leaf_facet` in `src/host_pg/bm25_pg_a_ext.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::bm25_engine::SiftQNode;
use crate::r3_bm25_ffi::eval_abi::{CSiftGroupCounts, CSiftPageMatch};
use crate::r3_bm25_ffi::pg_a::host_a::{Bm25aCall, leaf_try};
use crate::r3_bm25_ffi::pg_a::host_b::{
    Bm25aCScanPlanInfo, Bm25aColDesc, Bm25aHybridBatch, Bm25aScanStats,
};
pub(crate) use crate::r3_bm25_ffi::pg_a::host_facet::*;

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
    pub(crate) fn bm25a_cscan_start_op_try(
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
    ) -> SiftStatus;
    pub(crate) fn bm25a_facet_eval_chunk_try(
        heap: *mut c_void,
        index: *mut c_void,
        plan: *mut c_void,
        collectcx: *mut c_void,
        lo_sb: u32,
        page_cb: unsafe extern "C" fn(*mut c_void, u32, *const u64) -> bool,
        page_arg: *mut c_void,
        total_out: *mut i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_facet_wbuf_scan_try(
        fst: *mut c_void,
        cb: unsafe extern "C" fn(*mut c_void, u32, u16, *const u8, c_int) -> SiftStatus,
        cb_ctx: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn bm25a_facet_f2_chunk_run_try(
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
    ) -> SiftStatus;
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
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = node;
    unsafe { csc_nf(1, a) };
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
    let mut a = Bm25aCall::default();
    a.set_p(&[node, pg_handles, ancestors, es, tot.cast_mut().cast()]);
    a.i = [
        i64::from(mode),
        k,
        i64::from(nattr_disp),
        nsearches,
        i64::from(nkeys),
        kpasses,
    ];
    a.f[0] = gate;
    a.f[1] = gate_to;
    a.b = [ties, gated, secure, false];
    unsafe { bm25a_leaf_cscan(3, &mut a, err) }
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
    let mut a = Bm25aCall::default();
    a.set_p(&[node, pg_handles, pcxt_or_toc, coord]);
    a.i[0] = i64::from(op);
    a.i[1] = i64::from(mode);
    let st = unsafe { bm25a_leaf_cscan(4, &mut a, err) };
    if st == SiftStatus::Ok && !size_out.is_null() {
        unsafe { *size_out = a.u[0] as usize };
    }
    st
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
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = pm_out.cast();
    a.b[0] = need_heap;
    let st = unsafe { bm25a_leaf_cscan(6, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok_out = a.b[1] };
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_vis_filter_page_try(
    pg_handles: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    vm_sb_io: *mut u32,
    allvis: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = offmask.cast();
    a.p[2] = allvis.cast();
    a.u[0] = u64::from(blk);
    a.u[1] = u64::from(unsafe { *vm_sb_io });
    let st = unsafe { bm25a_leaf_cscan(7, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *vm_sb_io = a.u[1] as u32 };
    }
    st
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
        leaf_try(
            bm25a_leaf_cscan,
            8,
            err,
            |a| {
                a.p[0] = pg_handles;
                a.u[0] = u64::from(blk);
                a.u[1] = u64::from(off);
                a.b[0] = need_recheck;
            },
            |a| {
                *pass_out = a.b[1];
                *slot_out = a.p[1];
            },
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
    unsafe {
        leaf_try(
            bm25a_leaf_cscan,
            9,
            err,
            |a| {
                a.p[0] = pg_handles;
                a.b[0] = late;
                a.i = [nread, nkept, want, 0, 0, 0];
            },
            |a| {
                *blk_out = a.u[0] as u32;
                *off_out = a.u[1] as u16;
                *score_out = a.f[0] as f32;
                *ok_out = a.b[1];
            },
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
    let mut a = Bm25aCall {
        p: [
            pg_handles,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ],
        u: [u64::from(blk), u64::from(off), 0, 0, 0, 0],
        f: [f64::from(score), f64::from(max_score), 0.0, 0.0],
        b: [late, false, false, false],
        ..Default::default()
    };
    let st = unsafe { bm25a_leaf_cscan(10, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *kept_out = a.b[1];
            *slot_out = a.p[1];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_rank_reopen(pg_handles: *mut c_void) {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    unsafe { csc_nf(11, a) };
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
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = allvis.cast();
    a.u[0] = u64::from(unsafe { *blk_io });
    a.u[1] = u64::from(unsafe { *off_io });
    a.u[2] = u64::from(unsafe { *vm_sb_io });
    a.b = [want_doc, late, is_count, kept_only];
    let st = unsafe { bm25a_leaf_cscan(12, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *blk_io = a.u[0] as u32;
            *off_io = a.u[1] as u16;
            *vm_sb_io = a.u[2] as u32;
            *ok_out = a.b[0];
            if !doc_out.is_null() {
                *doc_out = a.p[2];
            }
        }
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_count_try(
    pg_handles: *mut c_void,
    empty: bool,
    grouped: bool,
    gcounts_out: *mut CSiftGroupCounts,
    scalar_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.p[1] = gcounts_out.cast();
    a.b[0] = empty;
    a.b[1] = grouped;
    let st = unsafe { bm25a_leaf_cscan(13, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *scalar_out = a.i[0] };
    }
    st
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
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    let st = unsafe { bm25a_leaf_cscan(17, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *score_out = a.f[0] as f32;
            *ok_out = a.b[0];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_epq_finish_try(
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
    let st = unsafe { bm25a_leaf_cscan(18, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *slot_out = a.p[1] };
    }
    st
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
        leaf_try(
            bm25a_leaf_fb,
            19,
            err,
            |a| {
                a.p[0] = pg_handles;
                a.i[0] = i64::from(semi_idx);
                a.i[1] = i64::from(max_set);
            },
            |a| {
                *col_out = a.i[2] as c_int;
                *set_out = a.p[1].cast();
                *nset_out = a.i[3] as c_int;
            },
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
    let mut a = Bm25aCall::default();
    a.set_p(&[pg_handles, round_cx, pa, pb, mask.cast_mut().cast()]);
    a.i[0] = i64::from(op);
    a.u[0] = unsafe { *tid_io };
    a.u[1] = held as u64;
    a.f[0] = f64::from(unsafe { *score_io });
    let st = unsafe { bm25a_leaf_fb(21, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *tid_io = a.u[0];
            *score_io = a.f[0] as f32;
            *out_ptr = a.p[5];
            *out_int = a.i[1] as c_int;
            *out_bool = a.b[0];
        }
    }
    st
}
pub(crate) unsafe fn bm25a_cscan_rank_next_k(k: i64) -> i64 {
    crate::r3_bm25_ffi::rank_search::sift_rank_next_k(k)
}
pub(crate) unsafe fn bm25a_cscan_keyed_row_bytes(nkeys: c_int) -> usize {
    let mut a = Bm25aCall::default();
    a.i[0] = i64::from(nkeys);
    unsafe { fb_nf(23, a).u[0] as usize }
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
    let mut a = Bm25aCall::default();
    a.set_p(&[node, estate]);
    a.i[0] = i64::from(eflags);
    let st = unsafe { bm25a_leaf_fb(24, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *nclause_out = a.i[1] as c_int;
            *need_max_out = a.b[0];
            *pg_handles_out = a.p[2];
        }
    }
    st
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
        leaf_try(
            bm25a_leaf_fb,
            25,
            err,
            |a| {
                a.p[0] = pg_handles;
                a.i[0] = i64::from(idx);
            },
            |a| {
                *root_out = a.p[1].cast();
                *k1_out = a.f[0] as f32;
                *b_out = a.f[1] as f32;
                *ok_out = a.b[0];
            },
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
    let mut a = Bm25aCall::default();
    a.p[0] = pg_handles;
    a.i = [i64::from(op), i64::from(idx), 0, 0, 0, 0];
    a.f = [f64::from(score), f64::from(max_score), 0.0, 0.0];
    a.b[0] = keep;
    let st = unsafe { bm25a_leaf_fb(26, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { (*ok_out, *ptr_out) = (a.b[1], a.p[1]) };
    }
    st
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
    let mut a = Bm25aCall::default();
    a.p = [
        root,
        rel,
        best,
        tlist,
        clauses,
        order.cast_mut().cast(),
        bucket.cast_mut().cast(),
        ptr::null_mut(),
    ];
    a.i[0] = i64::from(n);
    let st = unsafe { bm25a_leaf_fb(28, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_plan = a.p[7] };
    }
    st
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
    let mut a = Bm25aCall::default();
    a.p[0] = root;
    a.p[1] = rel;
    let st = unsafe { bm25a_leaf_fb(29, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *seq_total_out = a.f[0];
            *rel_tuples_out = a.f[1];
            *rel_rows_out = a.f[2];
            *cpu_op_out = a.f[3];
            *cpu_tuple_out = f64::from_bits(a.u[0]);
        }
    }
    st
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
