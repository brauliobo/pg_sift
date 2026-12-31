use sift_pg_agg_plan::hooks::SysShmHooks;
pub const SYS_SHM: SysShmHooks = SysShmHooks {
    sift_maint_effective_max: crate::sys::maint::runtime::effective_max,
    sift_rs_qset_add: crate::sys::shm::quar_qset::sift_rs_qset_add,
    sift_shm_dhash_insert_capped: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_insert_capped(a0.cast(), a1.cast(), a2, a3, a4, a5.cast())
    },
    sift_shm_dhash_visit: |a0, a1, a2, visit, arg| unsafe {
        crate::sys::shm::dhash::sift_shm_dhash_visit(a0.cast(), a1.cast(), a2, visit, arg)
    },
};
