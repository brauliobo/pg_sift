use crate::common::{rs_out, rs_void};
use crate::leaf::aux::scan_rel as sift_pg_tbl_scan_rel;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::handles::{AlterTableStmt, SampleScanState};
use sift_pg_base::pg::externs::sift_r3_host_rel_oid;
use sift_pg_base::pg::frame::pg_result_out;
/* ---- ops & upgrade ---- */
pub unsafe extern "C" fn sift_tbl_f2_options_unapplied_c(rel: *mut sift_abi::HostRel) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::am::ops_upgrade::sift_rs_tbl_f2_options_unapplied(rel, out)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_row_ends_c(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::am::ops_upgrade::sift_rs_tbl_f2_row_ends(rel, tid, xmin, cmin, xmax, cmax, out)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_key_leaf_c(
    st: *const crate::types::CSiftF2Store,
    att: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    unsafe { crate::am::ops_upgrade::sift_rs_tbl_f2_key_leaf(st.cast(), att, key, len) }
}
pub extern "C" fn sift_tbl_v2_init() {
    crate::am::ops_upgrade::sift_rs_tbl_v2_init();
}
pub extern "C" fn sift_tbl_f2_upgrade_run(relid: u32) -> bool {
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), false, |out| {
            crate::am::ops_upgrade::sift_rs_upgrade_table(relid, out)
        })
    }
}
/* ---- defaults & paths ---- */
pub unsafe extern "C" fn sift_tbl_f2_build_col_remap(
    store: *const crate::types::CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> *const crate::types::CSiftColRemap {
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null(), |out| {
            crate::leaf::aux::def_build_col_remap_try(store, rel, part, cx, out)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_paths_check(
    rel: *mut sift_abi::HostRel,
    attno: i16,
    spec: *const c_char,
) {
    unsafe {
        let relid = sift_r3_host_rel_oid(rel);
        crate::common::tbl_pg_void(rel, || {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check(rel, relid, attno, spec)
        })
    }
}
pub unsafe fn sift_tbl_f2_paths_check_opt(rel: *mut sift_abi::HostRel, value: *const c_char) {
    unsafe {
        let relid = sift_r3_host_rel_oid(rel);
        crate::common::tbl_pg_void(rel, || {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check_opt(rel, relid, value)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_paths_changed(rel: *mut sift_abi::HostRel) {
    unsafe { crate::common::tbl_pg_void(rel, || crate::leaf::aux::pth_changed_try(rel)) }
}
pub unsafe extern "C" fn sift_tbl_f2_paths_ready(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
) -> bool {
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::leaf::aux::pth_ready_try(rel, store, out)
        })
    }
}
/* ---- wide blobs ---- */
pub unsafe extern "C" fn sift_tbl_blob_spill_rows(
    rel: *mut sift_abi::HostRel,
    rb: *mut crate::types::CSiftRowBuf,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::f2::blob::sift_rs_tbl_blob_spill_rows(rel, rb)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_blob_read(
    rel: *mut sift_abi::HostRel,
    ref_bytes: *const c_char,
    ref_len: u32,
    _typid: u32,
    _typlen: i16,
    dst_cx: *mut sift_abi::HostMemCtx,
) -> usize {
    unsafe {
        pg_result_out(rel, 0usize, |out| {
            crate::f2::blob::sift_rs_tbl_blob_read(rel, ref_bytes, ref_len, dst_cx, out)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_blob_release_ref(
    rel: *mut sift_abi::HostRel,
    ref_bytes: *const c_char,
    ref_len: u32,
    release: *mut crate::leaf::CExtVec,
) {
    unsafe {
        rs_void(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                crate::f2::blob::sift_rs_tbl_blob_release_ref(rel, ref_bytes, ref_len, release)
            })
        })
    }
}
pub unsafe extern "C" fn sift_tbl_blob_reclaim(
    rel: *mut sift_abi::HostRel,
    _store: *const crate::types::CSiftF2Store,
    view: *const sift_pg_col::host::types::CGranuleView,
    dropped_mask: *const u64,
    release: *mut crate::leaf::CExtVec,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::f2::blob::sift_rs_tbl_blob_reclaim(rel, view, dropped_mask, release)
        })
    }
}
/* ---- page, sample, bitmap ---- */
pub unsafe extern "C" fn sift_tbl_f2_nvblocks(rel: *mut sift_abi::HostRel) -> u64 {
    unsafe { crate::common::tbl_pg_val(rel, || crate::leaf::page_smp::virtual_blocks(rel)) }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_sample_next_block(
    scan: *mut sift_abi::HostScan,
    scanstate: *mut SampleScanState,
) -> bool {
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_block(
                scan,
                scanstate.cast(),
                out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_sample_next_tuple(
    scan: *mut sift_abi::HostScan,
    scanstate: *mut SampleScanState,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_tuple(
                scan,
                scanstate.cast(),
                slot,
                out,
            )
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_bitmap_next_tuple(
    scan: *mut sift_abi::HostScan,
    slot: *mut sift_abi::HostSlot,
    recheck: *mut bool,
    lossy_pages: *mut u64,
    exact_pages: *mut u64,
) -> bool {
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::leaf::page_smp::smp_bitmap_next_try(
                scan,
                slot,
                recheck,
                lossy_pages,
                exact_pages,
                out,
            )
        })
    }
}
/* ---- ddl ---- */
pub unsafe extern "C" fn sift_tbl_f2_build_col_map(
    store: *const crate::types::CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut crate::common::CSiftF2ColMap {
    unsafe {
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::ddl::sift_rs_tbl_f2_build_col_map(store, rel, part, cx, out.cast(), eb)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_flush_all_slabs(rel: *mut sift_abi::HostRel) {
    unsafe { crate::common::tbl_pg_void(rel, || crate::leaf::ddl::ddl_flush_all_slabs_try(rel)) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_ddl_before(
    rel: *mut sift_abi::HostRel,
    stmt: *mut AlterTableStmt,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::f2::ddl::sift_rs_tbl_f2_ddl_before(rel, stmt.cast())
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_ddl_after(
    rel: *mut sift_abi::HostRel,
    parsetree: *mut sift_abi::PgNode,
) {
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::leaf::ddl::ddl_after_try(rel, parsetree.cast())
        })
    }
}
