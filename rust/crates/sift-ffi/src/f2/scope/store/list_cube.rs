//! Live Rust FFI implementation replacing `src/col/f2/scope/list_cube.c`.

use core::ffi::c_void;
use core::mem::size_of;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;

pub use crate::f2::scope::common::SIFT_SLC_MAX_GROUPS;
pub use crate::f2::scope::common::SIFT_SLC_MAX_STR;
pub use crate::f2::scope::common::SIFT_SLC_MAX_VAL;

/// Exact C ABI layout of `SiftScopeListCubeGroup` (22 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeListCubeGroup {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: u8,
    pub pad0: [u8; 3],
    pub str_leaf: [u16; SIFT_SLC_MAX_STR],
    pub val_leaf: [u16; SIFT_SLC_MAX_VAL],
    pub val_is_float: [u8; SIFT_SLC_MAX_VAL],
    pub pad1: [u8; 2],
}

const _: () = assert!(size_of::<CSiftScopeListCubeGroup>() == 22);

use super::list_cube_rt::{
    sift_f2b_hook_list_cube_attach_run, sift_f2b_hook_list_cube_clean,
    sift_f2b_hook_list_cube_layout_run,
};

/// Replaces `sift_f2s_list_cube_attach` (`src/col/f2/scope/list_cube.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_list_cube_attach(
    scan: *mut c_void,
    b: *mut c_void,
    legacy_f2: bool,
    excl_leaf: i32,
    first: u32,
    end: u32,
    key_shard_id: u32,
    key_shard_n: u32,
    buf: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if legacy_f2 {
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: builds list cube section and attaches to `b` inside `SIFT_HOST_TRY`.
            unsafe {
                sift_f2b_hook_list_cube_attach_run(
                    scan,
                    b,
                    excl_leaf,
                    first,
                    end,
                    key_shard_id,
                    key_shard_n,
                    buf,
                    eb,
                )
            }
        })
    })
}

/// Replaces `sift_f2_scope_list_cube_clean` (`src/col/f2/scope/list_cube.c`).
///
/// # Safety
/// `sc` may be null or a valid `SiftF2Scope` pointer.
pub(crate) unsafe fn sift_f2_scope_list_cube_clean(sc: *const c_void) -> bool {
    if sc.is_null() {
        return false;
    }
    // SAFETY: inspects cleanliness flags on `sc` (infallible).
    unsafe { sift_f2b_hook_list_cube_clean(sc) }
}

/// Replaces `sift_f2s_list_cube_layout` (`src/col/f2/scope/list_cube.c`).
///
/// # Safety
/// `meta`, `out`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_f2b_list_cube_layout(
    meta: *const c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: parses list cube header into `SiftF2ScopeLayout`.
            unsafe { sift_f2b_hook_list_cube_layout_run(meta, out, eb) }
        })
    })
}
