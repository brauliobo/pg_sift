//! Live C-ABI FFI bridge for Format 1 ANALYZE, TID fetch, latest TID,
//! index-delete, and index-build HOT chain state machines.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_table_f1::scan_engine::{
    F1IndexDelItem, F1ScanEngine, run_build_chain, run_fetch_visible, run_get_latest_tid,
    run_index_delete_tuples,
};

use super::f1_scan_ffi::{
    CF1IndexDelItem, CF1ScanIo, OP_BUILD_CHAIN_EVAL, OP_BUILD_CHAIN_ROOT, OP_FETCH_VIS_STEP,
    OP_INDEX_DEL_CHECK, OP_LATEST_TID_STEP, PgF1ScanHost, call_io,
};
use crate::ffi_guard;
use crate::guard::opt_slice_mut;

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_analyze_blk(
    rs: *mut c_void,
    scan: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rs` is a valid `F1ScanEngine`.
        let eng = unsafe { &mut *rs.cast::<F1ScanEngine>() };
        let mut host = PgF1ScanHost {
            scan,
            slot: ptr::null_mut(),
            extra: ptr::null_mut(),
        };
        eng.analyze_next_block(&mut host)
    })
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_scan_analyze_tup(
    rs: *mut c_void,
    scan: *mut c_void,
    slot: *mut c_void,
    liverows: *mut f64,
    deadrows: *mut f64,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `rs`, `liverows`, `deadrows`, `found_out` are valid pointers.
        let (eng, lv, dd) = unsafe {
            (
                &mut *rs.cast::<F1ScanEngine>(),
                &mut *liverows,
                &mut *deadrows,
            )
        };
        let mut host = PgF1ScanHost {
            scan,
            slot,
            extra: ptr::null_mut(),
        };
        let found = eng.analyze_next_tuple(&mut host, lv, dd)?;
        // SAFETY: caller provides writable `found_out`.
        unsafe { *found_out = found };
        Ok(())
    })
}

/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_fetch_visible(
    ctx: *mut c_void,
    start_key: u64,
    chain: bool,
    found_out: *mut bool,
    all_dead_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (found, dead) = run_fetch_visible::<SiftError>(start_key, chain, |cur, ch| {
            let mut io = CF1ScanIo {
                a: cur,
                b1: ch,
                ..Default::default()
            };
            call_io(ctx, OP_FETCH_VIS_STEP, &mut io)?;
            Ok((io.b0, io.b1, (io.b != 0).then_some(io.b)))
        })?;
        // SAFETY: caller provides writable `found_out` and optional `all_dead_out`.
        unsafe {
            *found_out = found;
            if !all_dead_out.is_null() {
                *all_dead_out = dead;
            }
        }
        Ok(())
    })
}

/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_f1_latest_tid(
    ctx: *mut c_void,
    key: u64,
    out_key: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let latest = run_get_latest_tid::<SiftError>(key, |cur| {
            let mut io = CF1ScanIo {
                a: cur,
                ..Default::default()
            };
            call_io(ctx, OP_LATEST_TID_STEP, &mut io)?;
            Ok(io.b0.then_some(io.b))
        })?;
        // SAFETY: caller provides writable `out_key`.
        unsafe { *out_key = latest };
        Ok(())
    })
}

/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_index_delete_tuples(
    ctx: *mut c_void,
    bottomup: bool,
    bottomup_freespace: c_int,
    items: *mut CF1IndexDelItem,
    nitems: c_int,
    final_out: *mut c_int,
    horizon_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides `nitems` writable `CF1IndexDelItem` entries.
        let slice = unsafe { opt_slice_mut(items, nitems.max(0) as usize) };
        let mut vec: Vec<F1IndexDelItem> = slice
            .iter()
            .map(|d| F1IndexDelItem {
                key: d.key,
                id: d.id,
                freespace: d.freespace,
                knowndeletable: d.knowndeletable,
            })
            .collect();
        let (final_n, horizon) = run_index_delete_tuples::<SiftError>(
            bottomup,
            bottomup_freespace,
            &mut vec,
            |key, bu| {
                let mut io = CF1ScanIo {
                    a: key,
                    b1: bu,
                    ..Default::default()
                };
                call_io(ctx, OP_INDEX_DEL_CHECK, &mut io)?;
                Ok((io.b0, io.u0))
            },
        )?;
        for (dst, src) in slice.iter_mut().zip(&vec) {
            dst.key = src.key;
            dst.id = src.id;
            dst.freespace = src.freespace;
            dst.knowndeletable = src.knowndeletable;
        }
        // SAFETY: caller provides writable `final_out` and `horizon_out`.
        unsafe {
            *final_out = final_n as c_int;
            *horizon_out = horizon;
        }
        Ok(())
    })
}

/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_build_chain(
    ctx: *mut c_void,
    start_key: u64,
    kind_out: *mut c_int,
    root_out: *mut u64,
    last_out: *mut u64,
    verdict_out: *mut c_int,
    broken_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (kind, root, last, verdict, broken) = run_build_chain::<SiftError>(
            start_key,
            |k| {
                let mut io = CF1ScanIo {
                    a: k,
                    ..Default::default()
                };
                call_io(ctx, OP_BUILD_CHAIN_ROOT, &mut io)?;
                if io.i0 == 0 {
                    Ok(Ok(None))
                } else if io.i0 == 1 {
                    Ok(Err(()))
                } else {
                    Ok(Ok(Some(io.b)))
                }
            },
            |k, is_first| {
                let mut io = CF1ScanIo {
                    a: k,
                    b1: is_first,
                    ..Default::default()
                };
                call_io(ctx, OP_BUILD_CHAIN_EVAL, &mut io)?;
                Ok((io.i0, io.b0.then_some(io.b)))
            },
        )?;
        // SAFETY: caller provides writable output pointers.
        unsafe {
            *kind_out = kind;
            *root_out = root;
            *last_out = last;
            *verdict_out = verdict;
            *broken_out = broken;
        }
        Ok(())
    })
}
