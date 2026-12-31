use crate::dml::c_prims::{rd_at, scan_off};
use crate::dml::leaf::key_tid;
use crate::dml::open_table::F1Table;
use crate::dml::scan::{
    sift_rs_f1_scan_analyze_tup, sift_rs_f1_scan_getnextslot, sift_rs_f1_scan_sample_blk, sift_rs_f1_scan_sample_tup,
    sift_rs_f1_scan_set_tidrange,
};
use crate::table::common::{rs_out, tbl_pg_val, tbl_pg_void};
use crate::table::f2::api_dml_scan::item_ptr_bound_pack;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::host_result;
#[derive(Copy, Clone, Debug)]
pub struct CF1ScanHostOp {
    pub p0: *mut c_void,
    pub p1: *mut c_void,
    pub p2: *mut c_void,
    pub i0: c_int,
    pub b0: bool,
    pub _pad: [u8; 3],
}
impl Default for CF1ScanHostOp {
    fn default() -> Self {
        Self { p0: ptr::null_mut(), p1: ptr::null_mut(), p2: ptr::null_mut(), i0: 0, b0: false, _pad: [0; 3] }
    }
}
use crate::dml::leaf::Q_F1_SCAN_FIELDS;
use crate::dml::scan::io::scan_host_op_impl;
use crate::table::f2::leaf::tbl_q_ptr;
#[inline]
fn scan_rel_rs(scan: *mut sift_abi::HostIndexScan) -> (*mut c_void, *mut c_void) {
    (tbl_q_ptr(Q_F1_SCAN_FIELDS, scan.cast(), ptr::null(), 7), tbl_q_ptr(Q_F1_SCAN_FIELDS, scan.cast(), ptr::null(), 4))
}
use self::scan_host_op_impl as scan_host_op;
/* ---- F1 TableScanDesc entrypoints ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_set_tidrange(
    scan: *mut sift_abi::handles::SiftAggScan,
    mintid: *const CItemPointerData,
    maxtid: *const CItemPointerData,
) {
    unsafe {
        let (_rel, rs) = scan_rel_rs(scan.cast());
        sift_rs_f1_scan_set_tidrange(rs.cast(), item_ptr_bound_pack(*mintid), item_ptr_bound_pack(*maxtid));
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_getnextslot(
    scan: *mut sift_abi::handles::SiftAggScan,
    direction: c_int,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        let (rel, rs) = scan_rel_rs(scan.cast());
        tbl_pg_val(rel.cast(), || {
            let mut io = CF1ScanHostOp { p0: scan.cast(), p1: slot.cast(), ..Default::default() };
            scan_host_op(1, &mut io)?;
            let mut found = false;
            let res = sift_rs_f1_scan_getnextslot(rs.cast(), scan.cast(), slot, direction > 0, &mut found);
            let mut pop = CF1ScanHostOp { p0: io.p2, ..Default::default() };
            let _ = scan_host_op(2, &mut pop);
            res?;
            Ok(found)
        })
    }
}
unsafe fn run_with_scan_ctx(
    scan: *mut sift_abi::HostIndexScan,
    enter_op: c_int,
    leave_op: c_int,
    restore_cxt: bool,
    f: impl FnOnce(*mut c_void, *mut bool, &mut SiftErrBuf) -> SiftStatus,
) -> bool {
    unsafe {
        let (rel, rs) = scan_rel_rs(scan);
        tbl_pg_val(rel.cast(), || {
            let mut io = CF1ScanHostOp { p0: scan.cast(), ..Default::default() };
            scan_host_op(enter_op, &mut io)?;
            let _mcxt = restore_cxt.then(|| sift_pg_base::pg::PgMcxtGuard::switch(io.p1.cast()));
            let mut found = false;
            let res = host_result!(f(rs, &mut found));
            let mut pop = CF1ScanHostOp {
                p0: if restore_cxt { ptr::null_mut() } else { io.p2 },
                p1: if restore_cxt { io.p2 } else { ptr::null_mut() },
                ..Default::default()
            };
            let _ = scan_host_op(leave_op, &mut pop);
            drop(_mcxt);
            res?;
            Ok(found)
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_block(
    scan: *mut sift_abi::handles::SiftAggScan,
    scanstate: *mut sift_abi::handles::SampleScanState,
) -> bool {
    unsafe {
        run_with_scan_ctx(scan.cast(), 3, 4, true, |rs, found, eb| {
            crate::guard::run_ffi(eb, || sift_rs_f1_scan_sample_blk(rs.cast(), scan.cast(), scanstate.cast(), found))
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_tuple(
    scan: *mut sift_abi::handles::SiftAggScan,
    scanstate: *mut sift_abi::handles::SampleScanState,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        let (rel, rs) = scan_rel_rs(scan.cast());
        rs_out(rel.cast(), false, |out, eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_f1_scan_sample_tup(rs.cast(), scan.cast(), scanstate.cast(), slot, out)
            })
        })
    }
}
pub unsafe extern "C" fn sift_tbl_scan_analyze_next_tuple_rs(
    scan: *mut sift_abi::handles::SiftAggScan,
    liverows: *mut f64,
    deadrows: *mut f64,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        run_with_scan_ctx(scan.cast(), 5, 2, false, |rs, found, eb| {
            crate::guard::run_ffi(eb, || {
                sift_rs_f1_scan_analyze_tup(rs.cast(), scan.cast(), slot, liverows, deadrows, found)
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_tuple_get_latest_tid(
    scan: *mut sift_abi::handles::SiftAggScan,
    tid: *mut CItemPointerData,
) {
    // SAFETY: PostgreSQL passes a scan with its table and snapshot, and a row that may exist.
    unsafe {
        let (rel, snap): (*mut HostRel, *mut HostSnap) =
            (rd_at(scan, scan_off::BASE_RS_RD), rd_at(scan, scan_off::BASE_RS_SNAPSHOT));
        tbl_pg_void(rel, || {
            let mut table = F1Table::open(rel)?;
            table.sync()?;
            *tid = key_tid(table.latest_version(&*snap, item_ptr_bound_pack(*tid))?);
            Ok(())
        });
    }
}
