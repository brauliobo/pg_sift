use crate::SiftSegEntry;
use crate::SiftTermFreq;
use crate::analyze::RsAnalyzer;
use crate::bm25::{
    maint_unlock_mode, sift_dir_free, sift_dir_read, sift_dir_version, sift_index_known_out, sift_log_maint,
    sift_maint_register_worker, sift_maint_replace, sift_maint_request_worker, sift_maint_worker_stay,
    sift_mem_allocset_create, sift_mem_budget_bytes, sift_mem_par_budget, sift_par_end, sift_par_stop, sift_par_wait,
    sift_quarantine_stopped, sift_recycle, sift_store_meta_has_flag, sift_store_new_gen, sift_subxact_rethrow,
    sift_worker_ok, sift_wt_finish,
};
use crate::caches_api::{sift_merge_pick, sift_merge_pick_dead};
use crate::consts::MAX_RANGES;
use crate::dispatch::eval::eval_dir_k1_b;
use crate::dispatch::live::index_analyzer_config;
use crate::dispatch::live::pg_dir_segs;
use crate::fielddl_api::sift_seg_index_nfields;
use crate::host::{check_interrupts_err, pg_mcxt_current, pg_mem_sample, unwrap_or_raise};
use crate::index_access::build::io::fmt_cstr_buf;
use crate::index_access::build::ranges::{ranges_close_impl, ranges_publish_impl, ranges_stitch_impl};
use crate::index_access::host::build::BuildStorage;
use crate::index_access::host::system::bm25a_ereport_try;
use crate::index_access::ranges_exec::build_storage;
use crate::index_access::row_texts::RowTexts;
use crate::index_access::sorted_docs::SortedDocs;
use crate::inv_api::inv_add;
use crate::inv_api::{
    CSiftInvBuf, sift_inv_create, sift_inv_empty, sift_inv_f21, sift_inv_fields, sift_inv_fits, sift_inv_full,
    sift_inv_small_doc, sift_inv_spill, sift_inv_write,
};
use crate::inv_driver::RowAttributes;
use crate::merge::{SiftMergePolicy, SiftMergeQueue, sift_merge_exclude};
use crate::planner_maintenance::exports::{bm25_merge_step_cb, bm25_promote_step_cb};
use crate::planner_maintenance::host;
use crate::planner_maintenance::pg_syms::{
    FreeErrorData, MemoryContextDelete, ROW_EXCLUSIVE_LOCK, SIFT_SEG_WBUF_SEALED, index_close, palloc0, pfree, pg_try,
    sift_vacuum_delay_point,
};
use crate::runs::entry::sift_runs_write;
use crate::runs::segs_api::{sift_run_from_segment, sift_segs_cuts, sift_segs_write_docs};
use crate::runs::{CSiftRun, CSiftTermCut};
use crate::seg_abi::{CSiftScoreRef, CSiftSegSink, CSiftSegment, SIFT_SEG_POSITIONS};
use crate::seg_api::sift_seg_open_once;
use crate::seg_live_api::sift_seg_stream;
use crate::segment::sift_seg_close;
use crate::writer::sift_segw_score_ref;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostMemTracker, HostRel, HostWriteTarget, PgErrorData};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_META_BM25_64BIT};
use sift_pg_base::abi::engine::{CSiftDirSnapshot, CSiftMaintInputs};
use sift_pg_sys::pg::{CommitTransactionCommand, PopActiveSnapshot};
#[inline]
unsafe fn mem_assert_within_opt(t: *mut HostMemTracker) {
    #[cfg(feature = "testing")]
    unsafe {
        crate::bm25::sift_mem_assert_within(t)
    };
    #[cfg(not(feature = "testing"))]
    let _ = t;
}
/// Documents gathered in memory and the sorted runs that they went to when it was full.
struct Runs {
    inv: *mut CSiftInvBuf,
    runs: Vec<*mut CSiftRun>,
}
struct Healer<'h, 'a> {
    texts: &'h mut RowTexts<'a>,
    runs: &'h mut Runs,
}
pub(super) unsafe fn merge_budget_for_cb(n: c_int) -> usize {
    sift_mem_par_budget(SIFT_BUDGET_MAINT_MEM, n, 1)
}
impl Runs {
    const fn new() -> Self {
        Self { inv: ptr::null_mut(), runs: Vec::new() }
    }
    /// # Safety
    /// `inv` must be live. Can raise an error.
    unsafe fn spill(&mut self) {
        let run = unsafe { sift_inv_spill(self.inv) };
        self.runs.push(run);
    }
    /// Adds a document. A large one that was read from the table goes to a buffer that has room for it.
    ///
    /// # Safety
    /// As [`Self::spill`].
    unsafe fn add(&mut self, key: u64, terms: &mut [SiftTermFreq<'_>], dl: u32, text_len: Option<usize>) {
        unsafe {
            if let Some(length) = text_len
                && length >= sift_inv_small_doc(&*self.inv)
                && !sift_inv_empty(self.inv)
                && !sift_inv_fits(self.inv, terms.len() as c_int, length)
            {
                self.spill();
            }
            unwrap_or_raise(inv_add(self.inv, key, terms, dl, RowAttributes::default(), false));
        }
    }
    /// # Safety
    /// As [`Self::spill`].
    unsafe fn spill_when_full(&mut self) {
        unsafe {
            if sift_inv_full(self.inv) {
                self.spill();
            }
        }
    }
}
unsafe extern "C" fn heal_docs_cb(arg: *mut c_void, keys: *const u64, _dl: *const u16, _fdl: *const u16, n: c_int) {
    // SAFETY: `heal` passes its healer, and the stream `n` keys.
    unsafe {
        let Healer { texts, runs } = &mut *arg.cast::<Healer<'_, '_>>();
        for &key in crate::guard::opt_slice(keys, n.max(0) as usize) {
            unwrap_or_raise(check_interrupts_err());
            let Some(row) = unwrap_or_raise(texts.terms(key)) else { continue };
            runs.add(key, row.terms, row.dl, Some(row.text_len));
            texts.reset_analyzer();
            runs.spill_when_full();
        }
    }
}
unsafe fn inv_create_for(index: *mut HostRel, budget: usize, cx: *mut HostMemCtx, positions: bool) -> *mut CSiftInvBuf {
    unsafe {
        let inv = sift_inv_create(budget, cx, positions);
        sift_inv_f21(inv, sift_store_meta_has_flag(index, SIFT_META_BM25_64BIT));
        let cfg = unwrap_or_raise(index_analyzer_config(index));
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
        ReadDir { snap, k1: f64::from(k1), b: f64::from(b) }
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
pub(super) fn worker_ok(index: *mut HostRel, job: i64, start: i64, kind: i64, request: bool) -> Result<(), SiftError> {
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
    guard: crate::dispatch::PgMcxtGuard,
    context: *mut sift_abi::HostMemCtx,
) -> Result<(), SiftError> {
    let mut guard = Some(guard);
    pg_try(|| unsafe {
        if !index.is_null() {
            index_close(index, ROW_EXCLUSIVE_LOCK);
        }
        mem_assert_within_opt(tracker);
        guard = None;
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
            if promote { (bm25_promote_step_cb as *const u8).cast() } else { (bm25_merge_step_cb as *const u8).cast() },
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
        let _old_mcxt = crate::dispatch::PgMcxtGuard::switch(index.cast());
        let segs = segments.cast::<*mut CSiftSegment>();
        let cuts = palloc0((MAX_RANGES - 1) * size_of::<CSiftTermCut>()).cast::<CSiftTermCut>();
        result.count = i64::from(sift_segs_cuts(segs, count as c_int, bytes, ranges as c_int, cuts));
        drop(_old_mcxt);
        result.cuts = cuts.cast();
        result.fields = sift_seg_index_nfields(*segs) > 0;
    })?;
    Ok(result)
}
#[allow(clippy::too_many_arguments)]
pub(super) fn run_ranges(
    index: *mut HostRel,
    writer: *mut HostWriteTarget,
    shared: *mut c_void,
    segments: *mut c_void,
    score: *mut CSiftScoreRef,
    output: *mut HostMemCtx,
    context: *mut sift_abi::HostMemCtx,
    generation: u64,
    count: i64,
    workers: i64,
    cuts: i64,
    avgdl: f64,
    fields: bool,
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
        let sw = sift_segs_write_docs(segs, count as c_int, budget, writer, generation, score.cast(), output);
        if fields {
            *ref_p.cast::<CSiftScoreRef>() = sift_segw_score_ref(&*sw);
            ranges_publish_impl(shared, workers as c_int, cuts as c_int, false);
        }
        for i in 0..(count.max(0) as usize) {
            sift_seg_close(*segs.add(i));
        }
        crate::host::unwrap_or_raise(ranges_stitch_impl(shared, index, sw.cast(), context.cast()));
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
#[allow(clippy::too_many_arguments)]
pub(super) fn finish_promotion(
    index: *mut HostRel,
    writer: *mut HostWriteTarget,
    mut docs: SortedDocs<'_>,
    mut texts: Option<RowTexts<'_>>,
    tracker: *mut HostMemTracker,
    pages: *mut c_void,
    sealed: *mut SiftSegEntry,
    count: i64,
    start: i64,
    positions: bool,
) -> Result<(), SiftError> {
    let mut runs = Runs::new();
    let mut prefixes = if positions || texts.is_none() {
        // SAFETY: the caller holds the index open.
        let config = unsafe { index_analyzer_config(index) }?;
        (config.prefix_len > 0).then(|| RsAnalyzer::open(config)).transpose()?
    } else {
        None
    };
    let score = pg_try(|| unsafe {
        mem_assert_within_opt(tracker);
        let (options, space) = (host::score_options(index), docs.space());
        let mut bud = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
        bud = if space.quick { bud - (bud - bud / 4).min(space.kb as usize * 1024) } else { bud / 2 };
        runs.inv = inv_create_for(index, bud, pg_mcxt_current(), texts.is_some() || positions);
        loop {
            if let Some(texts) = texts.as_mut().filter(|_| !positions) {
                unwrap_or_raise(texts.prime(&mut docs));
            }
            let Some(doc) = unwrap_or_raise(docs.next()) else { break };
            unwrap_or_raise(check_interrupts_err());
            let (key, mut terms, mut dl, mut text_len) = (doc.key, doc.terms, u32::from(doc.dl), None);
            if let Some(texts) = &mut texts {
                if positions {
                    if !unwrap_or_raise(texts.exists(key)) {
                        continue;
                    }
                } else {
                    let Some(row) = unwrap_or_raise(texts.terms(key)) else { continue };
                    (terms, dl, text_len) = (row.terms, row.dl, Some(row.text_len));
                }
            }
            if let Some(prefixes) = &mut prefixes {
                terms = unwrap_or_raise(prefixes.expand_prefixes(terms));
            }
            runs.add(key, terms, dl, text_len);
            if let Some(texts) = texts.as_mut().filter(|_| text_len.is_some()) {
                texts.reset_analyzer();
            }
            runs.spill_when_full();
            if let Some(prefixes) = &mut prefixes {
                prefixes.reset();
            }
        }
        CSiftScoreRef { k1: options.k1, b: options.b, avgdl: 0.0, avgdl_ref: [0.0; sift_bm25::SIFT_MAX_FIELDS] }
    })?;
    texts.map(RowTexts::close).transpose()?;
    let written = pg_try(|| unsafe {
        let mut neu = SiftSegEntry::default();
        let mut score = score;
        let empty = sift_inv_empty(runs.inv);
        let any = !runs.runs.is_empty() || !empty;
        if runs.runs.is_empty() && any {
            sift_inv_write(runs.inv, writer, sift_store_new_gen(index), &raw mut score, &mut neu);
        } else if any {
            if !empty {
                runs.spill();
            }
            let (list, count) = (runs.runs.as_mut_ptr(), runs.runs.len() as c_int);
            sift_runs_write(list, count, writer, sift_store_new_gen(index), &raw const score, &mut neu);
        }
        mem_assert_within_opt(tracker);
        any.then_some(neu)
    })?;
    drop(docs);
    pg_try(|| unsafe {
        let sealed = &*sealed;
        sift_wt_finish(writer);
        let old_gen = sealed.seg_gen;
        sift_maint_replace(
            index,
            writer,
            &old_gen,
            1,
            written.as_ref().map_or(ptr::null(), |entry| ptr::from_ref(entry).cast()),
            pages.cast(),
            count as c_int,
            c"promoted a sealed segment of".as_ptr(),
            start,
            sealed.ndocs as i64,
        );
    })
}
pub(super) fn exhausted(index: *mut HostRel, bytes: u64, count: i64, total: i64) -> Result<(), SiftError> {
    let rname = unsafe { crate::index_access::host::system::bm25a_rel_name(index) };
    let name_s =
        if rname.is_null() { "sift" } else { unsafe { core::ffi::CStr::from_ptr(rname) }.to_str().unwrap_or("sift") };
    let msg = std::ffi::CString::new(format!(
        "sift index \"{name_s}\" directory exhausted: {} of {} segments are irreducible under the merge size cap ({} bytes)",
        count, total, bytes
    ))
    .unwrap_or_default();
    unsafe {
        host_status!(
            bm25a_ereport_try,
            3,
            msg.as_ptr(),
            c"No pair of remaining segments fits within the merge size cap, so directory entries cannot be freed."
                .as_ptr(),
            c"Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.".as_ptr()
        )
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
        sift_pg_base::guard::opt_slice_mut((q as *mut SiftMergeQueue).cast::<u8>(), size_of::<SiftMergeQueue>())
            .fill(0);
    })
}
#[allow(clippy::too_many_arguments)]
pub(super) fn pick_merge(
    index: *mut HostRel,
    snap: *const CSiftDirSnapshot,
    queue: *mut c_void,
    output: *mut c_void,
    base: u64,
    max_bytes: u64,
    fanin: i64,
    dead_pct: i64,
    force: bool,
    dead: bool,
    ratio: bool,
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
#[allow(clippy::too_many_arguments)]
pub(super) fn heal(
    index: *mut HostRel,
    writer: *mut HostWriteTarget,
    entries: *mut SiftSegEntry,
    mut texts: RowTexts<'_>,
    score: *mut HostMemCtx,
    output: *mut c_void,
    context: *mut sift_abi::HostMemCtx,
    count: i64,
) -> Result<bool, SiftError> {
    let mut runs = Runs::new();
    let mut healer = Healer { texts: &mut texts, runs: &mut runs };
    pg_try(|| unsafe {
        let half = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 2;
        healer.runs.inv = inv_create_for(index, half, score, true);
        for i in 0..(count.max(0) as usize) {
            let en = entries.add(i);
            let seg = sift_seg_open_once(index, en, score);
            if ((*en).flags & SIFT_SEG_POSITIONS) == 0 {
                let mut sink = <CSiftSegSink as sift_pg_base::zero::FromZeros>::new_zeroed();
                sink.docs = Some(heal_docs_cb);
                sift_seg_stream(seg, half, &sink, (&raw mut healer).cast());
                if !sift_inv_empty(healer.runs.inv) {
                    healer.runs.spill();
                }
            } else {
                let run = sift_run_from_segment(seg, output.cast(), score);
                if !run.is_null() {
                    healer.runs.runs.push(run);
                }
            }
            sift_seg_close(seg);
        }
    })?;
    texts.close()?;
    let written = !runs.runs.is_empty();
    if written {
        pg_try(|| unsafe {
            let (list, count) = (runs.runs.as_mut_ptr(), runs.runs.len() as c_int);
            sift_runs_write(list, count, writer, sift_store_new_gen(index), output.cast(), context.cast());
        })?;
    }
    Ok(written)
}
#[allow(clippy::too_many_arguments)]
pub(super) fn finish_merge(
    index: *mut HostRel,
    writer: *mut HostWriteTarget,
    tracker: *mut HostMemTracker,
    inputs: *mut CSiftMaintInputs,
    output: *mut c_void,
    bytes: u64,
    count: i64,
    start: i64,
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
        let name = if separate { c"sift merge selection".as_ptr() } else { c"sift merge step".as_ptr() };
        Selection {
            context: sift_mem_allocset_create(pg_mcxt_current(), name).cast(),
            queue: palloc0(size_of::<SiftMergeQueue>()),
        }
    })
}
