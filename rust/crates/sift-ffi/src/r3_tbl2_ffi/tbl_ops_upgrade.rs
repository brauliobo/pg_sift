//! Live C-ABI cutover for `src/table/f2/ops.c` and `src/table/f2/upgrade.c`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::r3_tbl2_ffi::{R3_ERR_FEATURE_NOT_SUPPORTED, cstr_str, err_from_buf, raise_pg_err};

const SIFT_FORMAT2_MAJOR: u16 = 2;
const SIFT_FMT_OTHER: c_int = 2;
const SIFT_FMT_BAD: c_int = 3;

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

use crate::r3_tbl2_ffi::pg_leaf::aux::{
    ops_has_unkeyed_part_try as sift_r3_ops_has_unkeyed_part_try,
    ops_key_leaf_info as sift_r3_ops_key_leaf_info, ops_leaf_top_key as sift_r3_ops_leaf_top_key,
    ops_row_state_read_try as sift_r3_ops_row_state_read_try,
    ops_store_open_try as sift_r3_ops_store_open_try, upg_corrupt_try as sift_r3_upg_corrupt_try,
    upg_execute_try as sift_r3_upg_execute_try, upg_left_as_is_try as sift_r3_upg_left_as_is_try,
    upg_module_version as sift_r3_upg_module_version, upg_open_try as sift_r3_upg_open_try,
    upg_peek_try as sift_r3_upg_peek_try, upg_resolve_major_try as sift_r3_upg_resolve_major_try,
};

use crate::r3_tbl2_ffi::pg_leaf::cd_fold::sift_col_delta_fold_install;
use crate::r3_tbl2_ffi::pg_leaf::lock::sift_tbl_f2_locks_init;

unsafe extern "C" {
    fn sift_tbl_f2_cost_hook_init();
    fn sift_epq_init();
    fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
}

/// Entrypoint for `options_unapplied` in `table/f2/ops.c`.
///
/// # Safety
/// `rel`, `unapplied_out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_f2_options_unapplied(
    rel: *mut c_void,
    unapplied_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut nkey: c_int = 0;
        let mut has_paths = false;
        let mut store: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: opens F2 store inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_ops_store_open_try(rel, &mut nkey, &mut has_paths, &mut store, eb) }
        })?;
        let mut unkeyed = false;
        if nkey > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: inspects partitions for `SIFT_PART_FLAG_UNKEYED` inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_ops_has_unkeyed_part_try(rel, &mut unkeyed, eb) }
            })?;
        }
        let mut unapplied = unkeyed;
        if !unapplied && has_paths {
            let mut ready = false;
            crate::guard::host_try(|eb| {
                // SAFETY: checks `sift_rs_tbl_f2_paths_ready` directly in Rust.
                unsafe {
                    crate::r3_tbl2_ffi::tbl_defaults_paths::sift_rs_tbl_f2_paths_ready(
                        rel, store, &mut ready, eb,
                    )
                }
            })?;
            unapplied = !ready;
        }
        // SAFETY: caller provides writable `unapplied_out`.
        unsafe { *unapplied_out = unapplied };
        Ok(())
    })
}

/// Entrypoint for `row_ends` in `table/f2/ops.c`.
///
/// # Safety
/// All output pointers and `err` must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_row_ends(
    rel: *mut c_void,
    tid: u64,
    xmin: *mut u32,
    cmin: *mut u32,
    xmax: *mut u32,
    cmax: *mut u32,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut rs = CR3RowState::default();
        crate::guard::host_try(|eb| {
            // SAFETY: reads row state inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_ops_row_state_read_try(rel, tid, &mut rs, eb) }
        })?;
        // SAFETY: caller provides writable output pointers.
        unsafe {
            *xmin = rs.xmin;
            *cmin = rs.cmin;
            *xmax = rs.xmax;
            *cmax = rs.cmax;
            *found_out = rs.found;
        }
        Ok(())
    })
}

/// Entrypoint for `tbl_key_leaf` in `table/f2/ops.c`.
///
/// # Safety
/// `st` and `key` (of `len` bytes when `len > 0`) must be valid.
pub(crate) unsafe fn sift_rs_tbl_f2_key_leaf(
    st: *const c_void,
    att: c_int,
    key: *const c_char,
    len: c_int,
) -> c_int {
    let mut first: c_int = -1;
    let mut ncols: c_int = 0;
    // SAFETY: reads `path_first[att]` and `ncols` from `SiftF2Store`.
    if !unsafe { sift_r3_ops_key_leaf_info(st, att, &mut first, &mut ncols) } || first < 0 {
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
        let mut kptr: *const c_char = ptr::null();
        let mut klen: c_int = 0;
        // SAFETY: inspects `leaf_attno[c]` and `sift_f2_def_top_key(&path_def[c])`.
        let has_top =
            unsafe { sift_r3_ops_leaf_top_key(st, c, &mut leaf_att, &mut kptr, &mut klen) };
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
pub(crate) fn sift_rs_tbl_v2_init() {
    crate::tbc_rest_ffi::shm_manifest_epoch::sift_shm_manifest_register_drop(
        Some(crate::r3_tbl2_ffi::lock_tier1::sift_tbl_rowlock_drop_rel),
        Some(crate::r3_tbl2_ffi::lock_tier1::sift_tbl_rowlock_drop_db),
    );
    // SAFETY: invokes module initialization hooks once at `_PG_init`.
    unsafe {
        sift_tbl_f2_locks_init();
        sift_col_delta_fold_install();
        sift_tbl_f2_cost_hook_init();
        sift_epq_init();
    }
    crate::r3_tbl2_ffi::tbl_scan_prune::sift_rs_tbl_f2_prune_init();
}

/// Entrypoint for `sift_upgrade_table(regclass)`.
///
/// # Safety
/// `upgraded_out` and `err` must be valid writable pointers.
pub(crate) unsafe fn sift_rs_upgrade_table(
    relid: u32,
    upgraded_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let mut rel: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: opens target relation under AccessExclusiveLock with ACL_MAINTAIN.
            unsafe { sift_r3_upg_open_try(relid, &mut rel, eb) }
        })?;
        let mut peek = CR3MetaPeek::default();
        crate::guard::host_try(|eb| {
            // SAFETY: peeks format metapage inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_upg_peek_try(rel, &mut peek, eb) }
        })?;
        if peek.status == SIFT_FMT_OTHER {
            // SAFETY: returns valid NUL-terminated relation name and module version.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            // SAFETY: returns static NUL-terminated version string.
            let mver = unsafe { cstr_str(sift_r3_upg_module_version()) };
            return Err(raise_pg_err(
                R3_ERR_FEATURE_NOT_SUPPORTED,
                &format!(
                    "sift_table \"{rname}\" has format major {}, which this build (pg_sift {mver}) does not upgrade",
                    peek.major
                ),
                None,
                Some("Dump and restore the table with the pg_sift release that wrote it."),
            ));
        }
        if peek.status == SIFT_FMT_BAD {
            let msg = CString::new("Block 0 is not a metapage.").unwrap_or_default();
            // SAFETY: raises `SIFT_CORRUPT` inside `SIFT_HOST_TRY`.
            let st = unsafe { sift_r3_upg_corrupt_try(rel, msg.as_ptr(), &mut eb) };
            return Err(err_from_buf(st, &eb));
        }
        let mut major = 0u16;
        crate::guard::host_try(|eb| {
            // SAFETY: resolves format major inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_upg_resolve_major_try(rel, &mut major, eb) }
        })?;
        if major == SIFT_FORMAT2_MAJOR {
            let why = CString::new("is already on Format 2.0").unwrap_or_default();
            crate::guard::host_try(|eb| {
                // SAFETY: emits NOTICE and closes relation inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_upg_left_as_is_try(rel, why.as_ptr(), eb) }
            })?;
            // SAFETY: caller provides writable `upgraded_out`.
            unsafe { *upgraded_out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: executes Format 2.0 rewrite and swap with NOTICE inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_upg_execute_try(rel, eb) }
        })?;
        // SAFETY: caller provides writable `upgraded_out`.
        unsafe { *upgraded_out = true };
        Ok(())
    })
}
