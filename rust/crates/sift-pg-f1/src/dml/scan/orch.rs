use crate::dml::leaf::key_tid;
use crate::dml::open_table::F1Table;
use crate::dml::scan::SiftTblScan;
use crate::table::common::{tbl_pg_val, tbl_pg_void};
use crate::table::f2::api_dml_scan::item_ptr_bound_pack;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostSlot;
use sift_abi::ffi::CItemPointerData;
use sift_pg_sys::pg::TupleTableSlot;
/* ---- F1 TableScanDesc entrypoints ---- */
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_set_tidrange(
    scan: *mut sift_abi::handles::SiftAggScan,
    mintid: *const CItemPointerData,
    maxtid: *const CItemPointerData,
) {
    // SAFETY: PostgreSQL passes a live scan and both TID bounds.
    unsafe {
        if let Some(eng) = SiftTblScan::from_raw(scan).engine_mut() {
            eng.set_tidrange(item_ptr_bound_pack(*mintid), item_ptr_bound_pack(*maxtid));
        }
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_getnextslot(
    scan: *mut sift_abi::handles::SiftAggScan,
    direction: c_int,
    slot: *mut HostSlot,
) -> bool {
    // SAFETY: PostgreSQL passes a live scan and slot.
    unsafe {
        let s = SiftTblScan::from_raw(scan);
        let rel = s.rel();
        tbl_pg_val(rel, || {
            s.desc = (*slot.cast::<TupleTableSlot>()).tts_tupleDescriptor.cast();
            s.in_context(|s| s.run_engine(slot, ptr::null_mut(), |eng, host| eng.getnextslot(host, direction > 0)))
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_block(
    scan: *mut sift_abi::handles::SiftAggScan,
    scanstate: *mut sift_pg_base::sys::pg::SampleScanState,
) -> bool {
    // SAFETY: PostgreSQL passes a live scan and sample scan state.
    unsafe {
        let s = SiftTblScan::from_raw(scan);
        let rel = s.rel();
        tbl_pg_val(rel, || {
            s.in_context(|s| {
                let _in_row_context = sift_pg_base::pg::PgMcxtGuard::switch(s.rowcxt);
                s.run_engine(ptr::null_mut(), scanstate.cast(), |eng, host| eng.sample_next_block(host))
            })
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_scan_sample_next_tuple(
    scan: *mut sift_abi::handles::SiftAggScan,
    scanstate: *mut sift_pg_base::sys::pg::SampleScanState,
    slot: *mut HostSlot,
) -> bool {
    // SAFETY: PostgreSQL passes a live scan, sample scan state, and slot.
    unsafe {
        let s = SiftTblScan::from_raw(scan);
        let rel = s.rel();
        tbl_pg_val(rel, || s.run_engine(slot, scanstate.cast(), |eng, host| eng.sample_next_tuple(host)))
    }
}
pub unsafe extern "C" fn sift_tbl_scan_analyze_next_tuple_rs(
    scan: *mut sift_abi::handles::SiftAggScan,
    liverows: *mut f64,
    deadrows: *mut f64,
    slot: *mut HostSlot,
) -> bool {
    // SAFETY: PostgreSQL passes a live scan, row counters, and slot.
    unsafe {
        let s = SiftTblScan::from_raw(scan);
        let rel = s.rel();
        tbl_pg_val(rel, || {
            s.in_context(|s| {
                s.run_engine(slot, ptr::null_mut(), |eng, host| {
                    eng.analyze_next_tuple(host, &mut *liverows, &mut *deadrows)
                })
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
        let s = SiftTblScan::from_raw(scan);
        let (rel, snap) = (s.rel(), s.snapshot());
        tbl_pg_void(rel, || {
            let mut table = F1Table::open(&*rel)?;
            table.sync()?;
            *tid = key_tid(table.latest_version(&*snap, item_ptr_bound_pack(*tid))?);
            Ok(())
        });
    }
}
