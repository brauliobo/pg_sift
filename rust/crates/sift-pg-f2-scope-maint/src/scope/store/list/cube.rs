pub use crate::f2::scope::common::CSiftScopeListCubeGroup;
pub use crate::f2::scope::common::{SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL};
use core::mem::size_of;
const _: () = assert!(size_of::<CSiftScopeListCubeGroup>() == 22);
pub use crate::scope::store::list::cube_overlay::ListCubeDeltaOverlay;
pub use crate::scope::store::list::cube_overlay::list_cube_overlay;
use crate::scope::store::list::cube_rt::sift_f2b_hook_list_cube_attach_run;
pub use crate::scope::store::list::cube_rt::{ScopeSectionSlcSource, list_cube_clean, open_list_cube};
pub(crate) unsafe fn sift_rs_f2b_list_cube_attach(
    scan: *mut sift_abi::HostIndexScan,
    b: *mut crate::cube::abi::RustScopeBuild,
    legacy_f2: bool,
    excl_leaf: i32,
    first: u32,
    end: u32,
    key_shard_id: u32,
    key_shard_n: u32,
) -> Result<(), sift_host::SiftError> {
    if legacy_f2 {
        return Ok(());
    }
    unsafe { sift_f2b_hook_list_cube_attach_run(scan.cast(), b, excl_leaf, first, end, key_shard_id, key_shard_n) }
}
pub(crate) use crate::scope::store::list::cube_rt::sift_f2b_hook_list_cube_layout_run as sift_rs_f2b_list_cube_layout;
