//! Hooks into `sift-ffi`: sys.

crate::agg_plan_hooks! {
    sys: SysHooks;
    [] safe fn agg_hash_bytes(bytes: &[u8]) -> u64;
}
