use crate::SiftSegEntry;
use crate::analyze::sift_analyzer_reset;
use crate::analyze_api::{sift_analyzer_create, sift_analyzer_expand_prefixes};
use crate::bm25::{
    maint_unlock_mode, sift_dir_free, sift_dir_read, sift_dir_version, sift_index_known_out,
    sift_log_maint, sift_maint_register_worker, sift_maint_replace, sift_maint_request_worker,
    sift_maint_worker_stay, sift_mem_allocset_create, sift_mem_budget_bytes, sift_mem_maint_kb,
    sift_mem_par_budget, sift_par_end, sift_par_stop, sift_par_wait, sift_quarantine_stopped,
    sift_recycle, sift_store_meta_has_flag, sift_store_new_gen, sift_subxact_rethrow,
    sift_worker_ok, sift_wt_finish,
};
use crate::caches_api::{sift_merge_pick, sift_merge_pick_dead};
use crate::consts::MAX_RANGES;
use crate::dispatch::eval::eval_dir_k1_b;
use crate::dispatch::live::{pg_analyzer_cfg_from_index, pg_dir_segs};
use crate::fielddl_api::sift_seg_index_nfields;
use crate::host::{check_interrupts, pg_mcxt_current, pg_mcxt_switch, pg_mem_sample, pg_repalloc};
use crate::index_access::build::io::fmt_cstr_buf;
use crate::index_access::build::ranges::{
    ranges_close_impl, ranges_publish_impl, ranges_stitch_impl,
};
use crate::index_access::doc::{
    sift_doc_next, sift_doctext_close, sift_doctext_exists, sift_doctext_open, sift_doctext_prime,
    sift_doctext_terms, sift_doctext_writers_busy,
};
use crate::index_access::host::build::BuildStorage;
use crate::index_access::host::doc::{CDocCursor, bm25a_doctext_get_state};
use crate::index_access::host::system::{Bm25aDocTextState, bm25a_ereport_try};
use crate::index_access::ranges_exec::{build_storage, check_st};
use crate::inv_api::{
    CSiftInvBuf, sift_inv_add, sift_inv_create, sift_inv_empty, sift_inv_f21, sift_inv_fields,
    sift_inv_fits, sift_inv_full, sift_inv_small_doc, sift_inv_spill, sift_inv_write,
};
use crate::merge::{SiftMergePolicy, SiftMergeQueue, sift_merge_exclude};
use crate::planner_maintenance::exports::{bm25_merge_step_cb, bm25_promote_step_cb};
use crate::planner_maintenance::host;
use crate::planner_maintenance::pg_syms::{
    BYTEA_LESS_OP, BYTEAOID, CommitTransactionCommand, FreeErrorData, MemoryContextDelete,
    PopActiveSnapshot, ROW_EXCLUSIVE_LOCK, SIFT_SEG_WBUF_SEALED, TUPLESORT_RANDOMACCESS,
    index_close, palloc0, pfree, pg_try, sift_vacuum_delay_point, tuplesort_begin_datum,
    tuplesort_end, tuplesort_performsort,
};
use crate::runs::entry::sift_runs_write;
use crate::runs::segs_api::{sift_run_from_segment, sift_segs_cuts, sift_segs_write_docs};
use crate::runs::{CSiftRun, CSiftTermCut};
use crate::seg_abi::{
    CItemPointerData, CSiftScoreRef, CSiftSegSink, CSiftSegment, SIFT_SEG_POSITIONS,
};
use crate::seg_api::sift_seg_open_once;
use crate::seg_live_api::sift_seg_stream;
use crate::segment::sift_seg_close;
use crate::writer::sift_segw_score_ref;
use crate::{SiftAnalyzerConfig, SiftTermFreq};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, HostMemTracker, HostRel, HostWriteTarget, PgErrorData, SiftErrBuf};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_META_BM25_64BIT};
use sift_pg_base::abi::engine::{CSiftDirSnapshot, CSiftMaintInputs};
#[inline]
unsafe fn mem_assert_within_opt(t: *mut HostMemTracker) {
    #[cfg(feature = "testing")]
    unsafe {
        crate::bm25::sift_mem_assert_within(t)
    };
    #[cfg(not(feature = "testing"))]
    let _ = t;
}
struct HealCtx {
    dt: *mut c_void,
    inv: *mut CSiftInvBuf,
    run: *mut *mut CSiftRun,
    n: c_int,
    max: c_int,
}
pub(super) unsafe fn merge_budget_for_cb(n: c_int) -> usize {
    sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, n, 1)
}
unsafe fn runlist_add(h: &mut HealCtx, r: *mut CSiftRun) {
    unsafe {
        if h.n == h.max {
            h.max *= 2;
            let mut eb = SiftErrBuf::default();
            let mut ptr_io = h.run.cast();
            check_st(
                pg_repalloc(
                    ptr_io,
                    (h.max as usize) * size_of::<*mut CSiftRun>(),
                    false,
                    (&raw mut ptr_io).cast(),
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
    unsafe {
        if !dt.is_null()
            && (len as usize) >= sift_inv_small_doc(&*h.inv)
            && !sift_inv_empty(h.inv)
            && !sift_inv_fits(h.inv, n, len.max(0) as usize)
        {
            let sp = sift_inv_spill(h.inv);
            runlist_add(h, sp);
        }
        sift_inv_add(h.inv, tid, t, n, dl);
        if !dt.is_null() {
            let analyzer = host::analyzer(dt);
            if !analyzer.is_null() {
                sift_analyzer_reset(analyzer.cast());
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
    unsafe {
        let h = &mut *arg.cast::<HealCtx>();
        let mut eb = SiftErrBuf::default();
        for i in 0..(n.max(0) as usize) {
            if let Err(ist) = check_interrupts(&mut eb) {
                check_st(ist, &eb);
            }
            let k = *keys.add(i);
            let tid = CItemPointerData::new((k >> 16) as u32, (k & 0xFFFF) as u16);
            let mut terms = ptr::null_mut();
            let (mut nt, mut len) = (0i32, 0i32);
            let mut doclen = 0u32;
            if sift_doctext_terms(
                h.dt,
                (&raw const tid).cast(),
                (&raw mut terms),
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
    index: *mut HostRel,
    budget: usize,
    cx: *mut HostMemCtx,
    positions: bool,
) -> *mut CSiftInvBuf {
    unsafe {
        let inv = sift_inv_create(budget, cx, positions);
        sift_inv_f21(inv, sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT));
        let mut cfg = SiftAnalyzerConfig::default();
        let mut eb = SiftErrBuf::default();
        check_st(pg_analyzer_cfg_from_index(index, &mut cfg, &mut eb), &eb);
        if cfg.nfields > 0 {
            sift_inv_fields(inv, c_int::from(cfg.nfields));
        }
        inv
    }
}
#[inline]
fn fmt_merged(buf: &mut [u8; 48], n: i64) -> *const c_char {
    fmt_cstr_buf(buf, format_args!("merged {n} segments of"))
}
pg_function!(safe delay() -> () => sift_vacuum_delay_point());
pub(super) struct ReadDir {
    pub k1: f64,
    pub b: f64,
    pub snap: *mut CSiftDirSnapshot,
}
pub(super) fn read_dir(index: *mut HostRel) -> Result<ReadDir, SiftError> {
    pg_try(|| unsafe {
        let snap = sift_dir_read(index);
        let (mut k1, mut b) = (0.0f32, 0.0f32);
        eval_dir_k1_b(snap.cast(), &mut k1, &mut b);
        ReadDir {
            snap,
            k1: f64::from(k1),
            b: f64::from(b),
        }
    })
}
pg_function!(free_dir(snap: *mut CSiftDirSnapshot) -> () => sift_dir_free(snap));
pub(super) fn register_worker(index: *mut HostRel, kind: i64) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        if !sift_index_known_out(index) {
            let _ = sift_maint_register_worker(index, kind as u32);
        }
    })
}
pg_function!(unlock_index(index: *mut HostRel) -> () => maint_unlock_mode(index, ROW_EXCLUSIVE_LOCK));
pub(super) fn worker_ok(
    index: *mut HostRel,
    job: i64,
    start: i64,
    kind: i64,
    request: bool,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        sift_worker_ok(index, job as c_int, start);
        if request {
            let _ = sift_maint_request_worker(index, kind as u32);
        }
    })
}
pg_function!(log_step(index: *mut HostRel, start: i64) -> () =>
    sift_log_maint(index, c"maintenance worker finished".as_ptr(), start, -1, -1));
pub(super) fn finish_step(
    index: *mut HostRel,
    tracker: *mut HostMemTracker,
    previous: *mut c_void,
    context: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        if !index.is_null() {
            index_close(index, ROW_EXCLUSIVE_LOCK);
        }
        mem_assert_within_opt(tracker);
        let _ = pg_mcxt_switch(previous.cast());
        MemoryContextDelete(context.cast());
        CommitTransactionCommand();
    })
}
pub(super) fn commit_step(index: *mut HostRel) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        if !index.is_null() {
            index_close(index, ROW_EXCLUSIVE_LOCK);
        }
        CommitTransactionCommand();
    })
}
pub(super) fn worker_stay(oid: u64, start: i64, promote: bool) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        sift_maint_worker_stay(
            oid as u32,
            start,
            if promote {
                (bm25_promote_step_cb as *const u8).cast()
            } else {
                (bm25_merge_step_cb as *const u8).cast()
            },
        )
    })
}
pg_function!(free_error(error: *mut PgErrorData) -> () => FreeErrorData(error));
pub(super) fn damage(index: *mut HostRel, error: *mut PgErrorData) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        sift_quarantine_stopped(index, 1 /* SIFT_SKIP_VACUUM */);
        FreeErrorData(error);
    })
}
pg_function!(rethrow(error: *mut PgErrorData) -> () => sift_subxact_rethrow(error));
#[derive(Default)]
pub(super) struct SegmentCuts {
    pub fields: bool,
    pub count: i64,
    pub cuts: *mut c_void,
}
pub(super) fn segment_cuts(
    index: *mut HostRel,
    segments: *mut c_void,
    bytes: u64,
    count: i64,
    ranges: i64,
) -> Result<SegmentCuts, SiftError> {
    let mut result: SegmentCuts = Default::default();
    pg_try(|| unsafe {
        let old = pg_mcxt_switch(index.cast());
        let segs = segments.cast::<*mut CSiftSegment>();
        let cuts = palloc0((MAX_RANGES - 1) * size_of::<CSiftTermCut>()).cast::<CSiftTermCut>();
        result.count = i64::from(sift_segs_cuts(
            segs,
            count as c_int,
            bytes,
            ranges as c_int,
            cuts,
        ));
        let _ = pg_mcxt_switch(old);
        result.cuts = cuts.cast();
        result.fields = sift_seg_index_nfields(*segs) > 0;
    })?;
    Ok(result)
}
pub(super) struct RunRangesArgs {
    pub(super) index: *mut HostRel,
    pub(super) writer: *mut HostWriteTarget,
    pub(super) shared: *mut c_void,
    pub(super) segments: *mut c_void,
    pub(super) score: *mut CSiftScoreRef,
    pub(super) output: *mut HostMemCtx,
    pub(super) context: *mut sift_abi::HostMemCtx,
    pub(super) generation: u64,
    pub(super) count: i64,
    pub(super) workers: i64,
    pub(super) cuts: i64,
    pub(super) avgdl: f64,
    pub(super) fields: bool,
}
pub(super) fn run_ranges(
    RunRangesArgs {
        index,
        writer,
        shared,
        segments,
        score,
        output,
        context,
        generation,
        count,
        workers,
        cuts,
        avgdl,
        fields,
    }: RunRangesArgs,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let segs = segments.cast::<*mut CSiftSegment>();
        let BuildStorage { ref_p, budget, .. } = build_storage(shared);
        if !fields {
            let mut rf = *score;
            rf.avgdl = avgdl as f32;
            *ref_p.cast::<CSiftScoreRef>() = rf;
            ranges_publish_impl(shared, workers as c_int, cuts as c_int, false);
        }
        let sw = sift_segs_write_docs(
            segs,
            count as c_int,
            budget,
            writer,
            generation,
            score.cast(),
            output,
        );
        if fields {
            *ref_p.cast::<CSiftScoreRef>() = sift_segw_score_ref(&*sw);
            ranges_publish_impl(shared, workers as c_int, cuts as c_int, false);
        }
        for i in 0..(count.max(0) as usize) {
            sift_seg_close(*segs.add(i));
        }
        if let Err(e) = ranges_stitch_impl(shared, index, sw.cast(), context.cast()) {
            let st = e.status();
            let msg = e.to_string();
            let mut eb = SiftErrBuf::default();
            crate::host::set_err(&mut eb, st, &msg);
            drop(msg);
            drop(e);
            check_st(st, &eb);
        }
        pg_mem_sample();
    })
}
pub(super) fn finish_ranges(
    leader: *mut sift_abi::HostParallelLeader,
    shared: *mut c_void,
    context: *mut HostMemCtx,
    failed: bool,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        if failed {
            sift_par_stop(leader);
            ranges_close_impl(shared);
        } else {
            ranges_close_impl(shared);
            sift_par_wait(leader);
        }
        sift_par_end(leader);
        PopActiveSnapshot();
        MemoryContextDelete(context);
    })
}
pg_function!(begin_sort() -> *mut sift_abi::handles::Tuplesortstate =>
    tuplesort_begin_datum(BYTEAOID, BYTEA_LESS_OP, 0, false, sift_mem_maint_kb() / 2, ptr::null_mut(), TUPLESORT_RANDOMACCESS));
pg_function!(perform_sort(sort: *mut sift_abi::handles::Tuplesortstate) -> () => tuplesort_performsort(sort));
pg_function!(open_docs(index: *mut HostRel, positions: bool, heap: bool) -> *mut c_void =>
    sift_doctext_open(index, positions, heap));
pub(super) struct FinishPromotionArgs {
    pub(super) index: *mut HostRel,
    pub(super) writer: *mut HostWriteTarget,
    pub(super) sort: *mut sift_abi::handles::Tuplesortstate,
    pub(super) docs: *mut c_void,
    pub(super) tracker: *mut HostMemTracker,
    pub(super) pages: *mut c_void,
    pub(super) sealed: *mut SiftSegEntry,
    pub(super) count: i64,
    pub(super) start: i64,
    pub(super) positions: bool,
}
pub(super) fn finish_promotion(
    FinishPromotionArgs {
        index,
        writer,
        sort,
        docs,
        tracker,
        pages,
        sealed,
        count,
        start,
        positions,
    }: FinishPromotionArgs,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let sealed = &*sealed.cast::<SiftSegEntry>();
        mem_assert_within_opt(tracker);
        let mut eb = SiftErrBuf::default();
        let info = host::sort_stats(index, sort);
        let mut rf = CSiftScoreRef {
            k1: info.k1 as f32,
            b: info.b as f32,
            avgdl: 0.0,
            avgdl_ref: [0.0; sift_bm25::SIFT_MAX_FIELDS],
        };
        let mut bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        bud = if info.quick {
            bud - (bud - bud / 4).min((info.space as usize) * 1024)
        } else {
            bud / 2
        };
        let mut h = HealCtx {
            dt: docs,
            inv: inv_create_for(index, bud, pg_mcxt_current(), !docs.is_null() || positions),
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
        if positions || docs.is_null() {
            let mut cfg = SiftAnalyzerConfig::default();
            check_st(pg_analyzer_cfg_from_index(index, &mut cfg, &mut eb), &eb);
            if cfg.prefix_len > 0 {
                pfx_an = sift_analyzer_create(&cfg, pg_mcxt_current());
            }
        }
        loop {
            if !docs.is_null() && !positions {
                let mut ds = Bm25aDocTextState::default();
                bm25a_doctext_get_state(docs, &mut ds);
                if ds.has_window && ds.wpos == ds.nwin {
                    sift_doctext_prime(docs, (&raw mut dc).cast());
                }
            }
            if !sift_doc_next((&raw mut dc).cast()) {
                break;
            }
            if let Err(ist) = check_interrupts(&mut eb) {
                check_st(ist, &eb);
            }
            let (mut terms, mut nt, mut dl) = (dc.terms, dc.nterms as c_int, u32::from(dc.dl));
            let mut len: c_int = 0;
            let tid = CItemPointerData::new((dc.key >> 16) as u32, (dc.key & 0xFFFF) as u16);
            if positions {
                if !docs.is_null() && !sift_doctext_exists(docs, (&raw const tid).cast()) {
                    continue;
                }
            } else if !docs.is_null()
                && !sift_doctext_terms(
                    docs,
                    (&raw const tid).cast(),
                    (&raw mut terms),
                    &mut nt,
                    &mut dl,
                    &mut len,
                )
            {
                continue;
            }
            if !pfx_an.is_null() {
                nt = sift_analyzer_expand_prefixes(&mut *pfx_an, terms, nt, &mut terms);
            }
            inv_add_one(
                &mut h,
                if positions { ptr::null_mut() } else { docs },
                &tid,
                terms,
                nt,
                dl,
                len,
            );
            if !pfx_an.is_null() {
                sift_analyzer_reset(pfx_an);
            }
        }
        sift_doctext_close(docs);
        let mut neu = SiftSegEntry::default();
        let any = h.n > 0 || !sift_inv_empty(h.inv);
        if any {
            if h.n == 0 {
                sift_inv_write(
                    h.inv,
                    writer,
                    sift_store_new_gen(index),
                    (&raw mut rf),
                    &mut neu,
                );
            } else {
                if !sift_inv_empty(h.inv) {
                    let sp = sift_inv_spill(h.inv);
                    runlist_add(&mut h, sp);
                }
                sift_runs_write(h.run, h.n, writer, sift_store_new_gen(index), &rf, &mut neu);
            }
        }
        mem_assert_within_opt(tracker);
        tuplesort_end(sort);
        sift_wt_finish(writer);
        let old_gen = sealed.seg_gen;
        sift_maint_replace(
            index,
            writer,
            &old_gen,
            1,
            if any {
                (&raw const neu).cast()
            } else {
                ptr::null()
            },
            pages.cast(),
            count as c_int,
            c"promoted a sealed segment of".as_ptr(),
            start,
            sealed.ndocs as i64,
        );
    })
}
pg_function!(safe writers_busy(index: *mut HostRel) -> bool => sift_doctext_writers_busy(index));
pub(super) fn exhausted(
    index: *mut HostRel,
    bytes: u64,
    count: i64,
    total: i64,
) -> Result<(), SiftError> {
    let rname = unsafe { crate::index_access::host::system::bm25a_rel_name(index) };
    let name_s = if rname.is_null() {
        "sift"
    } else {
        unsafe { core::ffi::CStr::from_ptr(rname) }
            .to_str()
            .unwrap_or("sift")
    };
    let msg = std::ffi::CString::new(format!(
        "sift index \"{name_s}\" directory exhausted: {} of {} segments are irreducible under the merge size cap ({} bytes)",
        count, total, bytes
    ))
    .unwrap_or_default();
    unsafe {
        host_status!(bm25a_ereport_try, 3, msg.as_ptr(), c"No pair of remaining segments fits within the merge size cap, so directory entries cannot be freed.".as_ptr(), c"Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.".as_ptr())
    }
}
pub(super) fn no_merge() -> Result<(), SiftError> {
    unsafe {
        host_status!(
            bm25a_ereport_try,
            3,
            c"insufficient capacity for the minimum BM25 merge inputs".as_ptr(),
            ptr::null(),
            c"Increase maintenance_work_mem or reduce max_parallel_maintenance_workers.".as_ptr()
        )
    }
}
pub(super) fn reset_queue(queue: *mut SiftMergeQueue) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let q = &mut *queue;
        if !q.order.is_null() {
            pfree(q.order.cast());
        }
        ptr::write_bytes(q, 0, 1);
    })
}
pub(super) struct PickMergeArgs {
    pub(super) index: *mut HostRel,
    pub(super) snap: *const CSiftDirSnapshot,
    pub(super) queue: *mut c_void,
    pub(super) output: *mut c_void,
    pub(super) base: u64,
    pub(super) max_bytes: u64,
    pub(super) fanin: i64,
    pub(super) dead_pct: i64,
    pub(super) force: bool,
    pub(super) dead: bool,
    pub(super) ratio: bool,
}
pub(super) fn pick_merge(
    PickMergeArgs {
        index,
        snap,
        queue,
        output,
        base,
        max_bytes,
        fanin,
        dead_pct,
        force,
        dead,
        ratio,
    }: PickMergeArgs,
) -> Result<i64, SiftError> {
    pg_try(|| unsafe {
        let pol = SiftMergePolicy {
            tier_base: base,
            fanin: fanin as c_int,
            mostly_dead: None,
            dead_pct: dead_pct as c_int,
            max_merge_bytes: max_bytes,
            subtier_ratio: ratio,
            queue: queue.cast(),
        };
        i64::from(if dead {
            sift_merge_pick_dead(index, &pol, snap, output.cast())
        } else {
            sift_merge_pick(index, &pol, snap, force, output.cast())
        })
    })
}
pub(super) struct HealArgs {
    pub(super) index: *mut HostRel,
    pub(super) writer: *mut HostWriteTarget,
    pub(super) entries: *mut SiftSegEntry,
    pub(super) docs: *mut c_void,
    pub(super) score: *mut HostMemCtx,
    pub(super) output: *mut c_void,
    pub(super) context: *mut sift_abi::HostMemCtx,
    pub(super) count: i64,
}
pub(super) fn heal(
    HealArgs {
        index,
        writer,
        entries,
        docs,
        score,
        output,
        context,
        count,
    }: HealArgs,
) -> Result<bool, SiftError> {
    let mut output_value: bool = Default::default();
    pg_try(|| unsafe {
        let n = count as c_int;
        let inp = entries;
        let half = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2;
        let mut h = HealCtx {
            dt: docs,
            inv: inv_create_for(index, half, score, true),
            run: palloc0((n.max(1) as usize) * size_of::<*mut CSiftRun>()).cast(),
            n: 0,
            max: n.max(1),
        };
        for i in 0..(n.max(0) as usize) {
            let en = inp.add(i);
            let seg = sift_seg_open_once(index, en, score);
            if ((*en).flags & SIFT_SEG_POSITIONS) == 0 {
                let mut sink = MaybeUninit::<CSiftSegSink>::zeroed().assume_init();
                sink.docs = Some(heal_docs_cb);
                sift_seg_stream(seg, half, &sink, (&raw mut h).cast());
                if !sift_inv_empty(h.inv) {
                    let sp = sift_inv_spill(h.inv);
                    runlist_add(&mut h, sp);
                }
            } else {
                let run = sift_run_from_segment(seg, output.cast(), score);
                if !run.is_null() {
                    runlist_add(&mut h, run);
                }
            }
            sift_seg_close(seg);
        }
        sift_doctext_close(h.dt);
        output_value = h.n > 0;
        if output_value {
            sift_runs_write(
                h.run,
                h.n,
                writer,
                sift_store_new_gen(index),
                output.cast(),
                context.cast(),
            );
        }
    })?;
    Ok(output_value)
}
pub(super) struct FinishMergeArgs {
    pub(super) index: *mut HostRel,
    pub(super) writer: *mut HostWriteTarget,
    pub(super) tracker: *mut HostMemTracker,
    pub(super) inputs: *mut CSiftMaintInputs,
    pub(super) output: *mut c_void,
    pub(super) bytes: u64,
    pub(super) count: i64,
    pub(super) start: i64,
}
pub(super) fn finish_merge(
    FinishMergeArgs {
        index,
        writer,
        tracker,
        inputs,
        output,
        bytes,
        count,
        start,
    }: FinishMergeArgs,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let mi = &*inputs;
        mem_assert_within_opt(tracker);
        sift_wt_finish(writer);
        let mut msg = [0u8; 48];
        let s = fmt_merged(&mut msg, count);
        sift_maint_replace(
            index,
            writer,
            mi.gens,
            count as c_int,
            output.cast(),
            mi.release,
            mi.nrelease,
            s,
            start,
            bytes as i64,
        );
    })
}
pub(super) fn exclude(
    queue: *mut SiftMergeQueue,
    snap: *mut CSiftDirSnapshot,
    generation: u64,
    pos: i64,
) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let q = queue;
        if !q.is_null() && !(*q).order.is_null() {
            sift_merge_exclude(&mut *q, pos as c_int);
        } else {
            let mut nsegs = 0;
            let segs = pg_dir_segs(snap, &mut nsegs).cast_mut();
            for j in 0..(nsegs.max(0) as usize) {
                if (*segs.add(j)).seg_gen == generation {
                    (*segs.add(j)).kind = SIFT_SEG_WBUF_SEALED;
                }
            }
        }
    })
}
pg_function!(version(index: *mut HostRel) -> u64 => u64::from(sift_dir_version(index)));
pub(super) fn recycle(index: *mut HostRel) -> Result<(), SiftError> {
    pg_try(|| unsafe {
        let _ = sift_recycle(index);
    })
}
pub(super) struct Selection {
    pub context: *mut HostMemCtx,
    pub queue: *mut c_void,
}
pub(super) fn selection(separate: bool) -> Result<Selection, SiftError> {
    pg_try(|| unsafe {
        let name = if separate {
            c"sift merge selection".as_ptr()
        } else {
            c"sift merge step".as_ptr()
        };
        Selection {
            context: sift_mem_allocset_create(pg_mcxt_current(), name).cast(),
            queue: palloc0(size_of::<SiftMergeQueue>()),
        }
    })
}
