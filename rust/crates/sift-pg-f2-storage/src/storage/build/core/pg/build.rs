use crate::f2::manifest::mf::rt_edit::split_empty_inner;
use crate::f2::manifest::mf::rt_parts::new_gen_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::manifest::prog_vm_rt::sift_f2_progress_phase;
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::build::bl::sift_hot_chain_ends_try;
use crate::f2::storage::build::bl::{
    sift_bl_set_col_building, sift_bl_stats_monotonic, sift_bl_stats_on_error, sift_bl_stats_set,
};
use crate::f2::storage::build::core::CManifestEdit;
use crate::f2::storage::codec::p1::CF2Rel;
use crate::f2::storage::granule::part::write::sift_r3_part_write_rows;
use crate::f2::storage::l0::rowbuf::CRows;
use crate::f2::storage::root::dml::heap_probe::sift_heap_probe_ended;
use crate::f2::storage::root::rel::rel::sift_f2_rel;
use crate::guard::call_host;
pub use crate::storage::build::core::pg::ambuild::*;
pub use crate::storage::build::core::pg::sample::*;
pub use crate::storage::build::core::pg::stream::*;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CItemPointerData;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_host::SiftError;
use sift_pg_base::pg::externs::sift_tbl_is_table;
use sift_pg_base::pg::guard;

use sift_pg_sys::pg;
/* ---- `build_ffi/build/mod.rs` hooks ---- */
pub unsafe fn sift_r3_bld_f2_rel_try(index: &HostRel) -> *const CF2Rel {
    unsafe { sift_f2_rel(index.as_ptr()).cast() }
}
pub unsafe fn sift_r3_bld_manifest_commit_try(index: &HostRel, edit: *const CManifestEdit) -> Result<(), SiftError> {
    unsafe { manifest_commit_inner(index, &*edit.cast()).map(|_| ()) }
}
pub unsafe fn sift_r3_bld_manifest_new_gen_try(index: &HostRel, n: c_int) -> Result<u64, SiftError> {
    new_gen_inner(index, n as u32)
}
pub unsafe fn sift_r3_bld_manifest_split_empty_try(
    index: &HostRel,
    bounds: *const [u8; SIFT_BOUND_BYTES],
    nbounds: c_int,
) -> Result<u64, SiftError> {
    unsafe { split_empty_inner(index, sift_pg_base::guard::opt_slice(bounds, nbounds.max(0) as usize)) }
}
pub unsafe fn sift_r3_bld_part_write_rows_try(
    index: &HostRel,
    pid: u32,
    pgen: u64,
    level: u16,
    tier: c_int,
    rows: *const CRows,
    out: &mut CPartDesc,
) -> Result<(), SiftError> {
    unsafe {
        *out = sift_r3_part_write_rows(&*index, pid, pgen, level, tier, &*rows.cast(), None)?;
        Ok(())
    }
}
pub unsafe fn sift_r3_bld_f2_progress_phase(phase: c_int) {
    sift_f2_progress_phase(phase);
}
pub unsafe fn sift_r3_bld_read_ended_try(
    heap: &HostRel,
    at: CItemPointerData,
    xmin: &mut u32,
    cmin: &mut u32,
    del: &mut CPendDelRec,
    held_out: &mut bool,
) -> Result<(), SiftError> {
    *held_out = if guard(|| unsafe { sift_tbl_is_table(heap.as_ptr()) })? {
        guard(|| unsafe { sift_heap_probe_ended(heap, at.to_u64(), xmin, cmin, ptr::from_mut(del).cast()) })?
    } else {
        unsafe { read_ended_heap(heap, at, xmin, cmin, del) }?
    };
    Ok(())
}

/// Whether the dead version of a row of a heap at `at` was ended by a transaction that did not abort, and by whom.
unsafe fn read_ended_heap(
    heap: &HostRel,
    at: CItemPointerData,
    xmin: &mut u32,
    cmin: &mut u32,
    del: &mut CPendDelRec,
) -> Result<bool, SiftError> {
    unsafe {
        let buffer = guard(|| {
            let buffer = pg::ReadBuffer(heap.as_ptr().cast(), at.block());
            pg::LockBuffer(buffer, pg::BufferLockMode::BUFFER_LOCK_SHARE);
            buffer
        })?;
        let (mut first, mut last) = (ptr::null_mut(), ptr::null_mut());
        call_host(|err| sift_hot_chain_ends_try(pg::BufferGetPage(buffer), at.ip_posid, &mut first, &mut last, err))?;
        Ok(guard(|| {
            let mut held = !first.is_null()
                && u32::from((*last).t_infomask) & pg::HEAP_XMAX_INVALID as u32 == 0
                && !pg::HEAP_XMAX_IS_LOCKED_ONLY((*last).t_infomask);
            if held {
                *xmin = pg::HeapTupleHeaderGetXmin(first);
                let own = pg::TransactionIdIsCurrentTransactionId(*xmin);
                *cmin = if own { pg::HeapTupleHeaderGetCmin(first) } else { 0 };
                let xmax = pg::HeapTupleHeaderGetUpdateXid(last);
                held = xmax != 0 && !pg::TransactionIdDidAbort(xmax);
                let own = pg::TransactionIdIsCurrentTransactionId(xmax);
                let cmax = if own { pg::HeapTupleHeaderGetCmax(last) } else { 0 };
                *del = CPendDelRec { tid: at.to_u64(), xmax, cmax };
            }
            pg::UnlockReleaseBuffer(buffer);
            held
        })?)
    }
}

pub unsafe fn sift_r3_bld_derived_view_end(view: *mut c_void) {
    unsafe { (crate::host::bindings().preagg.sift_derived_list_view_end)(view.cast()) };
}
pub unsafe fn sift_r3_bld_stats_monotonic() {
    unsafe { sift_bl_stats_monotonic() };
}
pub unsafe fn sift_r3_bld_stats_set(
    stats: *const sift_abi::handles::SiftAggScanStats,
    ranges: i32,
    parts_written: i32,
    workers: i32,
) {
    unsafe { sift_bl_stats_set(stats, ranges, parts_written, workers) };
}
pub unsafe fn sift_r3_bld_stats_on_error() {
    unsafe { sift_bl_stats_on_error() };
}
pub unsafe fn sift_r3_bld_set_col_building(oid: u32) {
    unsafe {
        let _ = sift_bl_set_col_building(oid);
    }
}
/// What `CREATE INDEX` asks for.
#[derive(Copy, Clone, Debug)]
pub struct BuildInfo {
    pub is_unique: bool,
    pub is_concurrent: bool,
    pub workers: c_int,
}
pub unsafe fn sift_r3_bld_info_flags(info: *const sift_abi::PgIndexInfo) -> BuildInfo {
    let info = unsafe { &*info.cast::<sift_pg_sys::pg::IndexInfo>() };
    BuildInfo { is_unique: info.ii_Unique, is_concurrent: info.ii_Concurrent, workers: info.ii_ParallelWorkers }
}
pub unsafe fn sift_r3_bld_gate_scan_try() -> Result<(), SiftError> {
    test_gate(SIFT_F2_GATE_BUILD_SCAN)
}
pub unsafe fn sift_r3_bld_gate_write_try() -> Result<(), SiftError> {
    test_gate(SIFT_F2_GATE_BUILD_WRITE)
}
/// The steps of a build where a test can hold the process, with the numbers of `include/core/span.h`.
const SIFT_F2_GATE_BUILD_SCAN: c_int = 2;
const SIFT_F2_GATE_BUILD_WRITE: c_int = 3;
#[cfg(feature = "testing")]
pub(crate) fn test_gate(at: c_int) -> Result<(), SiftError> {
    // SAFETY: waits on the backend thread until the test lets it go on.
    Ok(sift_pg_base::pg::guard(|| unsafe { sift_pg_base::pg::externs::sift_test_phase_wait(at) })?)
}
#[cfg(not(feature = "testing"))]
pub(crate) const fn test_gate(_: c_int) -> Result<(), SiftError> {
    Ok(())
}
