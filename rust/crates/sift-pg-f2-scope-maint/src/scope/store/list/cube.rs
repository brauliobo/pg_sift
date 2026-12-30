pub use crate::f2::scope::common::CSiftScopeListCubeGroup;
pub use crate::f2::scope::common::{SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL};
use crate::scope::store::structs::ScopeHandle;
use core::mem::size_of;
const _: () = assert!(size_of::<CSiftScopeListCubeGroup>() == 22);
pub use crate::scope::store::list::cube_overlay::ListCubeDeltaOverlay;
use crate::scope::store::list::cube_overlay::sift_f2b_hook_list_cube_overlay;
use crate::scope::store::list::cube_rt::{
    sift_f2b_hook_list_cube_attach_run, sift_f2b_hook_list_cube_clean, sift_f2b_hook_list_cube_read_raw,
};
pub(crate) unsafe fn sift_rs_f2b_list_cube_attach(
    scan: *mut sift_abi::HostIndexScan,
    b: *mut crate::cube::abi::RustScopeBuild,
    legacy_f2: bool,
    excl_leaf: i32,
    first: u32,
    end: u32,
    key_shard_id: u32,
    key_shard_n: u32,
    buf: *mut u8,
) -> Result<(), sift_host::SiftError> {
    if legacy_f2 {
        return Ok(());
    }
    unsafe { sift_f2b_hook_list_cube_attach_run(scan.cast(), b, excl_leaf, first, end, key_shard_id, key_shard_n, buf) }
}
pub unsafe fn sift_f2_scope_list_cube_clean(sc: *const sift_abi::HostScope) -> bool {
    if sc.is_null() {
        return false;
    }
    unsafe { sift_f2b_hook_list_cube_clean(sc.cast()) }
}
pub unsafe fn sift_f2_scope_list_cube_read_raw(sc: *const sift_abi::HostScope) -> Option<Vec<u8>> {
    unsafe { sc.cast::<ScopeHandle>().as_ref() }.and_then(|sc| sift_f2b_hook_list_cube_read_raw(sc, false))
}
pub unsafe fn sift_f2_scope_member_list_cube_read_raw(sc: *const sift_abi::HostScope) -> Option<Vec<u8>> {
    unsafe { sc.cast::<ScopeHandle>().as_ref() }.and_then(|sc| sift_f2b_hook_list_cube_read_raw(sc, true))
}
pub unsafe fn sift_f2_scope_list_cube_overlay(
    sc: *const sift_abi::HostScope,
    gi: u8,
    keys: &[i64],
    ranged: bool,
    t_lo: i32,
    t_hi: i32,
    is_day: bool,
) -> Option<ListCubeDeltaOverlay> {
    if sc.is_null() {
        return None;
    }
    unsafe { sift_f2b_hook_list_cube_overlay(sc.cast(), gi, keys, ranged, t_lo, t_hi, is_day) }
}
pub(crate) use crate::scope::store::list::cube_rt::sift_f2b_hook_list_cube_layout_run as sift_rs_f2b_list_cube_layout;
