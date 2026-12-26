//! PostgreSQL BM25 Slice B Rust orchestration (`bm25_wbuf`, `bm25_wread`,
//! `bm25_maint`, `bm25_step`, `bm25_plan*`, `bm25_seg_sql`, `bm25_seg_test`, `bm25_test`).
//!
//! All PG C-API calls that may `ereport(ERROR)` go through `sift_bm25_pg_op`
//! (`src/host_pg/bm25_pg_b_ext.c`), guarded by `SIFT_HOST_TRY` -> `SiftErrBuf`
//! -> `host_try` -> `SiftStatus`, guaranteeing zero `longjmp` across Rust frames.

pub mod exec_d_hooks;
pub mod exec_maint;
pub mod exec_plan;
pub mod exec_plan_ext;
pub mod exec_sql_ext;
pub mod exec_wbuf;
pub mod exports;
pub mod exports_plan;
pub mod maint;
pub mod pg_syms;
pub mod plan;
pub mod plan_ast;
pub mod plan_attr;
pub mod plan_build;
pub mod plan_match;
pub mod plan_path;
pub mod seg_sql;
pub mod seg_test;
pub mod seg_test_misc;
pub mod seg_verify;
pub mod step;
pub mod wbuf;
pub mod wbuf_open;
pub mod wbuf_stage;
pub mod wread;

use core::ffi::c_void;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::guard::host_try;

/// Generic column datum kind codes for `pg_emit_row` / `pg_result_row` (`op 30 sub 1/2`).
pub(crate) const COL_I64: u8 = 0;
pub(crate) const COL_I32: u8 = 1;
pub(crate) const COL_BOOL: u8 = 2;
pub(crate) const COL_F64: u8 = 3;
pub(crate) const COL_CSTR: u8 = 4;
pub(crate) const COL_TS: u8 = 5;
pub(crate) const COL_RAW: u8 = 6;
pub(crate) const COL_F32: u8 = 7;

/// Emits one SRF tuple row through the generic `op 30 sub 1` PG leaf.
#[inline]
pub(crate) fn pg_emit_row(
    fcinfo: *mut c_void,
    kinds: &[u8],
    vals: &[u64],
    nulls: &[bool],
) -> Result<(), SiftError> {
    let _ = pg_op(30, 1, |c| {
        c.p[0] = fcinfo;
        c.p[1] = kinds.as_ptr().cast_mut().cast();
        c.p[2] = vals.as_ptr().cast_mut().cast();
        c.p[3] = nulls.as_ptr().cast_mut().cast();
        c.i[1] = kinds.len() as i64;
    })?;
    Ok(())
}

/// Forms a composite result tuple Datum through the generic `op 30 sub 2` PG leaf.
#[inline]
pub(crate) fn pg_result_row(
    fcinfo: *mut c_void,
    kinds: &[u8],
    vals: &[u64],
    nulls: &[bool],
) -> Result<u64, SiftError> {
    Ok(pg_op(30, 2, |c| {
        c.p[0] = fcinfo;
        c.p[1] = kinds.as_ptr().cast_mut().cast();
        c.p[2] = vals.as_ptr().cast_mut().cast();
        c.p[3] = nulls.as_ptr().cast_mut().cast();
        c.i[1] = kinds.len() as i64;
    })?
    .u[0])
}

/// C-ABI call frame matching `Bm25PgCall` in `src/host_pg/bm25_pg_b_ext.c`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct Bm25PgCall {
    pub p: [*mut c_void; 8],
    pub i: [i64; 8],
    pub u: [u64; 8],
    pub f: [f64; 4],
    pub b: [bool; 4],
}

impl Bm25PgCall {
    #[inline]
    pub const fn zeroed() -> Self {
        Self {
            p: [ptr::null_mut(); 8],
            i: [0; 8],
            u: [0; 8],
            f: [0.0; 4],
            b: [false; 4],
        }
    }
}

unsafe extern "C" {
    pub(crate) fn sift_bm25_pg_op(op: i32, c: *mut Bm25PgCall, err: *mut SiftErrBuf) -> SiftStatus;
}

#[inline]
fn try_rust_op(op: i32, c: &mut Bm25PgCall) -> Option<Result<(), SiftError>> {
    if let Some(r) = exec_d_hooks::try_d_hooks_op(op, c) {
        return Some(r);
    }
    if op < 10 || op >= 30 {
        exec_wbuf::try_wbuf_op(op, c).or_else(|| exec_sql_ext::try_sql_ext_op(op, c))
    } else if op < 20 {
        exec_maint::try_maint_op(op, c).or_else(|| exec_sql_ext::try_sql_ext_op(op, c))
    } else {
        exec_plan::try_plan_op(op, c).or_else(|| exec_plan_ext::try_plan_ext_op(op, c))
    }
}

#[inline]
pub(crate) fn pg_op(
    op: i32,
    sub: i64,
    fill: impl FnOnce(&mut Bm25PgCall),
) -> Result<Bm25PgCall, SiftError> {
    let mut c = Bm25PgCall::zeroed();
    c.i[0] = sub;
    fill(&mut c);
    if let Some(res) = try_rust_op(op, &mut c) {
        res?;
        return Ok(c);
    }
    // SAFETY: `sift_bm25_pg_op` wraps every PG call in `SIFT_HOST_TRY`.
    host_try(|eb| unsafe { sift_bm25_pg_op(op, &raw mut c, eb) })?;
    Ok(c)
}

#[inline]
pub(crate) fn pg_op_st(
    op: i32,
    sub: i64,
    fill: impl FnOnce(&mut Bm25PgCall),
    err: *mut SiftErrBuf,
) -> (SiftStatus, Bm25PgCall) {
    let mut c = Bm25PgCall::zeroed();
    c.i[0] = sub;
    fill(&mut c);
    if let Some(res) = try_rust_op(op, &mut c) {
        let st = match res {
            Ok(()) => SiftStatus::Ok,
            Err(e) => {
                let st = e.status();
                let msg = e.to_string();
                // SAFETY: `err` is valid or null.
                unsafe { crate::r3_bm25_ffi::host::set_err(err, st, &msg) };
                st
            }
        };
        return (st, c);
    }
    // SAFETY: `sift_bm25_pg_op` wraps every PG call in `SIFT_HOST_TRY`.
    let st = unsafe { sift_bm25_pg_op(op, &raw mut c, err) };
    (st, c)
}

/// Unified C -> Rust entrypoint for BM25 Slice B non-SQL trampolines.
///
/// # Safety
/// `c` and `err` must be valid pointers per caller contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_pg_entry(
    id: i32,
    c: *mut Bm25PgCall,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides a valid `Bm25PgCall` pointer.
        let call = unsafe { &mut *c };
        match id {
            // Wbuf & Wread entrypoints (1..39)
            1..=39 => wbuf::dispatch_entry(id, call),
            // Maint & Step entrypoints (40..69)
            40..=69 => maint::dispatch_entry(id, call),
            // Planner entrypoints (70..99)
            70..=99 => plan::dispatch_entry(id, call),
            // Seg SQL & Test entrypoints (100..129)
            100..=129 => seg_sql::dispatch_entry(id, call),
            _ => Err(SiftError::Invariant {
                msg: format!("unknown bm25_pg_entry id {id}"),
            }),
        }
    })
}

/// Unified C -> Rust entrypoint for BM25 Slice B SQL (`PG_FUNCTION_INFO_V1`) trampolines.
///
/// # Safety
/// `fcinfo`, `out`, `isnull`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_sql_entry(
    id: i32,
    fcinfo: *mut c_void,
    out: *mut u64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out` and `isnull` are valid writable pointers.
        let (o, n) = unsafe { (&mut *out, &mut *isnull) };
        *o = 0;
        *n = false;
        match id {
            1 => wread::sql_test_wbuf_walk_calls(fcinfo, o),
            2 => step::sql_test_merge_work(fcinfo, o),
            3 => step::sql_test_merge_claim(fcinfo, o),
            4 => seg_sql::sql_sift_segments(fcinfo),
            5 => seg_sql::sql_sift_index_info(fcinfo, o),
            6 => seg_sql::sql_sift_worker_state_dir(fcinfo, o, n),
            7 => seg_sql::sql_sift_worker_history_dir(fcinfo, o, n),
            8 => seg_sql::sql_sift_segment_postings(fcinfo),
            9 => seg_sql::sql_sift_verify(fcinfo, o),
            10 => seg_sql::sql_test_wbuf_legacy_summary(fcinfo, o),
            11 => seg_test::sql_test_postings(fcinfo),
            12 => seg_test::sql_test_segment_parts(fcinfo),
            13 => seg_test::sql_test_attr_dump(fcinfo),
            14 => seg_test::sql_test_segment_formats(fcinfo),
            15 => seg_test::sql_test_bm25_upgrade_format(fcinfo, o),
            16 => seg_test::sql_test_blob_op(0, fcinfo, o, n),
            17 => seg_test::sql_test_blob_op(1, fcinfo, o, n),
            18 => seg_test::sql_test_blob_op(2, fcinfo, o, n),
            19 => seg_test::sql_test_posblk(fcinfo, o),
            20 => seg_test::sql_test_bridge_search(fcinfo),
            21 => seg_test::sql_test_read_stats(fcinfo),
            22 => seg_test::sql_test_wbuf_reads(fcinfo, o),
            23 => seg_test::sql_test_bm25_wbuf_seal(fcinfo, o),
            _ => Err(SiftError::Invariant {
                msg: format!("unknown bm25_sql_entry id {id}"),
            }),
        }
    })
}
