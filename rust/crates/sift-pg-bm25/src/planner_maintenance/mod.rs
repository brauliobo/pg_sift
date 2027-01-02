macro_rules! host_status {
    ($func:path $(, $arg:expr)* $(,)?) => {
        sift_pg_base::host_result!(($func)($($arg),*))
    };
}
macro_rules! pg_function {
    (safe $name:ident$(<$($lt:lifetime),+>)?($($arg:ident: $ty:ty),*) -> $out:ty => $expr:expr) => {
        #[inline]
        pub(crate) fn $name$(<$($lt),+>)?($($arg: $ty),*) -> Result<$out, sift_host::SiftError> {
            crate::planner_maintenance::pg_syms::pg_try(|| $expr)
        }
    };
    ($name:ident$(<$($lt:lifetime),+>)?($($arg:ident: $ty:ty),*) -> $out:ty => $expr:expr) => {
        #[inline]
        pub(crate) fn $name$(<$($lt),+>)?($($arg: $ty),*) -> Result<$out, sift_host::SiftError> {
            crate::planner_maintenance::pg_syms::pg_try(|| unsafe { $expr })
        }
    };
}
mod budget;
pub(crate) use budget::Budget;
mod custom_pg;
#[cfg(feature = "testing")]
pub(crate) use host::watch_memory;
mod directory;
pub mod exports;
pub mod exports_plan;
pub mod hook_callbacks;
pub mod hook_dispatch;
mod host;
pub mod maint;
pub(crate) mod merge_ranges;
mod open_segment;
pub mod pg_syms;
pub mod plan;
pub mod plan_match;
pub mod planner;
pub mod planner_costs;
mod promotion;
mod run_step;
pub mod seg_sql;
#[cfg(feature = "testing")]
pub mod seg_test;
pub mod seg_verify;
#[cfg(feature = "testing")]
pub mod segment_diagnostics;
mod sql_open;
mod sql_row;
pub mod step;
pub mod wbuf;
pub mod wbuf_open;
pub mod wbuf_stage;
pub mod wread;
pub mod write_buffer;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

/// Runs a function of SQL. `None` is null; a function that returns a set has put its rows before.
fn sql_function(id: i32, call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    match id {
        1 => wread::walk_calls(call),
        4 => seg_sql::segments(call),
        5 => seg_sql::index_info(call),
        6 => seg_sql::worker_state(call),
        7 => seg_sql::worker_history(call),
        8 => seg_sql::segment_postings(call),
        10 => seg_verify::test_legacy_summary(call),
        #[cfg(feature = "testing")]
        _ => test_function(id, call),
        #[cfg(not(feature = "testing"))]
        _ => Err(SiftError::invariant(format!("unknown function {id} of the text index"))),
    }
}

#[cfg(feature = "testing")]
fn test_function(id: i32, call: &HostCallInfo) -> Result<Option<u64>, SiftError> {
    match id {
        2 => step::merge_work(call),
        3 => step::merge_claim(call),
        11 => seg_test::postings(call),
        12 => seg_test::segment_parts(call),
        13 => seg_test::attributes(call),
        14 => seg_test::segment_formats(call),
        15 => seg_test::upgrade_format(call),
        16 => seg_test::check_blob(call),
        17 => seg_test::term_blob(call),
        18 => seg_test::walk_blob(call),
        19 => segment_diagnostics::position_blocks(call),
        20 => segment_diagnostics::bridge_search(call),
        21 => segment_diagnostics::read_stats(call),
        22 => segment_diagnostics::buffer_reads(call),
        23 => segment_diagnostics::seal_buffer(call),
        _ => Err(SiftError::invariant(format!("unknown function {id} of the text index"))),
    }
}

/// # Safety
/// `call` must be the running call, and the other pointers valid.
pub unsafe extern "C" fn sift_rs_bm25_sql_entry(
    id: i32,
    call: *mut HostCallInfo,
    out: *mut u64,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: the caller's.
    unsafe {
        crate::guard::run_ffi(err, || {
            let returned = sql_function(id, &*call)?;
            (*out, *isnull) = (returned.unwrap_or(0), returned.is_none());
            Ok(())
        })
    }
}
