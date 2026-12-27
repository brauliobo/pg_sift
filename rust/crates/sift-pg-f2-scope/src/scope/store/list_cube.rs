//! Live Rust FFI implementation replacing `src/col/f2/scope/list_cube.c`.

use core::ffi::c_void;
use core::mem::size_of;

pub use crate::f2::scope::common::{SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL};

/// Exact C ABI layout of `SiftScopeListCubeGroup` (22 bytes).
pub use crate::f2::scope::exec::run::abi::CSiftScopeListCubeGroup;

const _: () = assert!(size_of::<CSiftScopeListCubeGroup>() == 22);

use super::list_cube_rt::{sift_f2b_hook_list_cube_attach_run, sift_f2b_hook_list_cube_clean};

/// Replaces `sift_f2s_list_cube_attach` (`src/col/f2/scope/list_cube.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_list_cube_attach(
    scan: *mut c_void,
    b: *mut crate::cube::abi::RustScopeBuild,
    legacy_f2: bool,
    excl_leaf: i32,
    first: u32,
    end: u32,
    key_shard_id: u32,
    key_shard_n: u32,
    buf: *mut c_void,
) -> Result<(), sift_host::SiftError> {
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
}

/// Replaces `sift_f2_scope_list_cube_clean` (`src/col/f2/scope/list_cube.c`).
///
/// # Safety
/// `sc` may be null or a valid `SiftF2Scope` pointer.
pub(crate) unsafe fn sift_f2_scope_list_cube_clean(sc: *const sift_abi::HostScope) -> bool {
    if sc.is_null() {
        return false;
    }
    // SAFETY: inspects cleanliness flags on `sc` (infallible).
    unsafe { sift_f2b_hook_list_cube_clean(sc.cast()) }
}

pub(crate) use super::list_cube_rt::sift_f2b_hook_list_cube_layout_run as sift_rs_f2b_list_cube_layout;
