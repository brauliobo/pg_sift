//! Direct C-ABI entrypoints for F2 table aux, ops, upgrade, defaults, paths,
//! wide blobs, page/sample/bitmap scans, and DDL (`sift_tbl_f2_*`, `sift_tbl_blob_*`,
//! `sift_tbl_v2_init`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_oid;

use sift_abi::HostMemCtx;

use crate::common::{rs_out, rs_void};

use crate::pg_leaf::aux::scan_rel as sift_pg_tbl_scan_rel;

/* ---- ops & upgrade ---- */

/// Direct C-ABI callback for `SiftTableFormatOps.options_unapplied`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_options_unapplied_c(rel: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::am::ops_upgrade::sift_rs_tbl_f2_options_unapplied(rel, out, eb)
        })
    }
}

/// Direct C-ABI callback for `SiftTableFormatOps.row_ends`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_row_ends_c(
    rel: *mut c_void,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::am::ops_upgrade::sift_rs_tbl_f2_row_ends(
                rel, tid, xmin, cmin, xmax, cmax, out, eb,
            )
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
        rs_out(ptr::null_mut(), false, |out, eb| {
            crate::am::ops_upgrade::sift_rs_upgrade_table(relid, out, eb)
        })
    }
}

/* ---- defaults & paths ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_defaults_attach`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_defaults_attach(rel: *mut c_void, store: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_defaults_attach(rel, store, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_build_col_remap`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_build_col_remap(
    store: *const c_void,
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut c_void,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null(), |out, eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_build_col_remap(store, rel, part, cx, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_declared_paths`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_declared_paths(
    rel: *mut c_void,
    pr: u32,
    attno: i16,
    spec: *const c_char,
    cx: *mut HostMemCtx,
) -> *mut c_char {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_declared_paths(
                rel, pr, attno, spec, cx, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_path_leaf_count`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_path_leaf_count(
    rel: *mut c_void,
    store: *mut c_void,
    paths: *const c_char,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, 0, |out, eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_path_leaf_count(rel, store, paths, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_check_ncols`.
///
/// # Safety
/// `rel` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_check_ncols(rel: *mut c_void, ncols: c_int) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_check_ncols(rel, ncols, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_check`.
///
/// # Safety
/// `rel` and `spec` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_paths_check(
    rel: *mut c_void,
    attno: i16,
    spec: *const c_char,
) {
    // SAFETY: reads relation OID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let relid = sift_r3_host_rel_oid(rel);
        rs_void(rel, |eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check(rel, relid, attno, spec, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_check_opt`.
///
/// # Safety
/// `rel` and `value` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_paths_check_opt(rel: *mut c_void, value: *const c_char) {
    // SAFETY: reads relation OID and invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let relid = sift_r3_host_rel_oid(rel);
        rs_void(rel, |eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check_opt(rel, relid, value, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_path_identity`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_path_identity(
    store: *const c_void,
    leaf: c_int,
    flags: *mut u8,
    hash16: *mut u16,
) {
    // SAFETY: forwards to infallible Rust identity computation.
    unsafe { crate::f2::defaults_paths::sift_rs_tbl_f2_path_identity(store, leaf, flags, hash16) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_changed`.
///
/// # Safety
/// `rel` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_paths_changed(rel: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_changed(rel, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_add_path_leaves`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_add_path_leaves(
    rel: *mut c_void,
    store: *mut c_void,
    attno: c_int,
    n: c_int,
) -> c_int {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, 0, |out, eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_add_path_leaves(rel, store, attno, n, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_paths_ready`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_paths_ready(rel: *mut c_void, store: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, false, |out, eb| {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_ready(rel, store, out, eb)
        })
    }
}

/* ---- wide blobs ---- */

/// Direct C-ABI entrypoint `sift_tbl_blob_spill_rows`.
///
/// # Safety
/// `rel` and `rb` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_blob_spill_rows(rel: *mut c_void, rb: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::blob::sift_rs_tbl_blob_spill_rows(rel, rb, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_blob_read`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_blob_read(
    rel: *mut c_void,
    ref_bytes: *const c_char,
    ref_len: u32,
    _typid: u32,
    _typlen: i16,
    dst_cx: *mut c_void,
) -> usize {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, 0usize, |out, eb| {
            crate::f2::blob::sift_rs_tbl_blob_read(rel, ref_bytes, ref_len, dst_cx, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_blob_release_ref`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_blob_release_ref(
    rel: *mut c_void,
    ref_bytes: *const c_char,
    ref_len: u32,
    release: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::blob::sift_rs_tbl_blob_release_ref(rel, ref_bytes, ref_len, release, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_blob_reclaim`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_blob_reclaim(
    rel: *mut c_void,
    _store: *const c_void,
    view: *const c_void,
    dropped_mask: *const u64,
    release: *mut c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::blob::sift_rs_tbl_blob_reclaim(rel, view, dropped_mask, release, eb)
        })
    }
}

/* ---- page, sample, bitmap ---- */

/// Direct C-ABI entrypoint `sift_tbl_f2_page_open`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_page_open(
    scan: *mut c_void,
    store: *mut c_void,
    vis: *mut c_void,
    delta: *mut c_void,
    parent: *mut c_void,
    rowcx: *mut c_void,
) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_page_open(
                scan, store, vis, delta, parent, rowcx, out, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_page_end`.
///
/// # Safety
/// `pg` must be null or returned by `sift_tbl_f2_page_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_page_end(pg: *mut c_void) {
    // SAFETY: forwards to infallible Rust cleanup.
    unsafe { crate::f2::page_sample::sift_rs_tbl_f2_page_end(pg) }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_nvblocks`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_nvblocks(rel: *mut c_void) -> u64 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, 0u64, |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_nvblocks(rel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_nvblocks_clamped`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_nvblocks_clamped(rel: *mut c_void) -> u32 {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_out(rel, 0u32, |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_nvblocks_clamped(rel, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_page_view`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_page_view(
    scan: *mut c_void,
    owner: *mut *mut c_void,
) -> *const c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, ptr::null(), |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_page_view(scan, owner, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_page_store`.
///
/// # Safety
/// `scan` must be a valid `TableScanDesc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_page_store(scan: *mut c_void) -> *mut c_void {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, ptr::null_mut(), |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_page_store(scan, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_page_load`.
///
/// # Safety
/// `scan` and `offsets` (when `noffsets > 0`) must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_page_load(
    scan: *mut c_void,
    vblock: u32,
    offsets: *const u16,
    noffsets: c_int,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_void(rel, |eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_page_load(
                scan, vblock, offsets, noffsets, eb,
            )
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_page_emit`.
///
/// # Safety
/// `scan` and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_page_emit(scan: *mut c_void, slot: *mut c_void) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, false, |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_page_emit(scan, slot, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_sample_next_block`.
///
/// # Safety
/// `scan` and `scanstate` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_sample_next_block(
    scan: *mut c_void,
    scanstate: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, false, |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_block(scan, scanstate, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_scan_sample_next_tuple`.
///
/// # Safety
/// `scan`, `scanstate`, and `slot` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_scan_sample_next_tuple(
    scan: *mut c_void,
    scanstate: *mut c_void,
    slot: *mut c_void,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, false, |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_tuple(
                scan, scanstate, slot, out, eb,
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
    scan: *mut c_void,
    slot: *mut c_void,
    recheck: *mut bool,
    lossy_pages: *mut u64,
    exact_pages: *mut u64,
) -> bool {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        let rel = sift_pg_tbl_scan_rel(scan);
        rs_out(rel, false, |out, eb| {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_bitmap_next_tuple(
                scan,
                slot,
                recheck,
                lossy_pages,
                exact_pages,
                out,
                eb,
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
        rs_out(ptr::null_mut(), ptr::null(), |out, eb| {
            crate::f2::ddl::sift_rs_tbl_f2_schema_identities(schema, len, n, out, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_define_leaves`.
///
/// # Safety
/// `rel` and `store` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_define_leaves(rel: *mut c_void, store: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::ddl::sift_rs_tbl_f2_define_leaves(rel, store, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_adopt_layout`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_adopt_layout(
    to_rel: *mut c_void,
    to: *mut c_void,
    from: *const c_void,
) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(to_rel, |eb| {
            crate::f2::ddl::sift_rs_tbl_f2_adopt_layout(to_rel, to, from, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_build_col_map`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_build_col_map(
    store: *const c_void,
    rel: *mut c_void,
    part: *const c_void,
    cx: *mut c_void,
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
pub unsafe extern "C" fn sift_tbl_f2_flush_all_slabs(rel: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::ddl::sift_rs_tbl_f2_flush_all_slabs(rel, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_ddl_before`.
///
/// # Safety
/// `rel` and `stmt` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_ddl_before(rel: *mut c_void, stmt: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::ddl::sift_rs_tbl_f2_ddl_before(rel, stmt, eb)
        })
    }
}

/// Direct C-ABI entrypoint `sift_tbl_f2_guard_publication`.
///
/// # Safety
/// `rel` must be a valid PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_guard_publication(rel: *mut c_void) {
    // SAFETY: forwards directly to Rust publication guard.
    let _ = unsafe { crate::am::wal::sift_tbl_check_publication(rel) };
}

/// Direct C-ABI entrypoint `sift_tbl_f2_ddl_after`.
///
/// # Safety
/// `rel` and `parsetree` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tbl_f2_ddl_after(rel: *mut c_void, parsetree: *mut c_void) {
    // SAFETY: invokes fallible Rust logic inside `SiftFfiFrame`.
    unsafe {
        rs_void(rel, |eb| {
            crate::f2::ddl::sift_rs_tbl_f2_ddl_after(rel, parsetree, eb)
        })
    }
}
