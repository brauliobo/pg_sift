//! Rust interception for BM25 maintenance, promotion, and merge leaf ops (`op 10..=16`),
//! calling Rust `sift-ffi` and verified PostgreSQL symbols directly under `SIFT_HOST_TRY`.
//!
//! Replaces ~600 C LOC formerly in `src/host_pg/bm25_pg_b_maint.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::bm25_engine::analyze::sift_analyzer_reset;
use crate::bm25_engine::analyze_api::{sift_analyzer_create, sift_analyzer_expand_prefixes};
use crate::bm25_engine::{SiftAnalyzerConfig, SiftTermFreq};
use crate::flip1_bm25::caches_api::{sift_merge_pick, sift_merge_pick_dead};
use crate::flip1_bm25::fielddl_api::sift_seg_index_nfields;
use crate::flip1_bm25::inv_api::{
    CSiftInvBuf, sift_inv_add, sift_inv_create, sift_inv_empty, sift_inv_f21, sift_inv_fields,
    sift_inv_fits, sift_inv_full, sift_inv_small_doc, sift_inv_spill, sift_inv_write,
};
use crate::flip1_bm25::merge::{SiftMergePolicy, SiftMergeQueue, sift_merge_exclude};
use crate::flip1_bm25::SiftSegEntry;
use crate::maint_pg_ffi::core_ops::maint_unlock_mode;
use crate::maint_pg_ffi::core_ops_req::{
    sift_maint_register_worker, sift_maint_replace, sift_maint_request_worker,
    sift_maint_worker_stay,
};
use crate::r3_ajsp_ffi::maint_orch::CSiftMaintInputs;
use crate::r3_ajsp_ffi::maint_quar_entry_ffi::sift_quarantine_stopped;
use crate::r3_ajsp_ffi::quar_orch::sift_index_known_out;
use crate::r3_bm25_ffi::host::{
    check_interrupts, r3_host_alloc, r3_host_mcxt_current, r3_host_mcxt_switch, r3_host_mem_sample,
    r3_host_repalloc,
};
use crate::r3_bm25_ffi::host_ops::eval_ops::r3_eval_dir_k1_b;
use crate::r3_bm25_ffi::host_ops::live_ops::{r3_host_analyzer_cfg_from_index, r3_host_dir_segs};
use crate::r3_bm25_ffi::pg_a::build_ranges::{
    ranges_close_impl, ranges_publish_impl, ranges_stitch_impl,
};
use crate::r3_bm25_ffi::pg_a::doc::{
    sift_doc_next, sift_doctext_close, sift_doctext_exists, sift_doctext_open, sift_doctext_prime,
    sift_doctext_terms, sift_doctext_writers_busy,
};
use crate::r3_bm25_ffi::pg_a::host_a::{Bm25aDocTextState, bm25a_ereport_try};
use crate::r3_bm25_ffi::pg_a::host_doc::bm25a_doctext_get_state;
use crate::r3_bm25_ffi::pg_a::ranges_exec::{check_st, sh_ptrs};
use crate::r3_bm25_ffi::pg_b::exports::{bm25_merge_step_cb, bm25_promote_step_cb};
use crate::r3_bm25_ffi::pg_b::pg_syms::{
    BYTEA_LESS_OP, BYTEAOID, CommitTransactionCommand, FreeErrorData, MemoryContextDelete,
    PopActiveSnapshot, ROW_EXCLUSIVE_LOCK, SIFT_SEG_WBUF_SEALED, TUPLESORT_RANDOMACCESS,
    index_close, palloc0, pfree, pg_try, sift_vacuum_delay_point, tuplesort_begin_datum,
    tuplesort_end, tuplesort_performsort,
};
use crate::r3_bm25_ffi::pg_b::{Bm25PgCall, sift_bm25_pg_op};
use crate::r3_bm25_ffi::runs::runs_api::sift_runs_write;
use crate::r3_bm25_ffi::runs::runs_segs_api::{
    sift_run_from_segment, sift_seg_read_plan_admit, sift_segs_cuts, sift_segs_write,
    sift_segs_write_docs,
};
use crate::r3_bm25_ffi::runs::{CSiftRun, CSiftTermCut};
use crate::r3_bm25_ffi::seg_abi::{
    CItemPointerData, CSiftScoreRef, CSiftSegSink, CSiftSegment, SIFT_SEG_POSITIONS,
};
use crate::r3_bm25_ffi::seg_api::sift_seg_open_once;
use crate::r3_bm25_ffi::seg_live_api::sift_seg_stream;
use crate::r3_bm25_ffi::segment::sift_seg_close;
use crate::r3_bm25_ffi::writer::sift_segw_score_ref;
use crate::r3_core_ffi::crt::io_stream::sift_wt_finish;
use crate::r3_core_ffi::crt::runtime_ext::{sift_mem_allocset_create, sift_subxact_rethrow};
use crate::r3_core_ffi::crt::worker_par::{
    sift_par_end, sift_par_stop, sift_par_wait, sift_worker_ok,
};
use crate::r3_core_ffi::memtrack::{
    sift_mem_budget_bytes, sift_mem_maint_kb, sift_mem_par_budget,
};
use crate::r3_core_ffi::ops_inspect::sift_log_maint;
use crate::r3_f1_ct_ffi::core_f1_store_abi::{sift_dir_read, sift_dir_version};
use crate::r3_f1_ct_ffi::core_f1_store_abi2::{sift_dir_free, sift_store_meta_has_flag};
use crate::r3_f1_ct_ffi::f1_store_entry_ffi::{sift_recycle, sift_store_new_gen};

const SIFT_SKIP_VACUUM: u32 = 1;
const SIFT_BUDGET_MAINT_MEM: c_int = 1;
const SIFT_META_BM25_64BIT: u32 = 1 << 4;
const MAX_RANGES: usize = 64;

#[inline]
unsafe fn mem_assert_within_opt(t: *mut c_void) {
    #[cfg(feature = "testing")]
    // SAFETY: delegates to testing memory tracker check.
    unsafe {
        crate::r3_core_ffi::core_test::mem_leak::sift_mem_assert_within(t);
    }
    #[cfg(not(feature = "testing"))]
    let _ = t;
}

#[repr(C)]
struct CDocCursor {
    sort: *mut c_void,
    key: u64,
    dl: u16,
    nterms: u32,
    terms: *mut SiftTermFreq,
    maxterms: u32,
    any: bool,
}

struct HealCtx {
    dt: *mut c_void,
    inv: *mut CSiftInvBuf,
    run: *mut *mut CSiftRun,
    n: c_int,
    max: c_int,
}

unsafe extern "C" fn merge_budget_for_cb(n: c_int) -> usize {
    // SAFETY: pure budget query.
    unsafe { sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, n, 1) }
}

unsafe fn runlist_add(h: &mut HealCtx, r: *mut CSiftRun) {
    // SAFETY: grows `h.run` in PG memory context via `r3_host_repalloc`.
    unsafe {
        if h.n == h.max {
            h.max *= 2;
            let mut eb = SiftErrBuf::zeroed();
            let mut ptr_io = h.run.cast();
            check_st(
                r3_host_repalloc(
                    ptr_io,
                    (h.max as usize) * size_of::<*mut CSiftRun>(),
                    false,
                    &mut ptr_io,
                    &mut eb,
                ),
                &eb,
            );
            h.run = ptr_io.cast();
        }
        *h.run.add(h.n as usize) = r;
        h.n += 1;
    }
}

unsafe fn inv_add_one(
    h: &mut HealCtx,
    dt: *mut c_void,
    tid: *const CItemPointerData,
    t: *mut SiftTermFreq,
    n: c_int,
    dl: u32,
    len: c_int,
) {
    // SAFETY: mirrors C `inv_add_one` inside `SIFT_HOST_TRY`.
    unsafe {
        if !dt.is_null()
            && (len as usize) >= sift_inv_small_doc(h.inv)
            && !sift_inv_empty(h.inv)
            && !sift_inv_fits(h.inv, n, len.max(0) as usize)
        {
            let sp = sift_inv_spill(h.inv);
            runlist_add(h, sp);
        }
        sift_inv_add(h.inv, tid.cast(), t, n, dl);
        if !dt.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let mut cc = Bm25PgCall::zeroed();
            cc.i[0] = 9;
            cc.p[0] = dt;
            check_st(sift_bm25_pg_op(14, &raw mut cc, &mut eb), &eb);
            if !cc.p[1].is_null() {
                sift_analyzer_reset(cc.p[1].cast());
            }
        }
        if sift_inv_full(h.inv) {
            let sp = sift_inv_spill(h.inv);
            runlist_add(h, sp);
        }
    }
}

unsafe extern "C" fn heal_docs_cb(
    arg: *mut c_void,
    keys: *const u64,
    _dl: *const u16,
    _fdl: *const u16,
    n: c_int,
) {
    // SAFETY: iterates keys and re-analyzes docs via `sift_doctext_terms`.
    unsafe {
        let h = &mut *arg.cast::<HealCtx>();
        let mut eb = SiftErrBuf::zeroed();
        for i in 0..(n.max(0) as usize) {
            if let Err(ist) = check_interrupts(&mut eb) {
                check_st(ist, &eb);
            }
            let k = *keys.add(i);
            let tid = CItemPointerData::new((k >> 16) as u32, (k & 0xFFFF) as u16);
            let mut terms: *mut SiftTermFreq = ptr::null_mut();
            let (mut nt, mut len) = (0 as c_int, 0 as c_int);
            let mut doclen = 0u32;
            if sift_doctext_terms(
                h.dt,
                (&raw const tid).cast(),
                (&raw mut terms).cast(),
                &mut nt,
                &mut doclen,
                &mut len,
            ) {
                inv_add_one(h, h.dt, &tid, terms, nt, doclen, len);
            }
        }
    }
}

unsafe fn inv_create_for(
    index: *mut c_void,
    budget: usize,
    cx: *mut c_void,
    positions: bool,
) -> *mut CSiftInvBuf {
    // SAFETY: mirrors C `inv_create_for`.
    unsafe {
        let inv = sift_inv_create(budget, cx.cast(), positions);
        sift_inv_f21(inv, sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT));
        let mut cfg = SiftAnalyzerConfig::zeroed();
        let mut eb = SiftErrBuf::zeroed();
        check_st(r3_host_analyzer_cfg_from_index(index, &mut cfg, &mut eb), &eb);
        if cfg.nfields > 0 {
            sift_inv_fields(inv, c_int::from(cfg.nfields));
        }
        inv
    }
}

pub(crate) fn try_maint_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    let sub = c.i[0];
    match (op, sub) {
        (10, 0 | 1 | 2 | 6) => Some(pg_try(|| unsafe {
            match sub {
                0 => sift_vacuum_delay_point(),
                1 => {
                    let snap = sift_dir_read(c.p[0]).cast::<c_void>();
                    let (mut k1, mut b) = (0.0f32, 0.0f32);
                    r3_eval_dir_k1_b(snap, &mut k1, &mut b);
                    c.p[1] = snap;
                    c.f[0] = f64::from(k1);
                    c.f[1] = f64::from(b);
                }
                2 => sift_dir_free(c.p[0].cast()),
                6 => {
                    if !sift_index_known_out(c.p[0]) {
                        let _ = sift_maint_register_worker(c.p[0], c.i[1] as u32);
                    }
                }
                _ => {}
            }
        })),
        (11, 1 | 2 | 3 | 4 | 7 | 8) => Some(pg_try(|| unsafe {
            match sub {
                1 => maint_unlock_mode(c.p[0], ROW_EXCLUSIVE_LOCK),
                2 => {
                    sift_worker_ok(c.p[0], c.i[1] as c_int, c.i[2]);
                    if c.b[0] {
                        let _ = sift_maint_request_worker(c.p[0], c.i[3] as u32);
                    }
                }
                3 => sift_log_maint(c.p[0], c"maintenance worker finished".as_ptr(), c.i[1], -1, -1),
                4 => {
                    if !c.p[0].is_null() {
                        index_close(c.p[0], ROW_EXCLUSIVE_LOCK);
                    }
                    mem_assert_within_opt(c.p[1]);
                    let _ = r3_host_mcxt_switch(c.p[2]);
                    MemoryContextDelete(c.p[3]);
                    CommitTransactionCommand();
                }
                7 => {
                    if !c.p[0].is_null() {
                        index_close(c.p[0], ROW_EXCLUSIVE_LOCK);
                    }
                    CommitTransactionCommand();
                }
                8 => sift_maint_worker_stay(
                    c.u[0] as u32,
                    c.i[1],
                    if c.b[0] {
                        bm25_promote_step_cb as *const c_void
                    } else {
                        bm25_merge_step_cb as *const c_void
                    },
                ),
                _ => {}
            }
        })),
        (12, 3 | 5 | 7) => Some(pg_try(|| unsafe {
            match sub {
                3 => FreeErrorData(c.p[0]),
                5 => {
                    sift_quarantine_stopped(c.p[0], SIFT_SKIP_VACUUM);
                    FreeErrorData(c.p[1]);
                }
                7 => sift_subxact_rethrow(c.p[0]),
                _ => {}
            }
        })),
        (13, 4 | 5 | 8 | 11 | 12) => Some(pg_try(|| unsafe {
            match sub {
                4 => {
                    if c.i[1] == 0 {
                        c.p[3] = sift_run_from_segment(c.p[0].cast(), c.p[1].cast(), c.p[2]).cast();
                    } else if c.i[1] == 1 {
                        sift_runs_write(
                            c.p[2].cast(),
                            c.i[2] as c_int,
                            c.p[1],
                            sift_store_new_gen(c.p[0]),
                            c.p[3].cast(),
                            c.p[4].cast(),
                        );
                    } else {
                        sift_segs_write(
                            c.p[2].cast(),
                            c.i[2] as c_int,
                            c.u[0] as usize,
                            c.p[1],
                            sift_store_new_gen(c.p[0]),
                            c.p[3].cast(),
                            c.p[4].cast(),
                        );
                    }
                }
                5 => {
                    let mut nw = c.i[2] as c_int;
                    let mut stream = false;
                    c.i[3] = i64::from(sift_seg_read_plan_admit(
                        c.p[0].cast(),
                        c.i[1] as c_int,
                        nw,
                        merge_budget_for_cb,
                        &mut nw,
                        &mut stream,
                    ));
                    c.i[2] = i64::from(nw);
                    c.b[0] = stream;
                }
                8 => {
                    let old = r3_host_mcxt_switch(c.p[0]);
                    let segs = c.p[1].cast::<*mut CSiftSegment>();
                    let cuts = palloc0((MAX_RANGES - 1) * size_of::<CSiftTermCut>()).cast::<CSiftTermCut>();
                    c.i[3] = i64::from(sift_segs_cuts(
                        segs,
                        c.i[1] as c_int,
                        c.u[0],
                        c.i[2] as c_int,
                        cuts,
                    ));
                    let _ = r3_host_mcxt_switch(old);
                    c.p[2] = cuts.cast();
                    c.b[0] = sift_seg_index_nfields((*segs).cast()) > 0;
                }
                11 => {
                    let sh = c.p[2];
                    let segs = c.p[3].cast::<*mut CSiftSegment>();
                    let (_, _, ref_p, _, _, _, budget, _) = sh_ptrs(sh);
                    if !c.b[0] {
                        let mut rf = *c.p[4].cast::<CSiftScoreRef>();
                        rf.avgdl = c.f[0] as f32;
                        *ref_p.cast::<CSiftScoreRef>() = rf;
                        ranges_publish_impl(sh, c.i[2] as c_int, c.i[3] as c_int, false);
                    }
                    let sw = sift_segs_write_docs(
                        segs,
                        c.i[1] as c_int,
                        budget,
                        c.p[1],
                        c.u[0],
                        c.p[4].cast(),
                        c.p[5],
                    );
                    if c.b[0] {
                        *ref_p.cast::<CSiftScoreRef>() = sift_segw_score_ref(sw);
                        ranges_publish_impl(sh, c.i[2] as c_int, c.i[3] as c_int, false);
                    }
                    for i in 0..(c.i[1].max(0) as usize) {
                        sift_seg_close(*segs.add(i));
                    }
                    if let Err(e) = ranges_stitch_impl(sh, c.p[0], sw.cast(), c.p[6].cast()) {
                        let st = e.status();
                        let msg = e.to_string();
                        let mut eb = SiftErrBuf::zeroed();
                        crate::r3_bm25_ffi::host::set_err(&mut eb, st, &msg);
                        drop(msg);
                        drop(e);
                        check_st(st, &eb);
                    }
                    r3_host_mem_sample();
                }
                12 => {
                    if c.b[0] {
                        sift_par_stop(c.p[0]);
                        ranges_close_impl(c.p[1]);
                    } else {
                        ranges_close_impl(c.p[1]);
                        sift_par_wait(c.p[0]);
                    }
                    sift_par_end(c.p[0]);
                    PopActiveSnapshot();
                    MemoryContextDelete(c.p[2]);
                }
                _ => {}
            }
        })),
        (14, 2 | 4 | 6 | 7 | 8) => Some(pg_try(|| unsafe {
            match sub {
                2 => {
                    c.p[0] = tuplesort_begin_datum(
                        BYTEAOID,
                        BYTEA_LESS_OP,
                        0,
                        false,
                        sift_mem_maint_kb() / 2,
                        ptr::null_mut(),
                        TUPLESORT_RANDOMACCESS,
                    )
                }
                4 => tuplesort_performsort(c.p[0]),
                6 => c.p[1] = sift_doctext_open(c.p[0], c.b[0], c.b[1]),
                7 => {
                    let idx = c.p[0];
                    let wt = c.p[1];
                    let sort = c.p[2];
                    let dt = c.p[3];
                    let tracker = c.p[4];
                    let pages = c.p[5];
                    let sealed = &*c.p[6].cast::<SiftSegEntry>();
                    let wbuf_pos = c.b[0];
                    mem_assert_within_opt(tracker);
                    let mut eb = SiftErrBuf::zeroed();
                    let mut info = Bm25PgCall::zeroed();
                    info.i[0] = 10;
                    info.p[0] = idx;
                    info.p[1] = sort;
                    check_st(sift_bm25_pg_op(14, &raw mut info, &mut eb), &eb);
                    let mut rf = CSiftScoreRef {
                        k1: info.f[0] as f32,
                        b: info.f[1] as f32,
                        avgdl: 0.0,
                        avgdl_ref: [0.0; sift_bm25::SIFT_MAX_FIELDS],
                    };
                    let mut bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
                    bud = if info.b[0] {
                        bud - (bud - bud / 4).min((info.u[0] as usize) * 1024)
                    } else {
                        bud / 2
                    };
                    let mut h = HealCtx {
                        dt,
                        inv: inv_create_for(idx, bud, r3_host_mcxt_current(), !dt.is_null() || wbuf_pos),
                        run: palloc0(size_of::<*mut CSiftRun>()).cast(),
                        n: 0,
                        max: 1,
                    };
                    let mut dc = CDocCursor {
                        sort,
                        key: 0,
                        dl: 0,
                        nterms: 0,
                        terms: palloc0(size_of::<SiftTermFreq>()).cast(),
                        maxterms: 1,
                        any: false,
                    };
                    let mut pfx_an = ptr::null_mut();
                    if wbuf_pos || dt.is_null() {
                        let mut cfg = SiftAnalyzerConfig::zeroed();
                        check_st(r3_host_analyzer_cfg_from_index(idx, &mut cfg, &mut eb), &eb);
                        if cfg.prefix_len > 0 {
                            pfx_an = sift_analyzer_create(&cfg, r3_host_mcxt_current());
                        }
                    }
                    loop {
                        if !dt.is_null() && !wbuf_pos {
                            let mut ds = Bm25aDocTextState::default();
                            bm25a_doctext_get_state(dt, &mut ds);
                            if ds.has_window && ds.wpos == ds.nwin {
                                sift_doctext_prime(dt, (&raw mut dc).cast());
                            }
                        }
                        if !sift_doc_next((&raw mut dc).cast()) {
                            break;
                        }
                        if let Err(ist) = check_interrupts(&mut eb) {
                            check_st(ist, &eb);
                        }
                        let mut terms = dc.terms;
                        let mut nt = dc.nterms as c_int;
                        let mut dl = u32::from(dc.dl);
                        let mut len = 0 as c_int;
                        let tid = CItemPointerData::new((dc.key >> 16) as u32, (dc.key & 0xFFFF) as u16);
                        if wbuf_pos {
                            if !dt.is_null() && !sift_doctext_exists(dt, (&raw const tid).cast()) {
                                continue;
                            }
                        } else if !dt.is_null()
                            && !sift_doctext_terms(
                                dt,
                                (&raw const tid).cast(),
                                (&raw mut terms).cast(),
                                &mut nt,
                                &mut dl,
                                &mut len,
                            )
                        {
                            continue;
                        }
                        if !pfx_an.is_null() {
                            nt = sift_analyzer_expand_prefixes(pfx_an, terms, nt, &mut terms);
                        }
                        inv_add_one(&mut h, if wbuf_pos { ptr::null_mut() } else { dt }, &tid, terms, nt, dl, len);
                        if !pfx_an.is_null() {
                            sift_analyzer_reset(pfx_an);
                        }
                    }
                    sift_doctext_close(dt);
                    let mut neu = MaybeUninit::<SiftSegEntry>::zeroed().assume_init();
                    let any = h.n > 0 || !sift_inv_empty(h.inv);
                    if any {
                        if h.n == 0 {
                            sift_inv_write(h.inv, wt, sift_store_new_gen(idx), (&raw mut rf).cast(), &mut neu);
                        } else {
                            if !sift_inv_empty(h.inv) {
                                let sp = sift_inv_spill(h.inv);
                                runlist_add(&mut h, sp);
                            }
                            sift_runs_write(h.run, h.n, wt, sift_store_new_gen(idx), &rf, &mut neu);
                        }
                    }
                    mem_assert_within_opt(tracker);
                    tuplesort_end(sort);
                    sift_wt_finish(wt);
                    let old_gen = sealed.seg_gen;
                    sift_maint_replace(
                        idx,
                        wt,
                        &old_gen,
                        1,
                        if any { (&raw const neu).cast() } else { ptr::null() },
                        pages.cast(),
                        c.i[1] as c_int,
                        c"promoted a sealed segment of".as_ptr(),
                        c.i[2],
                        sealed.ndocs as i64,
                    );
                }
                8 => c.b[0] = sift_doctext_writers_busy(c.p[0]),
                _ => {}
            }
        })),
        (15, 2) => Some(exec_dir_exhausted_err(c)),
        (15, 6) => Some(crate::guard::host_try(|eb| unsafe {
            bm25a_ereport_try(
                3,
                c"insufficient capacity for the minimum BM25 merge inputs".as_ptr(),
                ptr::null(),
                c"Increase maintenance_work_mem or reduce max_parallel_maintenance_workers."
                    .as_ptr(),
                eb,
            )
        })),
        (15, 0 | 4 | 8 | 9 | 12) => Some(pg_try(|| unsafe {
            match sub {
                0 => {
                    let q = &mut *c.p[0].cast::<SiftMergeQueue>();
                    if !q.order.is_null() {
                        pfree(q.order.cast());
                    }
                    ptr::write_bytes(q, 0, 1);
                }
                4 => {
                    let pol = SiftMergePolicy {
                        tier_base: c.u[0],
                        fanin: c.i[1] as c_int,
                        mostly_dead: None,
                        dead_pct: c.i[2] as c_int,
                        max_merge_bytes: c.u[1],
                        subtier_ratio: c.b[2],
                        queue: c.p[2].cast(),
                    };
                    c.i[3] = i64::from(if c.b[1] {
                        sift_merge_pick_dead(c.p[0], &pol, c.p[1], c.p[3].cast())
                    } else {
                        sift_merge_pick(c.p[0], &pol, c.p[1], c.b[0], c.p[3].cast())
                    });
                }
                8 => {
                    let n = c.i[1] as c_int;
                    let inp = c.p[2].cast::<SiftSegEntry>();
                    let half = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2;
                    let mut h = HealCtx {
                        dt: c.p[3],
                        inv: inv_create_for(c.p[0], half, c.p[4], true),
                        run: palloc0((n.max(1) as usize) * size_of::<*mut CSiftRun>()).cast(),
                        n: 0,
                        max: n.max(1),
                    };
                    for i in 0..(n.max(0) as usize) {
                        let en = inp.add(i);
                        let seg = sift_seg_open_once(c.p[0], en, c.p[4]);
                        if ((*en).flags & SIFT_SEG_POSITIONS) == 0 {
                            let mut sink = MaybeUninit::<CSiftSegSink>::zeroed().assume_init();
                            sink.docs = Some(heal_docs_cb);
                            sift_seg_stream(seg, half, &sink, (&raw mut h).cast());
                            if !sift_inv_empty(h.inv) {
                                let sp = sift_inv_spill(h.inv);
                                runlist_add(&mut h, sp);
                            }
                        } else {
                            let run = sift_run_from_segment(seg, c.p[5].cast(), c.p[4]);
                            if !run.is_null() {
                                runlist_add(&mut h, run);
                            }
                        }
                        sift_seg_close(seg);
                    }
                    sift_doctext_close(h.dt);
                    c.b[0] = h.n > 0;
                    if c.b[0] {
                        sift_runs_write(
                            h.run,
                            h.n,
                            c.p[1],
                            sift_store_new_gen(c.p[0]),
                            c.p[5].cast(),
                            c.p[6].cast(),
                        );
                    }
                }
                9 => {
                    let mi = &*c.p[3].cast::<CSiftMaintInputs>();
                    mem_assert_within_opt(c.p[2]);
                    sift_wt_finish(c.p[1]);
                    let mut msg = [0u8; 48];
                    let n = c.i[1];
                    let s = fmt_merged(&mut msg, n);
                    sift_maint_replace(
                        c.p[0],
                        c.p[1],
                        mi.gens,
                        n as c_int,
                        c.p[4].cast(),
                        mi.release,
                        mi.nrelease,
                        s,
                        c.i[2],
                        c.u[0] as i64,
                    );
                }
                12 => {
                    let q = c.p[0].cast::<SiftMergeQueue>();
                    if !q.is_null() && !(*q).order.is_null() {
                        sift_merge_exclude(q, c.i[1] as c_int);
                    } else {
                        let mut nsegs = 0;
                        let segs = r3_host_dir_segs(c.p[1], &mut nsegs).cast_mut();
                        for j in 0..(nsegs.max(0) as usize) {
                            if (*segs.add(j)).seg_gen == c.u[0] {
                                (*segs.add(j)).kind = SIFT_SEG_WBUF_SEALED;
                            }
                        }
                    }
                }
                _ => {}
            }
        })),
        (16, 1 | 5 | 6) => Some(pg_try(|| unsafe {
            if sub == 1 {
                c.u[0] = u64::from(sift_dir_version(c.p[0]));
            } else if sub == 5 {
                let _ = sift_recycle(c.p[0]);
            } else {
                let name = if c.b[0] {
                    c"sift merge selection".as_ptr()
                } else {
                    c"sift merge step".as_ptr()
                };
                c.p[0] = sift_mem_allocset_create(r3_host_mcxt_current(), name);
                c.p[1] = palloc0(size_of::<SiftMergeQueue>());
            }
        })),
        _ => None,
    }
}

#[inline]
fn fmt_merged(buf: &mut [u8; 48], n: i64) -> *const c_char {
    use core::fmt::Write;
    struct Buf<'a>(&'a mut [u8], usize);
    impl Write for Buf<'_> {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let b = s.as_bytes();
            let take = b.len().min(self.0.len().saturating_sub(self.1 + 1));
            self.0[self.1..self.1 + take].copy_from_slice(&b[..take]);
            self.1 += take;
            Ok(())
        }
    }
    let mut w = Buf(buf, 0);
    let _ = write!(w, "merged {n} segments of");
    let len = w.1;
    buf[len] = 0;
    buf.as_ptr().cast()
}

fn exec_dir_exhausted_err(c: &mut Bm25PgCall) -> Result<(), SiftError> {
    let idx = c.p[0];
    let rname = unsafe { crate::r3_bm25_ffi::pg_a::host_a::bm25a_rel_name(idx) };
    let name_s = if rname.is_null() {
        "sift"
    } else {
        unsafe { core::ffi::CStr::from_ptr(rname) }
            .to_str()
            .unwrap_or("sift")
    };
    let msg = std::ffi::CString::new(format!(
        "sift index \"{name_s}\" directory exhausted: {} of {} segments are irreducible under the merge size cap ({} bytes)",
        c.i[1], c.i[2], c.u[0]
    ))
    .unwrap_or_default();
    crate::guard::host_try(|eb| unsafe {
        bm25a_ereport_try(
            3,
            msg.as_ptr(),
            c"No pair of remaining segments fits within the merge size cap, so directory entries cannot be freed.".as_ptr(),
            c"Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.".as_ptr(),
            eb,
        )
    })
}

pub(crate) fn _keep_alloc() {
    let _ = r3_host_alloc as usize;
}
