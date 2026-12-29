use crate::common::rs_void;
use crate::leaf::aux::scan_rel as sift_pg_tbl_scan_rel;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::handles::{AlterTableStmt, SampleScanState};
use sift_pg_base::pg::externs::sift_r3_host_rel_oid;
use sift_pg_base::pg::frame::pg_result_out;
macro_rules! ddl_tramp {
    (out $($name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] -> ($ret:ty, $def:expr) => |$out:ident| $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            pub unsafe extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller passes valid relation/scan and FFI pointers.
                unsafe { crate::common::tbl_pg_out($rel, $def, |$out| $body) }
            }
        )*
    };
    (void $($(#[$attr:meta])* $name:ident($($arg:ident: $ty:ty),* $(,)?) [rel = $rel:expr] => $body:expr;)*) => {
        $(
            $(#[$attr])*
            #[allow(clippy::too_many_arguments)]
            pub unsafe extern "C" fn $name($($arg: $ty),*) {
                // SAFETY: caller passes valid relation and FFI pointers.
                unsafe { crate::common::tbl_pg_void($rel, || $body) }
            }
        )*
    };
}

ddl_tramp! { out
    sift_tbl_f2_options_unapplied_c(rel: *mut sift_abi::HostRel) [rel = rel] -> (bool, false) => |out| crate::am::ops_upgrade::sift_rs_tbl_f2_options_unapplied(rel, out);
    sift_tbl_f2_row_ends_c(rel: *mut sift_abi::HostRel, tid: u64, xmin: *mut u32, cmin: *mut u32, xmax: *mut u32, cmax: *mut u32) [rel = rel] -> (bool, false) => |out| crate::am::ops_upgrade::sift_rs_tbl_f2_row_ends(rel, tid, xmin, cmin, xmax, cmax, out);
    sift_tbl_f2_build_col_remap(store: *const crate::types::CSiftF2Store, rel: *mut sift_abi::HostRel, part: *const sift_pg_col::host::types::CSiftPart, cx: *mut sift_abi::HostMemCtx) [rel = rel] -> (*const crate::types::CSiftColRemap, ptr::null()) => |out| crate::leaf::aux::def_build_col_remap_try(store, rel, part, cx, out);
}

ddl_tramp! { void
    sift_tbl_f2_paths_check(rel: *mut sift_abi::HostRel, attno: i16, spec: *const c_char) [rel = rel] => crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check(rel, sift_r3_host_rel_oid(rel), attno, spec);
    sift_tbl_f2_paths_changed(rel: *mut sift_abi::HostRel) [rel = rel] => crate::leaf::aux::pth_changed_try(rel);
    sift_tbl_blob_spill_rows(rel: *mut sift_abi::HostRel, rb: *mut crate::types::CSiftRowBuf) [rel = rel] => crate::f2::blob::sift_rs_tbl_blob_spill_rows(rel, rb);
    sift_tbl_blob_reclaim(rel: *mut sift_abi::HostRel, _store: *const crate::types::CSiftF2Store, view: *const sift_pg_col::host::types::CGranuleView, dropped_mask: *const u64, release: *mut crate::leaf::CExtVec) [rel = rel] => crate::f2::blob::sift_rs_tbl_blob_reclaim(rel, view, dropped_mask, release);
    #[unsafe(no_mangle)]
    sift_tbl_f2_ddl_before(rel: *mut sift_abi::HostRel, stmt: *mut AlterTableStmt) [rel = rel] => crate::f2::ddl::sift_rs_tbl_f2_ddl_before(rel, stmt.cast());
    sift_tbl_f2_ddl_after(rel: *mut sift_abi::HostRel, parsetree: *mut sift_abi::PgNode) [rel = rel] => crate::leaf::ddl::ddl_after_try(rel, parsetree.cast());
}

pub unsafe extern "C" fn sift_tbl_f2_paths_ready(
    rel: *mut sift_abi::HostRel,
    store: *mut crate::types::CSiftF2Store,
) -> bool {
    // SAFETY: caller passes valid relation and store pointers.
    unsafe {
        crate::common::tbl_pg_out(rel, false, |out| {
            crate::leaf::aux::pth_ready_try(rel, store, out)
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_flush_all_slabs(rel: *mut sift_abi::HostRel) {
    // SAFETY: caller passes valid relation pointer.
    unsafe { crate::common::tbl_pg_void(rel, || crate::leaf::ddl::ddl_flush_all_slabs_try(rel)) }
}
pub unsafe extern "C" fn sift_tbl_f2_scan_sample_next_block(
    scan: *mut sift_abi::HostScan,
    scanstate: *mut SampleScanState,
) -> bool {
    // SAFETY: caller passes valid scan and sample state pointers.
    unsafe {
        crate::common::tbl_pg_out(sift_pg_tbl_scan_rel(scan).cast(), false, |out| {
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
    // SAFETY: caller passes valid scan, sample state, and slot pointers.
    unsafe {
        crate::common::tbl_pg_out(sift_pg_tbl_scan_rel(scan).cast(), false, |out| {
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
    // SAFETY: caller passes valid scan, slot, and bitmap output pointers.
    unsafe {
        crate::common::tbl_pg_out(sift_pg_tbl_scan_rel(scan).cast(), false, |out| {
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

pub unsafe extern "C" fn sift_tbl_f2_key_leaf_c(
    st: *const crate::types::CSiftF2Store,
    att: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    // SAFETY: caller passes valid store and key pointers.
    unsafe { crate::am::ops_upgrade::sift_rs_tbl_f2_key_leaf(st.cast(), att, key, len) }
}
pub extern "C" fn sift_tbl_v2_init() {
    crate::am::ops_upgrade::sift_rs_tbl_v2_init();
}
pub extern "C" fn sift_tbl_f2_upgrade_run(relid: u32) -> bool {
    // SAFETY: runs table upgrade for `relid`.
    unsafe {
        crate::common::tbl_pg_out(ptr::null_mut(), false, |out| {
            crate::am::ops_upgrade::sift_rs_upgrade_table(relid, out)
        })
    }
}
pub unsafe fn sift_tbl_f2_paths_check_opt(rel: *mut sift_abi::HostRel, value: *const c_char) {
    // SAFETY: caller passes valid relation and C string pointers.
    unsafe {
        let relid = sift_r3_host_rel_oid(rel);
        crate::common::tbl_pg_void(rel, || {
            crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check_opt(rel, relid, value)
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
    // SAFETY: caller passes valid relation, ref bytes, and memory context.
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
    // SAFETY: caller passes valid relation, ref bytes, and extent vec.
    unsafe {
        rs_void(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                crate::f2::blob::sift_rs_tbl_blob_release_ref(rel, ref_bytes, ref_len, release)
            })
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_nvblocks(rel: *mut sift_abi::HostRel) -> u64 {
    // SAFETY: caller passes valid relation.
    unsafe { crate::common::tbl_pg_val(rel, || crate::leaf::page_smp::virtual_blocks(rel)) }
}
pub unsafe extern "C" fn sift_tbl_f2_build_col_map(
    store: *const crate::types::CSiftF2Store,
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut crate::common::CSiftF2ColMap {
    // SAFETY: caller passes valid store, relation, part, and memory context.
    unsafe {
        crate::common::tbl_pg_val(rel, || {
            Ok(crate::f2::ddl::sift_rs_tbl_f2_build_col_map(store, rel, part, cx)?.cast())
        })
    }
}
