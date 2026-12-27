//! Live C-ABI cutover for `src/table/f2/ops.c` and `src/table/f2/upgrade.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
use std::ffi::CString;

use sift_abi::{HostRel, SiftErrBuf};

use crate::common::{TABLE_ERR_FEATURE_NOT_SUPPORTED, cstr_str, err_from_buf, raise_pg_err};

use sift_pg_base::abi::consts::{SIFT_FMT_BAD, SIFT_FMT_OTHER};
#[allow(unused_imports)]
use sift_pg_base::abi::consts_shared::SIFT_FORMAT2_MAJOR;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CR3RowState {
    pub found: bool,
    pub xmin: u32,
    pub cmin: u32,
    pub xmax: u32,
    pub cmax: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CR3MetaPeek {
    pub status: c_int,
    pub major: u16,
}

use crate::pg_leaf::aux::{
    ops_has_unkeyed_part_try, ops_key_leaf_info, ops_leaf_top_key, ops_row_state_read_try,
    ops_store_open_try, upg_corrupt_try, upg_execute_try, upg_left_as_is_try, upg_module_version,
    upg_open_try, upg_peek_try, upg_resolve_major_try,
};

use crate::pg_leaf::cd_fold::sift_col_delta_fold_install;
use crate::pg_leaf::lock::sift_tbl_f2_locks_init;

unsafe extern "C" {
    fn sift_tbl_f2_cost_hook_init();
    fn sift_epq_init();
}

/// Entrypoint for `options_unapplied` in `table/f2/ops.c`.
///
/// # Safety
/// `rel`, `unapplied_out`, and `err` must be valid pointers.
pub unsafe fn sift_rs_tbl_f2_options_unapplied(
    rel: *mut HostRel,
    unapplied_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut nkey: c_int = 0;
    let mut has_paths = false;
    let mut store = ptr::null_mut();
    unsafe { ops_store_open_try(rel, &mut nkey, &mut has_paths, &mut store) }?;
    let mut unkeyed = false;
    if nkey > 0 {
        unsafe { ops_has_unkeyed_part_try(rel, &mut unkeyed) }?;
    }
    let mut unapplied = unkeyed;
    if !unapplied && has_paths {
        let mut ready = false;
        unsafe { crate::pg_leaf::aux::pth_ready_try(rel, store, &mut ready) }?;
        unapplied = !ready;
    }
    // SAFETY: caller provides writable `unapplied_out`.
    unsafe { *unapplied_out = unapplied };
    Ok(())
}

/// Entrypoint for `row_ends` in `table/f2/ops.c`.
///
/// # Safety
/// All output pointers and `err` must be valid.
pub unsafe fn sift_rs_tbl_f2_row_ends(
    rel: *mut HostRel,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut rs = CR3RowState::default();
    unsafe { ops_row_state_read_try(rel, tid, &mut rs) }?;
    // SAFETY: caller provides writable output pointers.
    unsafe {
        *xmin = rs.xmin;
        *cmin = rs.cmin;
        *xmax = rs.xmax;
        *cmax = rs.cmax;
        *found_out = rs.found;
    }
    Ok(())
}

/// Entrypoint for `tbl_key_leaf` in `table/f2/ops.c`.
///
/// # Safety
/// `st` and `key` (of `len` bytes when `len > 0`) must be valid.
pub unsafe fn sift_rs_tbl_f2_key_leaf(
    st: *const c_void,
    att: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    let mut first: c_int = -1;
    let mut ncols: c_int = 0;
    // SAFETY: reads `path_first[att]` and `ncols` from `SiftF2Store`.
    if !unsafe { ops_key_leaf_info(st, att, &mut first, &mut ncols) } || first < 0 {
        return -1;
    }
    let want = if len > 0 && !key.is_null() {
        // SAFETY: `key` has `len` readable bytes.
        unsafe { core::slice::from_raw_parts(key.cast::<u8>(), len as usize) }
    } else {
        &[]
    };
    for c in first..ncols {
        let mut leaf_att: c_int = 0;
        let mut kptr = ptr::null();
        let mut klen: c_int = 0;
        // SAFETY: inspects `leaf_attno[c]` and `sift_f2_def_top_key(&path_def[c])`.
        let has_top = unsafe { ops_leaf_top_key(st, c, &mut leaf_att, &mut kptr, &mut klen) };
        if leaf_att != att {
            break;
        }
        if has_top && klen == len {
            let cur = if klen > 0 && !kptr.is_null() {
                // SAFETY: `kptr` has `klen` readable bytes.
                unsafe { core::slice::from_raw_parts(kptr.cast::<u8>(), klen as usize) }
            } else {
                &[]
            };
            if cur == want {
                return c;
            }
        }
    }
    -1
}

/// Entrypoint for `sift_tbl_v2_init`.
pub fn sift_rs_tbl_v2_init() {
    crate::host::sift_shm_manifest_register_drop(
        Some(crate::lock::tier1::sift_tbl_rowlock_drop_rel),
        Some(crate::lock::tier1::sift_tbl_rowlock_drop_db),
    );
    // SAFETY: invokes module initialization hooks once at `_PG_init`.
    unsafe {
        sift_tbl_f2_locks_init();
        sift_col_delta_fold_install();
        sift_tbl_f2_cost_hook_init();
        sift_epq_init();
    }
    crate::f2::scan_prune::sift_rs_tbl_f2_prune_init();
}

/// Entrypoint for `sift_upgrade_table(regclass)`.
///
/// # Safety
/// `upgraded_out` and `err` must be valid writable pointers.
pub unsafe fn sift_rs_upgrade_table(
    relid: u32,
    upgraded_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let rel = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
        // SAFETY: opens target relation under AccessExclusiveLock with ACL_MAINTAIN.
        unsafe { upg_open_try(relid, output, eb) }
    })?;
    let mut peek = CR3MetaPeek::default();
    unsafe { upg_peek_try(rel, &mut peek) }?;
    if peek.status == SIFT_FMT_OTHER as i32 {
        // SAFETY: returns valid NUL-terminated relation name and module version.
        // SAFETY: returns static NUL-terminated version string.
        let (rname, mver) = unsafe {
            (
                cstr_str(sift_r3_host_rel_name(rel)),
                cstr_str(upg_module_version()),
            )
        };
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
        // SAFETY: raises `SIFT_CORRUPT` inside `SIFT_HOST_TRY`.
        let st = unsafe { upg_corrupt_try(rel, msg.as_ptr(), &mut eb) };
        return Err(err_from_buf(st, &eb));
    }
    let mut major = 0u16;
    unsafe { upg_resolve_major_try(rel, &mut major) }?;
    if major == SIFT_FORMAT2_MAJOR {
        let why = CString::new("is already on Format 2.0").unwrap_or_default();
        unsafe { upg_left_as_is_try(rel, why.as_ptr()) }?;
        // SAFETY: caller provides writable `upgraded_out`.
        unsafe { *upgraded_out = false };
        return Ok(());
    }
    unsafe { upg_execute_try(rel) }?;
    // SAFETY: caller provides writable `upgraded_out`.
    unsafe { *upgraded_out = true };
    Ok(())
}
