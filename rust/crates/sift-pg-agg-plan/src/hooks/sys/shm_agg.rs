crate::agg_plan_hooks! {
    sys_shm_agg: SysShmAggHooks;
    [] safe fn join_rels_have_index(root: *mut core::ffi::c_void, relids: *mut core::ffi::c_void) -> Result<bool, sift_host::SiftError>;
    [unsafe ] unsafe fn invoke_ext(cb: sift_pg_agg_abi::sys::shm_agg_join::PgExtCb, ctx: *mut core::ffi::c_void, a2: (u32, u64, u64, core::ffi::c_int), in_u64: &[u64], in_i32: &[i32], io_u8: &mut [u8], out: &mut [u64; 4], eb: &mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
}
