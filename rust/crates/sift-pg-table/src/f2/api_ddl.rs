use crate::common::rs_void;
use crate::leaf::aux::scan_rel as sift_pg_tbl_scan_rel;
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::externs::sift_r3_host_rel_oid;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::sys::pg::{AlterTableStmt, SampleScanState};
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
    sift_tbl_f2_options_unapplied_c(rel: *mut sift_abi::HostRel) [rel = rel] -> (bool, false) => |out| { *out = crate::am::ops_upgrade::sift_rs_tbl_f2_options_unapplied(&*rel)?; Ok(()) };
    sift_tbl_f2_row_ends_c(rel: *mut sift_abi::HostRel, tid: u64, xmin: *mut u32, cmin: *mut u32, xmax: *mut u32, cmax: *mut u32) [rel = rel] -> (bool, false) => |out| {
    let row = crate::row::orch::read_row_state_inner(&*rel, tid)?;
    (*xmin,*cmin,*xmax,*cmax,*out)=(row.xmin,row.cmin,row.xmax,row.cmax,row.found);
    Ok(())
    };
    sift_tbl_f2_build_col_remap(store: *const crate::types::CSiftF2Store, rel: *mut sift_abi::HostRel, part: *const sift_pg_col::host::types::CSiftPart, cx: *mut sift_abi::HostMemCtx) [rel = rel] -> (*const crate::types::CSiftColRemap, ptr::null()) => |out| { *out = crate::leaf::aux::def_build_col_remap_try(&*store, &*rel, &*part, sift_pg_base::pg::McxtRef::from_raw(cx))?.map_or(ptr::null(), ptr::from_ref); Ok(()) };
}

ddl_tramp! { void
    sift_tbl_f2_paths_check(rel: *mut sift_abi::HostRel, attno: i16, spec: *const c_char) [rel = rel] => {
        let spec = (!spec.is_null()).then(|| CStr::from_ptr(spec));
        crate::f2::defaults_paths::sift_rs_tbl_f2_paths_check(&*rel, sift_r3_host_rel_oid(rel), attno, spec)
    };
    sift_tbl_f2_paths_changed(rel: *mut sift_abi::HostRel) [rel = rel] => crate::leaf::aux::pth_changed_try(&*rel);
    sift_tbl_blob_reclaim(rel: *mut sift_abi::HostRel, _store: *const crate::types::CSiftF2Store, view: *const sift_pg_col::host::types::CGranuleView, dropped_mask: *const u64, release: *mut crate::leaf::CExtVec) [rel = rel] => {
        let view = &*view;
        let header = &*view.hdr;
        let mask = sift_pg_base::guard::opt_slice(dropped_mask,usize::from(header.nrows).div_ceil(64));
        crate::leaf::page_smp::blob_reclaim_visit_try(&*rel,view,mask,&mut *release)
    };
    #[unsafe(no_mangle)]
    sift_tbl_f2_ddl_before(rel: *mut sift_abi::HostRel, stmt: *mut AlterTableStmt) [rel = rel] => {
        let stmt = PgRef::from_raw(stmt).ok_or_else(|| sift_host::SiftError::invalid("null AlterTableStmt"))?;
        crate::f2::ddl::sift_rs_tbl_f2_ddl_before(&*rel, stmt)
    };
    sift_tbl_f2_ddl_after(rel: *mut sift_abi::HostRel, parsetree: *mut sift_abi::PgNode) [rel = rel] => crate::leaf::ddl::ddl_after_try(&*rel, PgRef::from_raw(parsetree));
}

pub fn sift_tbl_f2_paths_ready(rel: &sift_abi::HostRel, store: &crate::types::CSiftF2Store) -> bool {
    unsafe { crate::common::tbl_pg_val(rel.as_ptr(), || crate::leaf::aux::pth_ready_try(rel, store)) }
}
pub extern "C" fn sift_tbl_f2_flush_all_slabs(rel: Option<&sift_abi::HostRel>) {
    let Some(rel) = rel else { return };
    // SAFETY: `rel` is a valid relation handle.
    unsafe { crate::common::tbl_pg_void(rel.as_ptr(), || crate::leaf::ddl::ddl_flush_all_slabs_try(rel)) }
}
pub extern "C" fn sift_tbl_f2_scan_sample_next_block(
    scan: Option<&mut sift_abi::HostScan>,
    scanstate: Option<&mut SampleScanState>,
) -> bool {
    let (Some(scan), Some(scanstate)) = (scan, scanstate) else { return false };
    // SAFETY: `scan` and `scanstate` are valid handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).as_ptr(), || {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_block(scan, scanstate)
        })
    }
}
pub extern "C" fn sift_tbl_f2_scan_sample_next_tuple(
    scan: Option<&mut sift_abi::HostScan>,
    scanstate: Option<&mut SampleScanState>,
    slot: Option<&sift_abi::HostSlot>,
) -> bool {
    let (Some(scan), Some(scanstate), Some(slot)) = (scan, scanstate, slot) else { return false };
    // SAFETY: `scan`, `scanstate`, and `slot` are valid handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).as_ptr(), || {
            crate::f2::page_sample::sift_rs_tbl_f2_scan_sample_next_tuple(scan, scanstate, slot)
        })
    }
}
pub extern "C" fn sift_tbl_f2_scan_bitmap_next_tuple(
    scan: Option<&mut sift_abi::HostScan>,
    slot: Option<&sift_abi::HostSlot>,
    recheck: Option<&mut core::mem::MaybeUninit<bool>>,
    lossy_pages: Option<&mut u64>,
    exact_pages: Option<&mut u64>,
) -> bool {
    let (Some(scan), Some(slot), Some(recheck), Some(lossy_pages), Some(exact_pages)) =
        (scan, slot, recheck, lossy_pages, exact_pages)
    else {
        return false;
    };
    // SAFETY: `scan`, `slot`, and bitmap output pointers are valid handles.
    unsafe {
        crate::common::tbl_pg_val(sift_pg_tbl_scan_rel(scan).as_ptr(), || {
            crate::leaf::page_smp::smp_bitmap_next_try(scan, slot, recheck, lossy_pages, exact_pages)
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
    unsafe {
        let Ok(len) = usize::try_from(len) else {
            return -1;
        };
        let key = sift_pg_base::guard::opt_slice(key.cast::<u8>(), len);
        crate::am::ops_upgrade::sift_rs_tbl_f2_key_leaf(&*st, att, key)
    }
}
pub extern "C" fn sift_tbl_v2_init() {
    crate::am::ops_upgrade::sift_rs_tbl_v2_init();
}
pub extern "C" fn sift_tbl_f2_upgrade_run(relid: u32) -> bool {
    // SAFETY: runs table upgrade for `relid`.
    unsafe { crate::common::tbl_pg_val(ptr::null_mut(), || crate::am::ops_upgrade::sift_rs_upgrade_table(relid)) }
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
            let bytes = (!ref_bytes.is_null())
                .then(|| sift_pg_base::guard::opt_slice(ref_bytes.cast::<u8>(), ref_len as usize));
            *out = crate::f2::blob::sift_rs_tbl_blob_read(&*rel, bytes, sift_pg_base::pg::McxtRef::from_raw(dst_cx))?;
            Ok(())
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
                let bytes = (!ref_bytes.is_null())
                    .then(|| sift_pg_base::guard::opt_slice(ref_bytes.cast::<u8>(), ref_len as usize));
                crate::f2::blob::sift_rs_tbl_blob_release_ref(&*rel, bytes, &mut *release)
            })
        })
    }
}
pub unsafe extern "C" fn sift_tbl_f2_nvblocks(rel: *mut sift_abi::HostRel) -> u64 {
    // SAFETY: caller passes valid relation.
    unsafe { crate::common::tbl_pg_val(rel, || crate::leaf::page_smp::virtual_blocks(&*rel)) }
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
            Ok(crate::leaf::ddl::ddl_build_col_map_try(
                &*store,
                &*rel,
                &*part,
                sift_pg_base::pg::McxtRef::from_raw(cx),
            )?
            .map_or(ptr::null_mut(), |map| map.as_ptr()))
        })
    }
}
