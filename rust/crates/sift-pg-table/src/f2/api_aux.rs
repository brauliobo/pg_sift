//! Direct C-ABI entrypoints for F2 table aux, ops, upgrade, defaults, paths,
//! wide blobs, page/sample/bitmap scans, and DDL (`sift_tbl_f2_*`, `sift_tbl_blob_*`,
//! `sift_tbl_v2_init`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_oid;
use sift_pg_base::pg::frame::pg_result_out;

use crate::common::{rs_out, rs_void};

use crate::pg_leaf::aux::scan_rel as sift_pg_tbl_scan_rel;

/* ---- ops & upgrade ---- */

/// Direct C-ABI callback for `SiftTableFormatOps.options_unapplied`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_options_unapplied_c(rel: *mut sift_abi::HostRel) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::am::ops_upgrade::sift_rs_tbl_f2_options_unapplied(rel, out)
        })
    }
}

/// Direct C-ABI callback for `SiftTableFormatOps.row_ends`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_row_ends_c(
    rel: *mut sift_abi::HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::am::ops_upgrade::sift_rs_tbl_f2_row_ends(rel, tid, xmin, cmin, xmax, cmax, out)
        })
    }
}

/// Direct C-ABI callback for `SiftF2HostOps.key_leaf`.
///
/// # Safety
/// `st` and `key` (of `len` bytes) must be valid.
pub unsafe extern "C" fn sift_tbl_f2_key_leaf_c(
    st: *const c_void,
    att: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: forwards to Rust leaf lookup.
    unsafe { crate::am::ops_upgrade::sift_rs_tbl_f2_key_leaf(st, att, key, len) }
}

/// Direct C-ABI entrypoint `sift_tbl_v2_init`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_v2_init() {
    crate::am::ops_upgrade::sift_rs_tbl_v2_init();
}

/// Direct C-ABI entrypoint for `sift_upgrade_table(PG_FUNCTION_ARGS)`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_f2_upgrade_run(relid: u32) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), false, |out| {
            crate::am::ops_upgrade::sift_rs_upgrade_table(relid, out)
        })
    }
}

/* ---- defaults & paths ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_build_col_remap`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_tbl_f2_build_col_remap(
    store: *const crate::types::CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, ptr::null(), |out| {
            crate::pg_leaf::aux::def_build_col_remap_try(store, rel, part, cx, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_check`.
///
/// # Safety
/// `rel` and `spec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_paths_check(
    rel: *mut sift_abi::HostRel,
    attno: i16,
    spec: *const c_char,
) {
    // SAFETY: reads relation OID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let relid = sift_r3_host_rel_oid(rel);
        crate::common::tbl_pg_void(rel, || {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check(rel, relid, attno, spec)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_check_opt`.
///
/// # Safety
/// `rel` and `value` must be valid pointers.
pub unsafe fn sift_tbl_f2_paths_check_opt(rel: *mut sift_abi::HostRel, value: *const c_char) {
    // SAFETY: reads relation OID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let relid = sift_r3_host_rel_oid(rel);
        crate::common::tbl_pg_void(rel, || {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check_opt(rel, relid, value)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_changed`.
///
/// # Safety
/// `rel` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_paths_changed(rel: *mut sift_abi::HostRel) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_void(rel, || crate::pg_leaf::aux::pth_changed_try(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_ready`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_paths_ready(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::pg_leaf::aux::pth_ready_try(rel, store, out)
        })
    }
}

/* ---- wide blobs ---- */

/// Direct C-ABI entrypoint `sift_tbl_blob_spill_rows`.
///
/// # Safety
/// `rel` and `rb` must be valid pointers.
pub unsafe extern "C" fn sift_tbl_blob_spill_rows(rel: *mut sift_abi::HostRel, rb: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::f2::blob::sift_rs_tbl_blob_spill_rows(rel, rb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_blob_read`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_tbl_blob_read(
    rel: *mut sift_abi::HostRel,
    ref_bytes: *const c_char,
    ref_len: u32,
    _typid: u32,
    _typlen: i16,
    dst_cx: *mut sift_abi::HostMemCtx,
) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        pg_result_out(rel, 0usize, |out| {
            crate::f2::blob::sift_rs_tbl_blob_read(rel, ref_bytes, ref_len, dst_cx, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_blob_release_ref`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_tbl_blob_release_ref(
    rel: *mut sift_abi::HostRel,
    ref_bytes: *const c_char,
    ref_len: u32,
    release: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            sift_pg_base::guard::run_ffi(eb, || {
                crate::f2::blob::sift_rs_tbl_blob_release_ref(rel, ref_bytes, ref_len, release)
            })
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_blob_reclaim`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_tbl_blob_reclaim(
    rel: *mut sift_abi::HostRel,
    _store: *const c_void,
    view: *const c_void,
    dropped_mask: *const u64,
    release: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || {
            crate::f2::blob::sift_rs_tbl_blob_reclaim(rel, view, dropped_mask, release)
        })
    }
}

/* ---- page, sample, bitmap ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_nvblocks`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_nvblocks(rel: *mut sift_abi::HostRel) -> u64 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_val(rel, || crate::pg_leaf::page_smp::virtual_blocks(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_sample_next_block`.
///
/// # Safety
/// `scan` and `scanstate` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_sample_next_block(
    scan: *mut sift_abi::HostScan,
    scanstate: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_block(scan, scanstate, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_sample_next_tuple`.
///
/// # Safety
/// `scan`, `scanstate`, and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_sample_next_tuple(
    scan: *mut sift_abi::HostScan,
    scanstate: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_tuple(
                scan, scanstate, slot, out,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_bitmap_next_tuple`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_bitmap_next_tuple(
    scan: *mut sift_abi::HostScan,
    slot: *mut sift_abi::HostSlot,
    recheck: *mut bool,
    lossy_pages: *mut u64,
    exact_pages: *mut u64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        crate::common::tbl_pg_out(rel.cast(), false, |out| {
            crate::pg_leaf::page_smp::smp_bitmap_next_try(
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

/// Direct C-ABI entrypoint `sift_tbl_f2_schema_identities`.
///
/// # Safety
/// `schema` must cover `len` bytes; `n` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_schema_identities(
    schema: *const c_char,
    len: u64,
    n: *mut c_int,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        pg_result_out(ptr::null_mut(), ptr::null(), |out| {
            crate::f2::ddl::sift_rs_tbl_f2_schema_identities(schema, len, n, out)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_build_col_map`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_tbl_f2_build_col_map(
    store: *const crate::types::CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::ddl::sift_rs_tbl_f2_build_col_map(store, rel, part, cx, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_flush_all_slabs`.
///
/// # Safety
/// `rel` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_flush_all_slabs(rel: *mut sift_abi::HostRel) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe { crate::common::tbl_pg_void(rel, || crate::pg_leaf::ddl::ddl_flush_all_slabs_try(rel)) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_ddl_before`.
///
/// # Safety
/// `rel` and `stmt` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_ddl_before(rel: *mut sift_abi::HostRel, stmt: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || crate::f2::ddl::sift_rs_tbl_f2_ddl_before(rel, stmt))
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_ddl_after`.
///
/// # Safety
/// `rel` and `parsetree` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_ddl_after(
    rel: *mut sift_abi::HostRel,
    parsetree: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        crate::common::tbl_pg_void(rel, || crate::pg_leaf::ddl::ddl_after_try(rel, parsetree))
    }
}
