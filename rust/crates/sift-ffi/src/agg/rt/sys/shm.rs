use sift_pg_agg_plan::hooks::SysShmHooks;
pub const SYS_SHM: SysShmHooks = SysShmHooks {
    sift_maint_effective_max: crate::sys::maint::runtime::effective_max,
    sift_shm_dhash_insert_capped: crate::sys::shm::dhash::sift_shm_dhash_insert_capped,
    sift_shm_dhash_visit: crate::sys::shm::dhash::sift_shm_dhash_visit,
};
