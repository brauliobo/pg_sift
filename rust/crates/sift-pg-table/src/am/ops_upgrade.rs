use crate::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, cstr_str, raise_pg_err};
use crate::types::CSiftF2Store;
use core::ffi::c_int;

use sift_abi::HostRel;
use sift_pg_base::abi::consts::{SIFT_FMT_BAD, SIFT_FMT_OTHER};
use sift_pg_base::abi::consts_shared::SIFT_FORMAT2_MAJOR;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
use std::ffi::CString;
#[derive(Copy, Clone, Debug, Default)]
pub struct CR3RowState {
    pub found: bool,
    pub xmin: u32,
    pub cmin: u32,
    pub xmax: u32,
    pub cmax: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CR3MetaPeek {
    pub status: c_int,
    pub major: u16,
}
use crate::leaf::aux::{
    ops_has_unkeyed_part, ops_row_state_read_try, upg_corrupt_try, upg_execute_try, upg_left_as_is_try, upg_open_try,
    upg_peek_try, upg_resolve_major_try,
};
use crate::leaf::cd_fold::sift_col_delta_fold_install;
use crate::leaf::lock::sift_tbl_f2_locks_init;
unsafe extern "C" {
    fn sift_tbl_f2_cost_hook_init();
    fn sift_epq_init();
}
pub fn sift_rs_tbl_f2_options_unapplied(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    let store = unsafe { &*crate::host::store_open_impl(rel.as_ptr())? };
    Ok((store.nkey > 0 && ops_has_unkeyed_part(rel))
        || (!store.paths.is_null() && !unsafe { crate::leaf::aux::pth_ready_try(rel, store)? }))
}
pub unsafe fn sift_rs_tbl_f2_row_ends(
    rel: *mut HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut rs = CR3RowState::default();
        (ops_row_state_read_try(&*rel, tid, &mut rs))?;
        *xmin = rs.xmin;
        *cmin = rs.cmin;
        *xmax = rs.xmax;
        *cmax = rs.cmax;
        *found_out = rs.found;
        Ok(())
    }
}
pub unsafe fn sift_rs_tbl_f2_key_leaf(store: &CSiftF2Store, att: c_int, key: &[u8]) -> c_int {
    if att < 1 || att > store.natts || store.path_first.is_null() {
        return -1;
    }
    let first = unsafe { *store.path_first.add(att as usize) };
    if first < 0 {
        return -1;
    }
    for leaf in first..store.ncols {
        if i32::from(unsafe { *store.leaf_attno.add(leaf as usize) }) != att {
            break;
        }
        let mut data = core::ptr::null();
        let mut len = 0;
        unsafe {
            if crate::host::sift_f2_def_top_key(store.path_def.add(leaf as usize).cast(), &mut data, &mut len)
                && sift_pg_base::guard::opt_slice(data.cast::<u8>(), len as usize) == key
            {
                return leaf;
            }
        }
    }
    -1
}
pub fn sift_rs_tbl_v2_init() {
    crate::host::sift_shm_manifest_register_drop(
        Some(crate::lock::tier1::sift_tbl_rowlock_drop_rel),
        Some(crate::lock::tier1::sift_tbl_rowlock_drop_db),
    );
    unsafe {
        sift_tbl_f2_locks_init();
        sift_col_delta_fold_install();
        sift_tbl_f2_cost_hook_init();
        sift_epq_init();
    }
    crate::f2::scan_prune::sift_rs_tbl_f2_prune_init();
}
pub unsafe fn sift_rs_upgrade_table(relid: u32, upgraded_out: *mut bool) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rel = upg_open_try(relid)?;
        let mut peek = CR3MetaPeek::default();
        upg_peek_try(&*rel, &mut peek)?;
        if peek.status == SIFT_FMT_OTHER as i32 {
            let (rname, mver) =
                (cstr_str(sift_r3_host_rel_name(rel)), cstr_str(crate::leaf::sift_f2_pg_module_version()));
            return Err(raise_pg_err(
                TABLE_ERR_FEATURE_NOT_SUPPORTED,
                &format!(
                    "sift_table \"{rname}\" has format major {}, which this build (pg_sift {mver}) does not upgrade",
                    peek.major
                ),
                None,
                Some("Dump and restore the table with the pg_sift release that wrote it."),
            ));
        }
        if peek.status == SIFT_FMT_BAD as i32 {
            let msg = CString::new("Block 0 is not a metapage.").unwrap_or_default();
            upg_corrupt_try(&*rel, &msg)?;
        }
        let mut major = 0u16;
        upg_resolve_major_try(&*rel, &mut major)?;
        if major == SIFT_FORMAT2_MAJOR {
            let why = CString::new("is already on Format 2.0").unwrap_or_default();
            upg_left_as_is_try(rel, why.as_ptr())?;
            *upgraded_out = false;
            return Ok(());
        }
        upg_execute_try(rel)?;
        *upgraded_out = true;
        Ok(())
    }
}
