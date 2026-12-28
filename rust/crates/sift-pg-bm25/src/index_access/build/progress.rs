use crate::bm25::{
    sift_pacer_note_foreground, sift_par_end, sift_par_wait, sift_progress_build,
    sift_progress_build_count, sift_progress_build_end, sift_progress_build_phase,
    sift_progress_build_rows, sift_progress_checkpoint,
};
#[cfg(feature = "testing")]
use crate::consts::PROGRESS_DOCS;
use crate::consts::{PHASE_MERGE, PHASE_WRITE};
use crate::dispatch::pos_text_slice;
use crate::entry::misc_api::sift_am_column_query;
use crate::eval::sift_state_close;
use crate::eval_api::sift_state_query;
use crate::host::rs_register_drop;
use crate::index_access::guarded_status;
use crate::index_access::host::system::{
    Bm25aIndexInfo, bm25a_ereport_try, bm25a_index_info, bm25a_rel_name,
};
use crate::index_access::ranges_exec::check_st;
use crate::index_access::requests::Request;
use crate::index_access::{guarded_call, requests};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ACL_SELECT, BYTEA_LESS_OP, BYTEAOID, BufFileReadExact, BufFileSeek,
    EXCLUSIVE_LOCK, ExecDropSingleTupleTableSlot, FileSetDeleteAll, FileSetInit, FreeExecutorState,
    GetTransactionSnapshot, GetUserId, LockTuple, OidOutputFunctionCall, PopActiveSnapshot,
    PushActiveSnapshot, RelationGetNumberOfBlocksInFork, SpeculativeInsertionWait,
    TUPLESORT_RANDOMACCESS, UnlockTuple, XactLockTableWait, check_enable_rls, deconstruct_array,
    get_typlenbyvalalign, getTypeOutputInfo, pg_class_aclcheck, pg_detoast_datum_packed,
    pg_mbcliplen, pgstat_progress_parallel_incr_param, pgstat_progress_update_multi_param,
    pgstat_progress_update_param, sift_rel_must_exist, table_close, table_open,
    tuplesort_begin_datum,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSlot, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{
    PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_CREATEIDX_TUPLES_TOTAL,
    SIFT_FORMAT_MAJOR, SIFT_FORMAT_MINOR,
};
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::root::format_ux::{
    sift_fmt_bytes, sift_fmt_count, sift_fmt_duration, sift_ux_should_emit_build,
};
const XLTW_INSERT_INDEX: c_int = 5;
/* ---- Sys / Doc / Extract Rust implementations ---- */
pub(crate) unsafe fn table_open_rs(
    relid: u32,
    must_exist: bool,
    out: &mut *mut HostRel,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let oid = if must_exist {
                sift_rel_must_exist(relid)
            } else {
                relid
            };
            *out = table_open(oid, ACCESS_SHARE_LOCK);
        })
    }
}
pub(crate) unsafe fn scan_close_state_rs(state: *mut c_void, elapsed_us: i64) {
    let _ = unsafe {
        guarded_call(|| {
            if !state.is_null() {
                sift_state_close(state.cast());
            }
            sift_pacer_note_foreground(elapsed_us);
        })
    };
}
pub(crate) unsafe fn scan_compile_query_rs(
    state: *mut c_void,
    datum: u64,
    is_col: bool,
    attno: c_int,
    out: *mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let q = pg_detoast_datum_packed(core::ptr::with_exposed_provenance_mut(datum as usize));
            let mut ptr = ptr::null();
            let mut len: c_int = 0;
            pos_text_slice(q.cast(), &mut ptr, &mut len);
            *out = if is_col {
                sift_am_column_query(state.cast(), attno, ptr, len).cast()
            } else {
                sift_state_query(state.cast(), ptr, len).cast()
            };
        })
    }
}
pub(crate) unsafe fn doc_deconstruct_array_rs(
    datum: u64,
    elemtype_out: &mut u32,
    elems_out: &mut *mut u64,
    nulls_out: &mut *mut bool,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let mut a = sift_pg_base::req!(requests::ArrayInfo; datum);
            let mut eb = SiftErrBuf::zero();
            check_st(a.call(&mut eb), &eb);
            let arr = a.array;
            let et = a.element as u32;
            let (mut l, mut bv, mut al) = (0i16, false, 0);
            get_typlenbyvalalign(et, &mut l, &mut bv, &mut al);
            let (mut es, mut ns, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            deconstruct_array(
                arr.cast(),
                et,
                c_int::from(l),
                bv,
                al,
                &mut es,
                &mut ns,
                &mut n,
            );
            *elemtype_out = et;
            *elems_out = es.cast();
            *nulls_out = ns;
            *n_out = n;
        })
    }
}
pub(crate) unsafe fn attr_src_close_rs(heap: *mut HostRel, slot: *mut HostSlot) {
    let _ = unsafe {
        guarded_call(|| {
            if !slot.is_null() {
                ExecDropSingleTupleTableSlot(slot);
            }
            table_close(heap, ACCESS_SHARE_LOCK);
        })
    };
}
pub(crate) unsafe fn doctext_snap_swap_rs(pop_first: bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            if pop_first {
                PopActiveSnapshot();
            }
            PushActiveSnapshot(GetTransactionSnapshot());
        })
    }
}
pub(crate) unsafe fn extract_buffile_read_at_rs(
    bf: *mut sift_abi::HostBufFile,
    off: i64,
    dst: *mut u8,
    len: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let rc = BufFileSeek(bf, 0, off, 0);
            if rc != 0 {
                let mut eb = SiftErrBuf::default();
                check_st(
                    bm25a_ereport_try(
                        0,
                        c"sift: could not seek in build text".as_ptr(),
                        ptr::null(),
                        ptr::null(),
                        &mut eb,
                    ),
                    &eb,
                );
            }
            if len > 0 {
                BufFileReadExact(bf, dst.cast(), len as usize);
            }
        })
    }
}
pub(crate) unsafe fn extract_tsort_begin_rs(
    kb: c_int,
    random_access: bool,
    out_sort: *mut *mut sift_abi::handles::Tuplesortstate,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            *out_sort = tuplesort_begin_datum(
                BYTEAOID,
                BYTEA_LESS_OP,
                0,
                false,
                kb,
                ptr::null_mut(),
                if random_access {
                    TUPLESORT_RANDOMACCESS
                } else {
                    0
                },
            );
        })
    }
}
/* ---- Build & Ranges Rust implementations ---- */
pub(crate) unsafe fn extract_analyze_source_rs(
    an: *mut c_void,
    len: c_int,
    read_cb: unsafe extern "C" fn(*mut c_void, c_int, *mut u8, c_int),
    read_arg: *mut c_void,
    emit_cb: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u32, bool),
    emit_arg: *mut c_void,
    dl_out: &mut u32,
) -> Result<(), SiftError> {
    let mut buf = [0u8; 8192];
    guarded_call(|| unsafe {
        *dl_out =
            crate::analyze_api::sift_analyze_source(crate::analyze_api::SiftAnalyzeSourceArgs {
                a: an.cast(),
                len,
                read: Some(read_cb),
                arg: read_arg,
                buf: buf.as_mut_ptr(),
                cap: 8192,
                emit: Some(emit_cb),
                out: emit_arg,
            })
    })
}
pub(crate) unsafe fn build_progress_start_rs(
    heap: *mut HostRel,
    index: *mut HostRel,
    reltuples: f64,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            sift_progress_build(heap, index, c"scan".as_ptr());
            if reltuples > 0.0 {
                sift_progress_build_phase(c"scan".as_ptr(), reltuples as u64);
            }
            let rt = crate::index_access::host::build::bm25a_build_heap_reltuples(heap);
            if rt > 0.0 {
                pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_TOTAL, rt as i64);
            }
        })
    }
}
pub(crate) fn build_progress_phase_rs(phase: c_int, is_worker: bool) -> Result<(), SiftError> {
    if is_worker {
        return Ok(());
    }
    unsafe {
        guarded_call(|| {
            pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, i64::from(phase));
            #[cfg(feature = "testing")]
            {
                let mut a = requests::BuildProgress {
                    phase: i64::from(phase),
                };
                let mut eb = SiftErrBuf::default();
                check_st(a.call(&mut eb), &eb);
            }
        })
    }
}
pub(crate) fn build_progress_docs_rs(delta: u64) {
    let _ = unsafe {
        guarded_call(|| {
            sift_progress_build_rows(delta as u32);
            pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, delta as i64);
        })
    };
}
pub(crate) fn begin_merge(runs: u64, work: u64, reset: bool) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            sift_progress_build_phase(c"spill_merge".as_ptr(), runs);
            if work == 0 {
                sift_progress_build_count(runs, runs);
            } else {
                sift_progress_build_count(0, work);
            }
            if reset {
                pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_DONE, 0);
            }
        })
    }
}
pub(crate) unsafe fn build_progress_merge_rs(
    done: u64,
    total: u64,
    is_worker: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    if is_worker || total == 0 {
        return SiftStatus::Ok;
    }
    unsafe {
        guarded_status(err, || {
            let ps = [
                PROGRESS_CREATEIDX_SUBPHASE,
                PROGRESS_CREATEIDX_TUPLES_TOTAL,
                PROGRESS_CREATEIDX_TUPLES_DONE,
            ];
            let capped = done.min(total);
            let vs = [i64::from(PHASE_MERGE), total as i64, capped as i64];
            sift_progress_build_phase(c"spill_merge".as_ptr(), total);
            sift_progress_build_count(capped, total);
            pgstat_progress_update_multi_param(3, ps.as_ptr(), vs.as_ptr());
            #[cfg(feature = "testing")]
            if (done == PROGRESS_DOCS && done < total) || done == total {
                let mut a = requests::BuildProgress {
                    ..Default::default()
                };
                a.phase = if done == total { 102 } else { 101 };
                let mut eb = SiftErrBuf::zero();
                check_st(a.call(&mut eb), &eb);
            }
        })
    }
}
pub(crate) struct BuildProgressWriteRsArgs<'a0> {
    pub(crate) scanned: bool,
    pub(crate) is_worker: bool,
    pub(crate) write_docs: u64,
    pub(crate) written: u64,
    pub(crate) write_blocks: u64,
    pub(crate) step_docs: u64,
    pub(crate) is_init: bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn build_progress_write_rs(
    BuildProgressWriteRsArgs {
        scanned,
        is_worker,
        write_docs,
        written,
        write_blocks,
        step_docs,
        is_init,
        err,
    }: BuildProgressWriteRsArgs<'_>,
) -> SiftStatus {
    if !scanned || is_worker {
        return SiftStatus::Ok;
    }
    unsafe {
        guarded_status(err, || {
            let wn = written + step_docs;
            let ps = [
                PROGRESS_CREATEIDX_SUBPHASE,
                PROGRESS_CREATEIDX_TUPLES_TOTAL,
                PROGRESS_CREATEIDX_TUPLES_DONE,
                15, // PROGRESS_SCAN_BLOCKS_TOTAL
                16, // PROGRESS_SCAN_BLOCKS_DONE
            ];
            let blks_done =
                ((wn as f64) * (write_blocks as f64) / (write_docs.max(1) as f64)) as i64;
            let vs = [
                i64::from(PHASE_WRITE),
                write_docs as i64,
                wn as i64,
                write_blocks as i64,
                blks_done,
            ];
            if is_init {
                sift_progress_build_phase(c"write".as_ptr(), write_docs);
            } else {
                sift_progress_build_count(wn, write_docs);
            }
            pgstat_progress_update_multi_param(5, ps.as_ptr(), vs.as_ptr());
            #[cfg(feature = "testing")]
            if !is_init && step_docs == PROGRESS_DOCS {
                let mut a = requests::BuildProgress { phase: 103 };
                let mut eb = SiftErrBuf::default();
                check_st(a.call(&mut eb), &eb);
            }
        })
    }
}
pub(crate) unsafe fn build_progress_end_rs(
    index: *mut HostRel,
    docs: f64,
    nsegs: c_int,
    elapsed_us: i64,
) {
    let _ = unsafe {
        guarded_call(|| {
            sift_progress_build_end();
            if sift_ux_should_emit_build(elapsed_us, docs as u64, false, false) {
                let mut cb = [0; 32];
                let mut tb = [0; 32];
                let mut sb = [0; 32];
                let cnt = sift_fmt_count(cb.as_mut_ptr(), cb.len(), docs as u64);
                let dur = sift_fmt_duration(tb.as_mut_ptr(), tb.len(), elapsed_us);
                let sz = sift_fmt_bytes(
                    sb.as_mut_ptr(),
                    sb.len(),
                    u64::from(RelationGetNumberOfBlocksInFork(index, 0)) * 8192,
                );
                let rn = bm25a_rel_name(index);
                let msg = std::ffi::CString::new(format!(
                    "sift index \"{}\": built {} docs in {} ({}, {} segments, Format {}.{})",
                    CStr::from_ptr(rn).to_string_lossy(),
                    CStr::from_ptr(cnt).to_string_lossy(),
                    CStr::from_ptr(dur).to_string_lossy(),
                    CStr::from_ptr(sz).to_string_lossy(),
                    nsegs,
                    SIFT_FORMAT_MAJOR,
                    SIFT_FORMAT_MINOR,
                ))
                .unwrap_or_default();
                let mut a = requests::BuildNotice {
                    message: (msg.as_ptr().cast_mut()).cast(),
                };
                let _ = a.call(ptr::null_mut());
            }
        })
    };
}
unsafe extern "C" fn drop_fileset(arg: *mut c_void) {
    // SAFETY: build_home_init_rs registers this callback for the initialized file set.
    unsafe { FileSetDeleteAll(arg.cast()) }
}
pub(crate) unsafe fn build_home_init_rs(
    cxt: *mut sift_abi::HostMemCtx,
    shared: *mut c_void,
    worker: c_int,
    resident_budget: usize,
    out_home: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = sift_pg_base::req!(requests::RunHome; budget: resident_budget as u64, worker: i64::from(worker), context: cxt.cast(), fileset: shared.cast());
            let mut eb = SiftErrBuf::default();
            check_st(a.call(&mut eb), &eb);
            if shared.is_null() {
                let fs = a.shared;
                FileSetInit(fs.cast());
                rs_register_drop(cxt, fs.cast(), drop_fileset);
            }
            *out_home = a.home;
        })
    }
}
pub(crate) unsafe fn build_par_wait_end_rs(
    ldr: *mut sift_abi::HostParallelLeader,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            sift_par_wait(ldr);
            #[cfg(feature = "testing")]
            {
                let mut a = requests::FinishParallel { leader: ldr.cast() };
                let _ = a.call(ptr::null_mut());
            }
            sift_par_end(ldr);
        })
    }
}
pub(crate) unsafe fn build_worker_signal_scanned_rs(shared: *mut c_void) {
    let _ = unsafe {
        guarded_call(|| {
            sift_progress_checkpoint();
            let mut a =
                sift_pg_base::req!(requests::AddCounts; shared: shared.cast(), count_worker: true);
            let _ = a.call(ptr::null_mut());
        })
    };
}
/* ---- Unique & Funcs Rust implementations ---- */
pub(crate) unsafe fn unique_end_rs(
    fetch: *mut c_void,
    slot: *mut HostSlot,
    estate: *mut sift_abi::PgExecutorState,
) {
    let _ = unsafe {
        guarded_call(|| {
            if !fetch.is_null() {
                let mut a = requests::ProbeEnd {
                    fetch: fetch.cast(),
                };
                let _ = a.call(ptr::null_mut());
            }
            ExecDropSingleTupleTableSlot(slot);
            FreeExecutorState(estate);
        })
    };
}
pub(crate) unsafe fn unique_lock_tid_rs(
    heap: *mut HostRel,
    blk: u32,
    off: u16,
    unlock: bool,
) -> Result<(), SiftError> {
    let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    unsafe {
        guarded_call(|| {
            if unlock {
                UnlockTuple(heap, tid.as_mut_ptr().cast(), EXCLUSIVE_LOCK);
            } else {
                LockTuple(heap, tid.as_mut_ptr().cast(), EXCLUSIVE_LOCK);
            }
        })
    }
}
pub(crate) unsafe fn unique_wait_rs(
    heap: *mut HostRel,
    xid: u32,
    spec_token: u32,
    blk: u32,
    off: u16,
) -> Result<(), SiftError> {
    let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    unsafe {
        guarded_call(|| {
            if spec_token != 0 {
                SpeculativeInsertionWait(xid, spec_token);
            } else {
                XactLockTableWait(xid, heap, tid.as_mut_ptr().cast(), XLTW_INSERT_INDEX);
            }
        })
    }
}
pub(crate) unsafe fn unique_raise_dup_rs(
    heap: *mut HostRel,
    index: *mut HostRel,
    values: *const u64,
    isnull: *const bool,
    is_build: bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut hinfo = Bm25aIndexInfo::default();
    let mut iinfo = Bm25aIndexInfo::default();
    unsafe {
        bm25a_index_info(heap, &mut hinfo);
        bm25a_index_info(index, &mut iinfo);
    }
    let mut detail_opt: Option<std::ffi::CString> = None;
    crate::try_status!(unsafe {
        guarded_status(err, || {
            let show = check_enable_rls(hinfo.relid, 0, true) != pg_layout().rls_enabled
                && pg_class_aclcheck(hinfo.relid, GetUserId(), ACL_SELECT) == 0;
            if !show {
                return;
            }
            let mut cols = String::new();
            let mut vals = String::new();
            for k in 0..iinfo.nkeyatts {
                let mut a = sift_pg_base::req!(requests::ColumnInfo; index: index.cast(), column: i64::from(k));
                let _ = a.call(ptr::null_mut());
                let name = CStr::from_ptr(a.name.cast()).to_string_lossy();
                let typid = a.type_id as u32;
                if k > 0 {
                    cols.push_str(", ");
                    vals.push_str(", ");
                }
                cols.push_str(&name);
                if *isnull.add(k as usize) {
                    vals.push_str("null");
                } else {
                    let (mut of, mut iv) = (0u32, false);
                    getTypeOutputInfo(typid, &mut of, &mut iv);
                    let s = OidOutputFunctionCall(of, *values.add(k as usize) as usize);
                    vals.push_str(&CStr::from_ptr(s).to_string_lossy());
                }
            }
            let mut d = format!("({cols})=({vals})");
            if d.len() > 256 {
                let ctmp = std::ffi::CString::new(d.as_str()).unwrap_or_default();
                let clip = pg_mbcliplen(ctmp.as_ptr(), d.len() as i32, 256).max(0) as usize;
                d.truncate(clip.min(d.len()));
                d.push_str("...");
            }
            detail_opt = std::ffi::CString::new(d).ok();
        })
    });
    let mut a = sift_pg_base::req!(requests::UniqueError; heap: heap.cast(), index: index.cast());
    a.detail = detail_opt
        .as_ref()
        .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    a.building = is_build;
    unsafe { a.call(err) }
}
pub(crate) use crate::index_access::index_support::*;
