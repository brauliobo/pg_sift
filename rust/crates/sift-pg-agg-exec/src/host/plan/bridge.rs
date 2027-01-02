//! Hooks into `sift-ffi`'s plan side.

crate::agg_exec_hooks! {
    plan_bridge: PlanBridgeHooks;
    #[cfg(feature = "host-pg")] [] safe fn root_pg_call(op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], sift_host::SiftError>;
    #[cfg(feature = "host-pg")] [unsafe ] safe_raw fn sift_f4_datum_wide(d: usize) -> f64;
    #[cfg(feature = "host-pg")] [unsafe ] safe_raw fn sift_hash_budget() -> u64;
}
