//! Rust orchestration replacing thick C blocks across BM25 Slice A Core
//! (`bm25_pg_a.c`, `bm25_pg_a_ext.c`, `bm25_pg_a_uf.c`), allowing all three
//! files to consolidate into a single thin `src/host_pg/bm25_pg_a.c` (<= 950 LOC).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::flip7_core_root::format_ux::{
    sift_fmt_bytes, sift_fmt_count, sift_fmt_duration, sift_ux_should_emit_build,
};
use crate::maint_pg_ffi::pacer::sift_pacer_note_foreground;
use crate::r3_bm25_ffi::eval::sift_state_close;
use crate::r3_bm25_ffi::eval_api::sift_state_query;
use crate::r3_bm25_ffi::host::{r3_host_mcxt_reset, rs_register_drop};
use crate::r3_bm25_ffi::host_ops::r3_pos_text_slice;
use crate::r3_bm25_ffi::pg_a::guarded_status;
use crate::r3_bm25_ffi::pg_a::host_a::{
    Bm25aCall, Bm25aIndexInfo, bm25a_check_interrupts_try, bm25a_ereport_try, bm25a_index_info,
    bm25a_leaf_sys, bm25a_mcxt_current, bm25a_rel_name,
};
use crate::r3_bm25_ffi::pg_a::host_b::{bm25a_leaf_build, bm25a_leaf_ranges};
use crate::r3_bm25_ffi::pg_a::host_doc::{bm25a_leaf_doc, bm25a_leaf_uniq};
use crate::r3_bm25_ffi::pg_a::host_funcs::bm25a_leaf_funcs;
use crate::r3_bm25_ffi::pg_a::ranges_exec::check_st;
use crate::r3_bm25_ffi::pg_b::pg_syms::{
    ACCESS_SHARE_LOCK, ACL_SELECT, BYTEAOID, BYTEA_LESS_OP, BufFileReadExact, BufFileSeek,
    EXCLUSIVE_LOCK, ExecDropSingleTupleTableSlot, FileSetDeleteAll, FileSetInit, FreeExecutorState,
    GetTransactionSnapshot, GetUserId, LockTuple, MemoryContextAllocZero, OidOutputFunctionCall,
    OutputFunctionCall, PopActiveSnapshot, PushActiveSnapshot, RELKIND_HAS_STORAGE_I,
    RelationGetNumberOfBlocksInFork, SpeculativeInsertionWait, TUPLESORT_RANDOMACCESS, UnlockTuple,
    XactLockTableWait, check_enable_rls, cstring_to_text, deconstruct_array, fmgr_info_cxt,
    getTypeOutputInfo, get_typlenbyvalalign, index_close, index_open, lappend, palloc,
    pg_class_aclcheck, pg_detoast_datum_packed, pg_mbcliplen, pgstat_progress_parallel_incr_param,
    pgstat_progress_update_multi_param, pgstat_progress_update_param, sift_rel_must_exist,
    table_close, table_open, tuplesort_begin_datum,
};
use crate::r3_bm25_ffi::pg_misc_api::{sift_am_column_query, sift_estimate_cached};
use crate::r3_core_ffi::crt::worker_par::{sift_par_end, sift_par_wait};
use crate::r3_core_ffi::errctx_extlock::sift_errctx_pop;
use crate::r3_core_ffi::progress_ops::{
    sift_progress_build, sift_progress_build_count, sift_progress_build_end,
    sift_progress_build_phase, sift_progress_build_rows, sift_progress_checkpoint,
};

const PROGRESS_CREATEIDX_SUBPHASE: c_int = 1;
const PROGRESS_CREATEIDX_TUPLES_TOTAL: c_int = 11;
const PROGRESS_CREATEIDX_TUPLES_DONE: c_int = 12;
const PROGRESS_SCAN_BLOCKS_TOTAL: c_int = 15;
const PROGRESS_SCAN_BLOCKS_DONE: c_int = 16;
const PHASE_MERGE: i64 = 3;
const PHASE_WRITE: i64 = 4;
const PROGRESS_DOCS: u64 = 4096;
const SIFT_FORMAT_MAJOR: u32 = 2;
const SIFT_FORMAT_MINOR: u32 = 1;
const RLS_ENABLED: c_int = 1;
const XLTW_INSERT_INDEX: c_int = 5;

/* ---- Sys / Doc / Extract Rust implementations ---- */

pub(crate) unsafe fn table_open_rs(
    relid: u32,
    must_exist: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let oid = if must_exist {
                sift_rel_must_exist(relid)
            } else {
                relid
            };
            *out = table_open(oid, ACCESS_SHARE_LOCK);
        })
    }
}

pub(crate) unsafe fn scan_close_state_rs(
    state: *mut c_void,
    errctx: *mut c_void,
    elapsed_us: i64,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            if !state.is_null() {
                sift_state_close(state.cast());
            }
            if !errctx.is_null() {
                sift_errctx_pop(errctx.cast());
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let q = pg_detoast_datum_packed(datum as usize as *mut c_void);
            let mut ptr = ptr::null();
            let mut len = 0 as c_int;
            r3_pos_text_slice(q, &mut ptr, &mut len);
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
    elemtype_out: *mut u32,
    elems_out: *mut *mut u64,
    nulls_out: *mut *mut bool,
    n_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.u[0] = datum;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_doc(6, &mut a, &mut eb), &eb);
            let arr = a.p[0];
            let et = a.u[1] as u32;
            let (mut l, mut bv, mut al) = (0i16, false, 0 as c_char);
            get_typlenbyvalalign(et, &mut l, &mut bv, &mut al);
            let (mut es, mut ns, mut n) = (ptr::null_mut(), ptr::null_mut(), 0 as c_int);
            deconstruct_array(arr, et, c_int::from(l), bv, al, &mut es, &mut ns, &mut n);
            *elemtype_out = et;
            *elems_out = es.cast();
            *nulls_out = ns;
            *n_out = n;
        })
    }
}

pub(crate) unsafe fn attr_src_close_rs(heap: *mut c_void, slot: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            if !slot.is_null() {
                ExecDropSingleTupleTableSlot(slot);
            }
            table_close(heap, ACCESS_SHARE_LOCK);
        })
    };
}

pub(crate) unsafe fn doctext_snap_swap_rs(pop_first: bool, err: *mut SiftErrBuf) -> SiftStatus {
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
    bf: *mut c_void,
    off: i64,
    dst: *mut u8,
    len: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let rc = BufFileSeek(bf, 0, off, 0);
            if rc != 0 {
                let mut eb = SiftErrBuf::zeroed();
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
    out_sort: *mut *mut c_void,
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
                if random_access { TUPLESORT_RANDOMACCESS } else { 0 },
            );
        })
    }
}

/* ---- Build & Ranges Rust implementations ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn extract_analyze_source_rs(
    an: *mut c_void,
    len: c_int,
    read_cb: unsafe extern "C" fn(*mut c_void, c_int, *mut u8, c_int),
    read_arg: *mut c_void,
    emit_cb: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, u32, bool),
    emit_arg: *mut c_void,
    dl_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut buf = [0u8; 8192];
    unsafe {
        guarded_status(err, || {
            *dl_out = crate::bm25_engine::analyze_api::sift_analyze_source(
                an.cast(),
                len,
                Some(read_cb),
                read_arg,
                buf.as_mut_ptr(),
                8192,
                Some(emit_cb),
                emit_arg,
            );
        })
    }
}

pub(crate) unsafe fn build_progress_start_rs(
    heap: *mut c_void,
    index: *mut c_void,
    reltuples: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            sift_progress_build(heap, index, c"scan".as_ptr());
            if reltuples > 0.0 {
                sift_progress_build_phase(c"scan".as_ptr(), reltuples as u64);
            }
            let rt = crate::r3_bm25_ffi::pg_a::host_b::bm25a_build_heap_reltuples(heap);
            if rt > 0.0 {
                pgstat_progress_update_param(PROGRESS_CREATEIDX_TUPLES_TOTAL, rt as i64);
            }
        })
    }
}

pub(crate) unsafe fn build_progress_phase_rs(
    phase: c_int,
    is_worker: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if is_worker {
        return SiftStatus::Ok;
    }
    unsafe {
        guarded_status(err, || {
            pgstat_progress_update_param(PROGRESS_CREATEIDX_SUBPHASE, i64::from(phase));
            #[cfg(feature = "testing")]
            {
                let mut a = Bm25aCall::default();
                a.i[0] = i64::from(phase);
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_build(5, &mut a, &mut eb), &eb);
            }
        })
    }
}

pub(crate) unsafe fn build_progress_docs_rs(delta: u64) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            sift_progress_build_rows(delta as u32);
            pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, delta as i64);
        })
    };
}

pub(crate) unsafe fn build_progress_merge_rs(
    done: u64,
    total: u64,
    is_worker: bool,
    err: *mut SiftErrBuf,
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
            let vs = [PHASE_MERGE, total as i64, capped as i64];
            sift_progress_build_phase(c"spill_merge".as_ptr(), total);
            sift_progress_build_count(capped, total);
            pgstat_progress_update_multi_param(3, ps.as_ptr(), vs.as_ptr());
            #[cfg(feature = "testing")]
            if (done == PROGRESS_DOCS && done < total) || done == total {
                let mut a = Bm25aCall::default();
                a.i[0] = if done == total { 102 } else { 101 };
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_build(5, &mut a, &mut eb), &eb);
            }
        })
    }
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
    err: *mut SiftErrBuf,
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
                PROGRESS_SCAN_BLOCKS_TOTAL,
                PROGRESS_SCAN_BLOCKS_DONE,
            ];
            let blks_done = ((wn as f64) * (write_blocks as f64) / (write_docs.max(1) as f64)) as i64;
            let vs = [
                PHASE_WRITE,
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
                let mut a = Bm25aCall::default();
                a.i[0] = 103;
                let mut eb = SiftErrBuf::zeroed();
                check_st(bm25a_leaf_build(5, &mut a, &mut eb), &eb);
            }
        })
    }
}

pub(crate) unsafe fn build_progress_end_rs(
    index: *mut c_void,
    docs: f64,
    nsegs: c_int,
    elapsed_us: i64,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            sift_progress_build_end();
            if sift_ux_should_emit_build(elapsed_us, docs as u64, false, false) {
                let mut cb = [0 as c_char; 32];
                let mut tb = [0 as c_char; 32];
                let mut sb = [0 as c_char; 32];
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
                let mut a = Bm25aCall::default();
                a.p[0] = msg.as_ptr().cast_mut().cast();
                let _ = bm25a_leaf_build(10, &mut a, ptr::null_mut());
            }
        })
    };
}

pub(crate) unsafe fn build_home_init_rs(
    cxt: *mut c_void,
    shared: *mut c_void,
    worker: c_int,
    resident_budget: usize,
    out_home: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            let mut a = Bm25aCall::default();
            a.p[0] = cxt;
            a.p[1] = shared;
            a.i[0] = i64::from(worker);
            a.u[0] = resident_budget as u64;
            let mut eb = SiftErrBuf::zeroed();
            check_st(bm25a_leaf_build(28, &mut a, &mut eb), &eb);
            if shared.is_null() {
                let fs = a.p[3];
                FileSetInit(fs);
                rs_register_drop(cxt, fs, FileSetDeleteAll);
            }
            *out_home = a.p[2];
        })
    }
}

pub(crate) unsafe fn build_par_wait_end_rs(ldr: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        guarded_status(err, || {
            sift_par_wait(ldr);
            #[cfg(feature = "testing")]
            {
                let mut a = Bm25aCall::default();
                a.p[0] = ldr;
                let _ = bm25a_leaf_build(43, &mut a, ptr::null_mut());
            }
            sift_par_end(ldr);
        })
    }
}

pub(crate) unsafe fn build_worker_signal_scanned_rs(shared: *mut c_void) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            sift_progress_checkpoint();
            let mut a = Bm25aCall::default();
            a.p[0] = shared;
            let _ = bm25a_leaf_build(45, &mut a, ptr::null_mut());
        })
    };
}

/* ---- Unique & Funcs Rust implementations ---- */

pub(crate) unsafe fn unique_end_rs(
    fetch: *mut c_void,
    slot: *mut c_void,
    estate: *mut c_void,
) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        guarded_status(&mut eb, || {
            if !fetch.is_null() {
                let mut a = Bm25aCall::default();
                a.p[0] = fetch;
                let _ = bm25a_leaf_uniq(1, &mut a, ptr::null_mut());
            }
            ExecDropSingleTupleTableSlot(slot);
            FreeExecutorState(estate);
        })
    };
}

pub(crate) unsafe fn unique_lock_tid_rs(
    heap: *mut c_void,
    blk: u32,
    off: u16,
    unlock: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    unsafe {
        guarded_status(err, || {
            if unlock {
                UnlockTuple(heap, tid.as_mut_ptr().cast(), EXCLUSIVE_LOCK);
            } else {
                LockTuple(heap, tid.as_mut_ptr().cast(), EXCLUSIVE_LOCK);
            }
        })
    }
}

pub(crate) unsafe fn unique_wait_rs(
    heap: *mut c_void,
    xid: u32,
    spec_token: u32,
    blk: u32,
    off: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut tid: [u16; 3] = [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off];
    unsafe {
        guarded_status(err, || {
            if spec_token != 0 {
                SpeculativeInsertionWait(xid, spec_token);
            } else {
                XactLockTableWait(xid, heap, tid.as_mut_ptr().cast(), XLTW_INSERT_INDEX);
            }
        })
    }
}

pub(crate) unsafe fn unique_raise_dup_rs(
    heap: *mut c_void,
    index: *mut c_void,
    values: *const u64,
    isnull: *const bool,
    is_build: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hinfo = Bm25aIndexInfo::default();
    let mut iinfo = Bm25aIndexInfo::default();
    unsafe {
        bm25a_index_info(heap, &mut hinfo);
        bm25a_index_info(index, &mut iinfo);
    }
    let mut detail_opt: Option<std::ffi::CString> = None;
    let st = unsafe {
        guarded_status(err, || {
            let show = check_enable_rls(hinfo.relid, 0, true) != RLS_ENABLED
                && pg_class_aclcheck(hinfo.relid, GetUserId(), ACL_SELECT) == 0;
            if !show {
                return;
            }
            let mut cols = String::new();
            let mut vals = String::new();
            for k in 0..iinfo.nkeyatts {
                let mut a = Bm25aCall::default();
                a.p[0] = index;
                a.i[0] = i64::from(k);
                let _ = bm25a_leaf_uniq(19, &mut a, ptr::null_mut());
                let name = CStr::from_ptr(a.p[1].cast()).to_string_lossy();
                let typid = a.u[0] as u32;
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
                let clip = pg_mbcliplen(ctmp.as_ptr(), d.len() as c_int, 256).max(0) as usize;
                d.truncate(clip.min(d.len()));
                d.push_str("...");
            }
            detail_opt = std::ffi::CString::new(d).ok();
        })
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut a = Bm25aCall::default();
    a.p[0] = heap;
    a.p[1] = index;
    a.p[2] = detail_opt
        .as_ref()
        .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    a.b[0] = is_build;
    unsafe { bm25a_leaf_uniq(7, &mut a, err) }
}


pub(crate) use super::core_exec_b::*;
