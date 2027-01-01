crate::agg_plan_hooks! {
    sys_shm: SysShmHooks;
    [] safe fn sift_maint_effective_max(configured: i32, max_worker_processes: i32, bgworkers_other: i32) -> i32;
    [unsafe ] unsafe fn sift_shm_dhash_insert_capped(loc: &sift_pg_table::types::CDHashLocal, key: &[u8], hash: u64, shard_cap: u32, mutate: &mut dyn FnMut(&[core::cell::Cell<u8>], bool)) -> bool;
    [unsafe ] unsafe fn sift_shm_dhash_visit(loc: &sift_pg_table::types::CDHashLocal, key: &[u8], hash: u64, visit: &mut dyn FnMut(&[core::cell::Cell<u8>])) -> bool;
}
