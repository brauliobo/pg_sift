use crate::dml::c_prims::{rd_at, scan_off, wr_at};
use crate::dml::leaf::Q_F1_SCAN_FIELDS;
use crate::dml::leaf::key_tid;
use crate::dml::open_table::{F1Table, in_context};
use crate::dml::scan::{
    sift_rs_f1_scan_analyze_tup, sift_rs_f1_scan_getnextslot, sift_rs_f1_scan_sample_blk, sift_rs_f1_scan_sample_tup,
    sift_rs_f1_scan_set_tidrange,
};
use crate::table::common::{rs_out, tbl_pg_val, tbl_pg_void};
use crate::table::f2::api_dml_scan::item_ptr_bound_pack;
use crate::table::f2::leaf::tbl_q_ptr;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostRel, HostSnap};
#[inline]
fn scan_rel_rs(scan: *mut sift_abi::HostIndexScan) -> (*mut c_void, *mut c_void) {
    (tbl_q_ptr(Q_F1_SCAN_FIELDS, scan.cast(), ptr::null(), 7), tbl_q_ptr(Q_F1_SCAN_FIELDS, scan.cast(), ptr::null(), 4))
}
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
            let desc: *mut c_void = rd_at(slot, scan_off::SLOT_DESC);
            wr_at(scan, scan_off::scan(scan_off::SCAN_DESC), desc);
            in_context(&*rel.cast(), || {
                let mut found = false;
                sift_rs_f1_scan_getnextslot(rs.cast(), scan.cast(), slot, direction > 0, &mut found)?;
                Ok(found)
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_block(
    scan: *mut sift_abi::handles::SiftAggScan,
    scanstate: *mut sift_pg_base::sys::pg::SampleScanState,
) -> bool {
    unsafe {
        let (rel, rs) = scan_rel_rs(scan.cast());
        tbl_pg_val(rel.cast(), || {
            in_context(&*rel.cast(), || {
                let row_context: *mut c_void = rd_at(scan, scan_off::scan(scan_off::SCAN_ROWCXT));
                let _in_row_context = sift_pg_base::pg::PgMcxtGuard::switch(row_context.cast());
                let mut found = false;
                sift_rs_f1_scan_sample_blk(rs.cast(), scan.cast(), scanstate.cast(), &mut found)?;
                Ok(found)
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_tuple(
    scan: *mut sift_abi::handles::SiftAggScan,
    scanstate: *mut sift_pg_base::sys::pg::SampleScanState,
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
        let (rel, rs) = scan_rel_rs(scan.cast());
        tbl_pg_val(rel.cast(), || {
            in_context(&*rel.cast(), || {
                let mut found = false;
                sift_rs_f1_scan_analyze_tup(rs.cast(), scan.cast(), slot, liverows, deadrows, &mut found)?;
                Ok(found)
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
