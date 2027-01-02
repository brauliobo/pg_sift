use crate::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, cstr_str, raise_pg_err};
use crate::types::CSiftF2Store;
use core::ffi::c_int;

use sift_abi::HostRel;
use sift_pg_base::abi::consts::{SIFT_FMT_BAD, SIFT_FMT_OTHER};
use sift_pg_base::abi::consts_shared::SIFT_FORMAT2_MAJOR;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
#[derive(Copy, Clone, Debug, Default)]
pub struct CR3MetaPeek {
    pub status: c_int,
    pub major: u16,
}
use crate::leaf::aux::{
    ops_has_unkeyed_part, upg_corrupt_try, upg_execute_try, upg_left_as_is_try, upg_open_try, upg_peek_try,
    upg_resolve_major_try,
};
use crate::leaf::cd_fold::sift_col_delta_fold_install;
use crate::leaf::lock::sift_tbl_f2_locks_init;
unsafe extern "C" {
    fn sift_tbl_f2_cost_hook_init();
    fn sift_epq_init();
}
pub fn sift_rs_tbl_f2_options_unapplied(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let store = &*crate::host::store_open_impl(rel)?.as_ptr();
        Ok((store.nkey > 0 && ops_has_unkeyed_part(rel))
            || (!store.paths.is_null() && !crate::leaf::aux::pth_ready_try(rel, store)?))
    }
}
pub fn sift_rs_tbl_f2_key_leaf(store: &CSiftF2Store, att: c_int, key: &[u8]) -> c_int {
    if att < 1 || att > store.natts || store.path_first.is_null() {
        return -1;
    }
    let sl = store.slices();
    unsafe {
        let first = *store.path_first.add(att as usize);
        if first < 0 {
            return -1;
        }
        for leaf in first..store.ncols {
            let lu = leaf as usize;
            if i32::from(sl.leaf_attno[lu]) != att {
                break;
            }
            let (mut data, mut len) = (core::ptr::null(), 0);
            if crate::host::sift_f2_def_top_key(core::ptr::from_ref(&sl.path_def[lu]).cast(), &mut data, &mut len)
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
pub fn sift_rs_upgrade_table(relid: u32) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let rel = upg_open_try(relid)?;
        let peek = upg_peek_try(&rel)?;
        if peek.status == SIFT_FMT_OTHER as i32 {
            let (rname, mver) =
                (cstr_str(sift_r3_host_rel_name(rel.as_ptr())), cstr_str(crate::common::sift_r3_module_version()));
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
            upg_corrupt_try(&rel, c"Block 0 is not a metapage.")?;
        }
        if upg_resolve_major_try(&rel)? == SIFT_FORMAT2_MAJOR {
            upg_left_as_is_try(&rel);
            return Ok(false);
        }
        upg_execute_try(rel)?;
        Ok(true)
    }
}
