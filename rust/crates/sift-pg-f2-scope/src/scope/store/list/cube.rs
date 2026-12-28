pub use crate::f2::scope::common::{SIFT_SLC_MAX_GROUPS, SIFT_SLC_MAX_STR, SIFT_SLC_MAX_VAL};
pub use crate::f2::scope::exec::run::abi::CSiftScopeListCubeGroup;
use core::ffi::c_void;
use core::mem::size_of;
const _: () = assert!(size_of::<CSiftScopeListCubeGroup>() == 22);
use crate::scope::store::list::cube_rt::{
    SiftF2bHookListCubeAttachRunArgs, sift_f2b_hook_list_cube_attach_run,
    sift_f2b_hook_list_cube_clean,
};
pub(crate) struct SiftRsF2bListCubeAttachArgs {
    pub(crate) scan: *mut c_void,
    pub(crate) b: *mut crate::cube::abi::RustScopeBuild,
    pub(crate) legacy_f2: bool,
    pub(crate) excl_leaf: i32,
    pub(crate) first: u32,
    pub(crate) end: u32,
    pub(crate) key_shard_id: u32,
    pub(crate) key_shard_n: u32,
    pub(crate) buf: *mut c_void,
}
pub(crate) unsafe fn sift_rs_f2b_list_cube_attach(
    SiftRsF2bListCubeAttachArgs {
        scan,
        b,
        legacy_f2,
        excl_leaf,
        first,
        end,
        key_shard_id,
        key_shard_n,
        buf,
    }: SiftRsF2bListCubeAttachArgs,
) -> Result<(), sift_host::SiftError> {
    if legacy_f2 {
        return Ok(());
    }
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            sift_f2b_hook_list_cube_attach_run(SiftF2bHookListCubeAttachRunArgs {
                scan_ptr: scan,
                b,
                excl_leaf,
                first,
                end,
                ksid: key_shard_id,
                ksn: key_shard_n,
                buf,
                err: __err,
            })
        })
    }
}
pub(crate) unsafe fn sift_f2_scope_list_cube_clean(sc: *const sift_abi::HostScope) -> bool {
    if sc.is_null() {
        return false;
    }
    unsafe { sift_f2b_hook_list_cube_clean(sc.cast()) }
}
pub(crate) use crate::scope::store::list::cube_rt::sift_f2b_hook_list_cube_layout_run as sift_rs_f2b_list_cube_layout;
