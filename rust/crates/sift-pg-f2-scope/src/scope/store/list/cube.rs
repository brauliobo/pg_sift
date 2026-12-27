pub use crate::f2::scope::common::{SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL};
pub use crate::f2::scope::exec::run::abi::CSiftScopeListCubeGroup;
use core::ffi::c_void;
use core::mem::size_of;
use sift_pg_base::host_result;
const _: () = assert!(size_of::<CSiftScopeListCubeGroup>() == 22);
use crate::scope::store::list::cube_rt::{
    sift_f2b_hook_list_cube_attach_run, sift_f2b_hook_list_cube_clean,
};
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
    unsafe {
        host_result!(sift_f2b_hook_list_cube_attach_run(
            scan,
            b,
            excl_leaf,
            first,
            end,
            key_shard_id,
            key_shard_n,
            buf
        ))
    }
}
pub(crate) unsafe fn sift_f2_scope_list_cube_clean(sc: *const sift_abi::HostScope) -> bool {
    if sc.is_null() {
        return false;
    }
    unsafe { sift_f2b_hook_list_cube_clean(sc.cast()) }
}
pub(crate) use crate::scope::store::list::cube_rt::sift_f2b_hook_list_cube_layout_run as sift_rs_f2b_list_cube_layout;
