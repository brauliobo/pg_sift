use crate::bm25::{
    sift_par_end, sift_par_wait, sift_progress_build, sift_progress_build_count, sift_progress_build_end,
    sift_progress_build_phase, sift_progress_build_rows, sift_progress_checkpoint,
};
use crate::consts::{PHASE_MERGE, PHASE_WRITE};
use crate::host::rs_register_drop;
use crate::index_access::requests::Request;
use crate::index_access::safe_requests::{index_info, notice, unique_error};
use crate::index_access::shared_build::BuildShare;
use crate::index_access::{guarded_call, requests};
use crate::planner_maintenance::pg_syms::{
    ACCESS_SHARE_LOCK, ACL_SELECT, EXCLUSIVE_LOCK, ExecDropSingleTupleTableSlot, FileSetDeleteAll, FileSetInit,
    FreeExecutorState, LockTuple, OidOutputFunctionCall, UnlockTuple, XactLockTableWait, deconstruct_array,
    get_typlenbyvalalign, pg_class_aclcheck, table_close,
};
#[cfg(feature = "testing")]
use crate::{consts::PROGRESS_DOCS, host::unwrap_or_raise, index_access::safe_requests::hold_build};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSlot};
use sift_host::SiftError;
use sift_maint::format_ux::{write_bytes, write_count, write_duration};
use sift_pg_base::abi::consts::{
    PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_DONE, PROGRESS_CREATEIDX_TUPLES_TOTAL, SIFT_FORMAT_MAJOR,
    SIFT_FORMAT_MINOR,
};
use sift_pg_base::pg::RelFields;
use sift_pg_base::sys::pg_layout;
use sift_pg_core::sys::root::format_ux::sift_ux_should_emit_build;
use sift_pg_sys::pg::{
    GetUserId, SpeculativeInsertionWait, check_enable_rls, getTypeOutputInfo, pg_mbcliplen,
    pgstat_progress_parallel_incr_param, pgstat_progress_update_multi_param, pgstat_progress_update_param,
};
const XLTW_INSERT_INDEX: c_int = 5;
/* ---- Sys / Doc / Extract Rust implementations ---- */
pub(crate) unsafe fn doc_deconstruct_array_rs(
    datum: u64,
    elemtype_out: &mut u32,
    elems_out: &mut *mut u64,
    nulls_out: &mut *mut bool,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        guarded_call(|| {
            let a = requests::ArrayInfo::run_checked(|r| r.datum = datum);
            let arr = a.array;
            let et = a.element as u32;
            let (mut l, mut bv, mut al) = (0i16, false, 0);
            get_typlenbyvalalign(et, &mut l, &mut bv, &mut al);
            let (mut es, mut ns, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i32);
            deconstruct_array(arr.cast(), et, c_int::from(l), bv, al, &mut es, &mut ns, &mut n);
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
/* ---- Build & Ranges Rust implementations ---- */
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
                unwrap_or_raise(hold_build(phase));
            }
        })
    }
}
pub(crate) fn build_progress_docs_rs(delta: u64) -> Result<(), SiftError> {
    guarded_call(|| unsafe {
        sift_progress_build_rows(delta as u32);
        pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, delta as i64);
    })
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
pub(crate) unsafe fn build_progress_merge_rs(done: u64, total: u64, is_worker: bool) -> Result<(), SiftError> {
    if is_worker || total == 0 {
        return Ok(());
    }
    guarded_call(|| unsafe {
        let ps = [PROGRESS_CREATEIDX_SUBPHASE, PROGRESS_CREATEIDX_TUPLES_TOTAL, PROGRESS_CREATEIDX_TUPLES_DONE];
        let capped = done.min(total);
        let vs = [i64::from(PHASE_MERGE), total as i64, capped as i64];
        sift_progress_build_phase(c"spill_merge".as_ptr(), total);
        sift_progress_build_count(capped, total);
        pgstat_progress_update_multi_param(3, ps.as_ptr(), vs.as_ptr());
        #[cfg(feature = "testing")]
        if (done == PROGRESS_DOCS && done < total) || done == total {
            unwrap_or_raise(hold_build(if done == total { 102 } else { 101 }));
        }
    })
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn build_progress_write_rs(
    scanned: bool,
    is_worker: bool,
    write_docs: u64,
    written: u64,
    write_blocks: u64,
    step_docs: u64,
    is_init: bool,
) -> Result<(), SiftError> {
    if !scanned || is_worker {
        return Ok(());
    }
    guarded_call(|| unsafe {
        let wn = written + step_docs;
        let ps = [
            PROGRESS_CREATEIDX_SUBPHASE,
            PROGRESS_CREATEIDX_TUPLES_TOTAL,
            PROGRESS_CREATEIDX_TUPLES_DONE,
            15, // PROGRESS_SCAN_BLOCKS_TOTAL
            16, // PROGRESS_SCAN_BLOCKS_DONE
        ];
        let blks_done = ((wn as f64) * (write_blocks as f64) / (write_docs.max(1) as f64)) as i64;
        let vs = [i64::from(PHASE_WRITE), write_docs as i64, wn as i64, write_blocks as i64, blks_done];
        if is_init {
            sift_progress_build_phase(c"write".as_ptr(), write_docs);
        } else {
            sift_progress_build_count(wn, write_docs);
        }
        pgstat_progress_update_multi_param(5, ps.as_ptr(), vs.as_ptr());
        #[cfg(feature = "testing")]
        if !is_init && step_docs == PROGRESS_DOCS {
            unwrap_or_raise(hold_build(103));
        }
    })
}
pub(crate) fn build_progress_end_rs(index: &HostRel, docs: u64, segments: usize, micros: i64) -> Result<(), SiftError> {
    let reported = guarded_call(|| {
        sift_progress_build_end();
        sift_ux_should_emit_build(micros, docs, false, false)
    })?;
    if !reported {
        return Ok(());
    }
    let (mut docs_text, mut time, mut size) = (String::new(), String::new(), String::new());
    write_count(&mut docs_text, docs);
    write_duration(&mut time, micros);
    write_bytes(&mut size, u64::from(index.blocks()?) * 8192);
    notice(&format!(
        "sift index \"{}\": built {docs_text} docs in {time} ({size}, {segments} segments, Format {SIFT_FORMAT_MAJOR}.{SIFT_FORMAT_MINOR})",
        index.name()
    ))
}
unsafe extern "C" fn drop_fileset(arg: *mut c_void) {
    // SAFETY: build_home_init_rs registers this callback for the initialized file set.
    unsafe { FileSetDeleteAll(arg.cast()) }
}
pub(crate) unsafe fn build_home_init_rs(
    cxt: *mut sift_abi::HostMemCtx,
    shared: Option<&BuildShare>,
    worker: c_int,
    resident_budget: usize,
) -> Result<*mut c_void, SiftError> {
    guarded_call(|| unsafe {
        let a = requests::RunHome::run_checked(|r| {
            r.budget = resident_budget as u64;
            r.worker = i64::from(worker);
            r.context = cxt.cast();
            r.fileset = shared.map_or(ptr::null_mut(), BuildShare::as_ptr).cast();
        });
        if shared.is_none() {
            let fs = a.shared;
            FileSetInit(fs.cast());
            rs_register_drop(cxt, fs.cast(), drop_fileset);
        }
        a.home
    })
}
pub(crate) unsafe fn build_par_wait_end_rs(ldr: *mut sift_abi::HostParallelLeader) -> Result<(), SiftError> {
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
pub(crate) fn build_worker_signal_scanned_rs(shared: &BuildShare) -> Result<(), SiftError> {
    guarded_call(sift_progress_checkpoint)?;
    shared.finish_scan()
}
/* ---- Unique & Funcs Rust implementations ---- */
pub(crate) unsafe fn unique_end_rs(fetch: *mut c_void, slot: *mut HostSlot, estate: *mut sift_abi::PgExecutorState) {
    let _ = unsafe {
        guarded_call(|| {
            if !fetch.is_null() {
                let mut a = requests::ProbeEnd { fetch: fetch.cast() };
                let _ = a.call(ptr::null_mut());
            }
            ExecDropSingleTupleTableSlot(slot);
            FreeExecutorState(estate);
        })
    };
}
pub(crate) fn unique_lock_tid_rs(heap: &HostRel, blk: u32, off: u16, unlock: bool) -> Result<(), SiftError> {
    let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    // SAFETY: `heap` is open and `tid` is a 6-byte ItemPointerData.
    unsafe {
        guarded_call(|| {
            if unlock {
                UnlockTuple(heap.as_ptr(), tid.as_mut_ptr().cast(), EXCLUSIVE_LOCK);
            } else {
                LockTuple(heap.as_ptr(), tid.as_mut_ptr().cast(), EXCLUSIVE_LOCK);
            }
        })
    }
}
pub(crate) fn unique_wait_rs(heap: &HostRel, xid: u32, spec_token: u32, blk: u32, off: u16) -> Result<(), SiftError> {
    let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    // SAFETY: `heap` is open and `tid` is a 6-byte ItemPointerData.
    unsafe {
        guarded_call(|| {
            if spec_token != 0 {
                SpeculativeInsertionWait(xid, spec_token);
            } else {
                XactLockTableWait(xid, heap.as_ptr(), tid.as_mut_ptr().cast(), XLTW_INSERT_INDEX);
            }
        })
    }
}
pub(crate) unsafe fn unique_raise_dup_rs(
    heap: &HostRel,
    index: &HostRel,
    values: *const u64,
    isnull: *const bool,
    is_build: bool,
) -> Result<(), SiftError> {
    let table = heap.oid();
    let columns = index_info(index)?.nkeyatts;
    let mut key = None;
    guarded_call(|| unsafe {
        let show = check_enable_rls(table, 0, true) != pg_layout().rls_enabled
            && pg_class_aclcheck(table, GetUserId(), ACL_SELECT) == 0;
        if !show {
            return;
        }
        let mut cols = String::new();
        let mut vals = String::new();
        for k in 0..columns {
            let a = requests::ColumnInfo::run_infallible(|r| {
                r.index = index.as_ptr().cast();
                r.column = i64::from(k);
            });
            let name = sift_pg_base::cstr::cstr_lossy(a.name.cast());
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
                vals.push_str(&sift_pg_base::cstr::cstr_lossy(s));
            }
        }
        let mut d = format!("({cols})=({vals})");
        if d.len() > 256 {
            let ctmp = std::ffi::CString::new(d.as_str()).unwrap_or_default();
            let clip = pg_mbcliplen(ctmp.as_ptr(), d.len() as i32, 256).max(0) as usize;
            d.truncate(clip.min(d.len()));
            d.push_str("...");
        }
        key = Some(d);
    })?;
    Err(unique_error(heap, index, key.as_deref(), is_build))
}
pub(crate) use crate::index_access::index_support::*;
