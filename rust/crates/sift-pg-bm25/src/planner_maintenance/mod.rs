//! PostgreSQL planner hooks, write buffers and segment maintenance.

macro_rules! host_status {
    ($func:path $(, $arg:expr)* $(,)?) => {{
        #[allow(unused_unsafe)]
        let __r = unsafe { sift_pg_base::host_result!(($func)($($arg),*)) };
        __r
    }};
}

macro_rules! pg_function {
    ($name:ident($($arg:ident: $ty:ty),*) -> $out:ty => $expr:expr) => {
        #[inline]
        #[allow(unused_unsafe)]
        pub(crate) fn $name($($arg: $ty),*) -> Result<$out, sift_host::SiftError> {
            super::pg_syms::pg_try(|| unsafe { $expr })
        }
    };
}

pub mod exports;
pub mod exports_plan;
pub mod hook_callbacks;
pub mod hook_dispatch;
pub mod maint;
pub mod maintenance_ops;
pub mod pg_syms;
pub mod plan;
pub mod plan_ast;
pub mod plan_attr;
pub mod plan_build;
pub mod plan_match;
pub mod plan_path;
pub mod planner_costs;
pub mod planner_ops;
pub mod seg_sql;
#[cfg(feature = "testing")]
pub mod seg_test;
pub mod seg_verify;
#[cfg(feature = "testing")]
pub mod segment_diagnostics;
pub mod sql_workers;
pub mod step;
pub mod wbuf;
pub mod wbuf_open;
pub mod wbuf_stage;
pub mod wread;
pub mod write_buffer_ops;

use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
/// Generic column datum kind codes for `pg_emit_row` / `pg_result_row`.
pub(crate) const COL_I64: u8 = 0;
pub(crate) const COL_I32: u8 = 1;
pub(crate) const COL_BOOL: u8 = 2;
pub(crate) const COL_F64: u8 = 3;
pub(crate) const COL_CSTR: u8 = 4;
pub(crate) const COL_TS: u8 = 5;
#[cfg(feature = "testing")]
pub(crate) const COL_RAW: u8 = 6;
#[cfg(feature = "testing")]
pub(crate) const COL_F32: u8 = 7;

mod host;
unsafe extern "C" {
    fn bm25_pg_row(
        fcinfo: *mut sift_abi::HostCallInfo,
        kinds: *const u8,
        values: *const u64,
        nulls: *const bool,
        count: i32,
        result: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(crate) fn pg_emit_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    kinds: &[u8],
    vals: &[u64],
    nulls: &[bool],
) -> Result<(), SiftError> {
    host_status!(
        bm25_pg_row,
        fcinfo,
        kinds.as_ptr(),
        vals.as_ptr(),
        nulls.as_ptr(),
        kinds.len() as i32,
        ptr::null_mut()
    )
}

pub(crate) fn pg_result_row(
    fcinfo: *mut sift_abi::HostCallInfo,
    kinds: &[u8],
    vals: &[u64],
    nulls: &[bool],
) -> Result<u64, SiftError> {
    let mut out = 0;
    host_status!(
        bm25_pg_row,
        fcinfo,
        kinds.as_ptr(),
        vals.as_ptr(),
        nulls.as_ptr(),
        kinds.len() as i32,
        &mut out
    )?;
    Ok(out)
}

/// Unified C -> Rust entrypoint for BM25 SQL (`PG_FUNCTION_INFO_V1`) trampolines.
///
/// # Safety
/// `fcinfo`, `out`, `isnull`, and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25_sql_entry(
    id: i32,
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut u64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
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
            #[cfg(feature = "testing")]
            11 => seg_test::sql_test_postings(fcinfo),
            #[cfg(feature = "testing")]
            12 => seg_test::sql_test_segment_parts(fcinfo),
            #[cfg(feature = "testing")]
            13 => seg_test::sql_test_attr_dump(fcinfo),
            #[cfg(feature = "testing")]
            14 => seg_test::sql_test_segment_formats(fcinfo),
            #[cfg(feature = "testing")]
            15 => seg_test::sql_test_bm25_upgrade_format(fcinfo, o),
            #[cfg(feature = "testing")]
            16 => seg_test::sql_test_blob_op(0, fcinfo, o, n),
            #[cfg(feature = "testing")]
            17 => seg_test::sql_test_blob_op(1, fcinfo, o, n),
            #[cfg(feature = "testing")]
            18 => seg_test::sql_test_blob_op(2, fcinfo, o, n),
            #[cfg(feature = "testing")]
            19 => seg_test::sql_test_posblk(fcinfo, o),
            #[cfg(feature = "testing")]
            20 => seg_test::sql_test_bridge_search(fcinfo),
            #[cfg(feature = "testing")]
            21 => seg_test::sql_test_read_stats(fcinfo),
            #[cfg(feature = "testing")]
            22 => seg_test::sql_test_wbuf_reads(fcinfo, o),
            #[cfg(feature = "testing")]
            23 => seg_test::sql_test_bm25_wbuf_seal(fcinfo, o),
            _ => Err(SiftError::Invariant {
                msg: format!("unknown bm25_sql_entry id {id}"),
            }),
        }
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}
