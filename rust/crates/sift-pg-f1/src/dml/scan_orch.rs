//! Direct Rust orchestration and C-ABI entrypoints for Format 1 table scans
//! and group scans (`sift_tbl_scan_*`, `sift_tbl_gscan_*`, `sift_tbl_tuple_*`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::dml::fetch::{sift_rs_f1_latest_tid, sift_rs_f1_scan_analyze_tup};
use crate::dml::promote_gscan::sift_rs_f1_gnav_step;
use crate::dml::scan::{
    sift_rs_f1_scan_getnextslot, sift_rs_f1_scan_sample_blk, sift_rs_f1_scan_sample_tup,
    sift_rs_f1_scan_set_tidrange,
};
use crate::guard::host_try;
use crate::table::common::{rs_out, tbl_pg_val, tbl_pg_void};
use crate::table::f2::api_dml_scan::item_ptr_bound_pack;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF1ScanHostOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub u64_0: u64,
    pub i0: c_int,
    pub b0: bool,
    pub _pad: [u8; 3],
}

impl Default for CF1ScanHostOp {
    fn default() -> Self {
        Self {
            p0: ptr::null_mut(),
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            u64_0: 0,
            i0: 0,
            b0: false,
            _pad: [0; 3],
        }
    }
}

use crate::dml::gscan_exec::{GscanState, gscan_rel_nav_rs};
use crate::dml::leaf::Q_F1_SCAN_FIELDS;
use crate::dml::scan_io::scan_host_op_impl;
use crate::table::f2::leaf::tbl_q_ptr;

#[inline]
fn scan_rel_rs(scan: *mut c_void) -> (*mut c_void, *mut c_void) {
    (
        tbl_q_ptr(Q_F1_SCAN_FIELDS, scan.cast(), ptr::null(), 7),
        tbl_q_ptr(Q_F1_SCAN_FIELDS, scan.cast(), ptr::null(), 4),
    )
}

#[inline]
fn scan_host_op(op: c_int, io: &mut CF1ScanHostOp) -> Result<(), SiftError> {
    scan_host_op_impl(op, io)
}

/* ---- SiftTblGroupScan navigation ---- */

/// Direct C-ABI entrypoint `sift_tbl_gscan_seek_end`.
///
/// # Safety
/// `g` must be a valid `SiftTblGroupScan`.
pub(crate) unsafe fn sift_tbl_gscan_seek_end(g: *mut GscanState) {
    // SAFETY: reads `g->rel` and `g->nav`, then invokes Rust navigator inside `SiftFfiFrame`.
    unsafe {
        let (rel, nav) = gscan_rel_nav_rs(g);
        let _ = rs_out(rel, false, |out, eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_f1_gnav_step(nav, g, 0, ptr::null_mut(), out)
            })
        });
    }
}

/// Direct C-ABI entrypoint `sift_tbl_gscan_next`.
///
/// # Safety
/// `g` and `rv` must be valid pointers.
pub(crate) unsafe fn sift_tbl_gscan_next(g: *mut GscanState, rv: *mut c_void) -> bool {
    // SAFETY: invokes Rust navigator inside `SiftFfiFrame`.
    unsafe {
        let (rel, nav) = gscan_rel_nav_rs(g);
        rs_out(rel, false, |out, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_f1_gnav_step(nav, g, 1, rv, out))
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_gscan_prev`.
///
/// # Safety
/// `g` and `rv` must be valid pointers.
pub(crate) unsafe fn sift_tbl_gscan_prev(g: *mut GscanState, rv: *mut c_void) -> bool {
    // SAFETY: invokes Rust navigator inside `SiftFfiFrame`.
    unsafe {
        let (rel, nav) = gscan_rel_nav_rs(g);
        rs_out(rel, false, |out, eb| {
            sift_pg_base::guard::run_ffi(eb, || sift_rs_f1_gnav_step(nav, g, 2, rv, out))
        })
    }
}

/* ---- F1 TableScanDesc entrypoints ---- */

/// Direct C-ABI entrypoint `sift_tbl_scan_set_tidrange`.
///
/// # Safety
/// `scan`, `mintid`, and `maxtid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_set_tidrange(
    scan: *mut c_void,
    mintid: *const CItemPointerData,
    maxtid: *const CItemPointerData,
) {
    // SAFETY: extracts `s->rs` and sets tid range in Rust.
    unsafe {
        let (_rel, rs) = scan_rel_rs(scan);
        sift_rs_f1_scan_set_tidrange(
            rs,
            item_ptr_bound_pack(*mintid),
            item_ptr_bound_pack(*maxtid),
        );
    }
}

/// Direct C-ABI entrypoint `sift_tbl_scan_getnextslot`.
///
/// # Safety
/// `scan` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_getnextslot(
    scan: *mut c_void,
    direction: c_int,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: pushes errctx via host op, invokes Rust scan engine, pops errctx.
    unsafe {
        let (rel, rs) = scan_rel_rs(scan);
        tbl_pg_val(rel.cast(), || {
            let mut io = CF1ScanHostOp {
                p0: scan,
                p1: slot.cast(),
                ..Default::default()
            };
            scan_host_op(1, &mut io)?;
            let mut found = false;
            let res = sift_rs_f1_scan_getnextslot(rs, scan, slot, direction > 0, &mut found);
            let mut pop = CF1ScanHostOp {
                p0: io.p2,
                ..Default::default()
            };
            let _ = scan_host_op(2, &mut pop);
            res?;
            Ok(found)
        })
    }
}

unsafe fn run_with_scan_ctx(
    scan: *mut c_void,
    enter_op: c_int,
    leave_op: c_int,
    restore_cxt: bool,
    f: impl FnOnce(*mut c_void, *mut bool, *mut SiftErrBuf) -> SiftStatus,
) -> bool {
    // SAFETY: fetches scan metadata, pushes host guard, invokes callback, pops guard.
    unsafe {
        let (rel, rs) = scan_rel_rs(scan);
        tbl_pg_val(rel.cast(), || {
            let mut io = CF1ScanHostOp {
                p0: scan,
                ..Default::default()
            };
            scan_host_op(enter_op, &mut io)?;
            let mut found = false;
            let res = host_try(|eb| f(rs, &mut found, eb));
            let mut pop = CF1ScanHostOp {
                p0: if restore_cxt { io.p1 } else { io.p2 },
                p1: if restore_cxt { io.p2 } else { ptr::null_mut() },
                ..Default::default()
            };
            let _ = scan_host_op(leave_op, &mut pop);
            res?;
            Ok(found)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_scan_sample_next_block`.
///
/// # Safety
/// `scan` and `scanstate` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_block(
    scan: *mut c_void,
    scanstate: *mut c_void,
) -> bool {
    // SAFETY: switches to rowcxt and pushes errctx, runs Rust sampler, restores both.
    unsafe {
        run_with_scan_ctx(scan, 3, 4, true, |rs, found, eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_f1_scan_sample_blk(rs, scan, scanstate, found)
            })
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_scan_sample_next_tuple`.
///
/// # Safety
/// `scan`, `scanstate`, and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_tuple(
    scan: *mut c_void,
    scanstate: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let (rel, rs) = scan_rel_rs(scan);
        rs_out(rel.cast(), false, |out, eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_f1_scan_sample_tup(rs, scan, scanstate, slot, out)
            })
        })
    }
}

/// Normalized C-ABI target for PG17/18/19 `sift_tbl_scan_analyze_next_tuple`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_analyze_next_tuple_rs(
    scan: *mut c_void,
    liverows: *mut f64,
    deadrows: *mut f64,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: pushes errctx, invokes Rust analyze tuple step, pops errctx.
    unsafe {
        run_with_scan_ctx(scan, 5, 2, false, |rs, found, eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                sift_rs_f1_scan_analyze_tup(rs, scan, slot, liverows, deadrows, found)
            })
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_tuple_get_latest_tid`.
///
/// # Safety
/// `scan` and `tid` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_get_latest_tid(
    scan: *mut c_void,
    tid: *mut CItemPointerData,
) {
    // SAFETY: invokes Rust latest-TID walker inside `SiftFfiFrame`.
    unsafe {
        let (rel, _rs) = scan_rel_rs(scan);
        tbl_pg_void(rel.cast(), || {
            let mut io = CF1ScanHostOp {
                p0: scan,
                u64_0: item_ptr_bound_pack(*tid),
                ..Default::default()
            };
            scan_host_op(6, &mut io)?;
            let mut out = io.u64_0;
            sift_rs_f1_latest_tid(io.p1, out, &mut out)?;
            let mut set_io = CF1ScanHostOp {
                p0: tid.cast(),
                p1: io.p1,
                u64_0: out,
                ..Default::default()
            };
            scan_host_op(7, &mut set_io)?;
            Ok(())
        });
    }
}
