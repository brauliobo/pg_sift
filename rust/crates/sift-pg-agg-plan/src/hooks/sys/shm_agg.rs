//! Hooks into `sift-ffi`: sys shm agg.

crate::agg_plan_hooks! {
    sys_shm_agg: SysShmAggHooks;
    [] safe fn call_join(entry: u32, args: &[u64]) -> Result<u64, sift_host::SiftError>;
    [unsafe ] unsafe fn invoke_ext(cb: sift_pg_agg_abi::sys::shm_agg_join::PgExtCb, ctx: *mut core::ffi::c_void, a2: (u32, u64, u64, core::ffi::c_int), in_u64: &[u64], in_i32: &[i32], io_u8: &mut [u8], out: &mut [u64; 4], eb: &mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [] safe fn cb_mutate_pair_var(ctx: *mut core::ffi::c_void, n: u64) -> Result<u64, sift_host::SiftError>;
    [] safe fn cb_mutate_unnulled(n: u64) -> Result<u64, sift_host::SiftError>;
    [] safe fn cb_mutate_strip_covered(ctx: *mut core::ffi::c_void, n: u64) -> Result<u64, sift_host::SiftError>;
    [] safe fn cb_mutate_subst_values(ctx: *mut core::ffi::c_void, n: u64) -> Result<u64, sift_host::SiftError>;
    [] safe fn cb_walk_subplan_may_vary(ctx: *mut core::ffi::c_void, n: u64) -> Result<bool, sift_host::SiftError>;
    [] safe fn cb_mutate_subst_vars(ctx: *mut core::ffi::c_void, n: u64) -> Result<u64, sift_host::SiftError>;
    [] safe fn cb_mutate_pgexpr_fact_var(ctx: *mut core::ffi::c_void, node: u64) -> Result<u64, sift_host::SiftError>;
}
