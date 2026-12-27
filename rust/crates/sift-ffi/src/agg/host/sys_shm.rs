//! `sift-ffi` targets of the aggregate planner's host table: sys shm.

use sift_pg_agg_plan::hooks::SysShmHooks;

pub const SYS_SHM: SysShmHooks = SysShmHooks {
    sift_maint_db_mark_rescan: crate::sys::shm::maint_db::sift_maint_db_mark_rescan,
    sift_maint_effective_max: crate::sys::shm::maint_db::sift_maint_effective_max,
    sift_rs_qset_add: crate::sys::shm::quar_qset::sift_rs_qset_add,
    sift_shm_dhash_insert_capped: {
        unsafe fn sift_shm_dhash_insert_capped(
            a0: *mut core::ffi::c_void,
            a1: *const core::ffi::c_void,
            a2: u64,
            a3: u32,
            a4: sift_pg_agg_abi::sys_shm_shm_dhash::MutateFn,
            a5: *mut core::ffi::c_void,
        ) -> bool {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::shm::shm_dhash::sift_shm_dhash_insert_capped(
                    a0.cast(),
                    a1,
                    a2,
                    a3,
                    a4,
                    a5,
                )
            }
        }
        sift_shm_dhash_insert_capped
    },
    sift_shm_dhash_visit: {
        unsafe fn sift_shm_dhash_visit(
            a0: *mut core::ffi::c_void,
            a1: *const core::ffi::c_void,
            a2: u64,
            visit: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *mut core::ffi::c_void)>,
            arg: *mut core::ffi::c_void,
        ) -> bool {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::shm::shm_dhash::sift_shm_dhash_visit(a0.cast(), a1, a2, visit, arg)
            }
        }
        sift_shm_dhash_visit
    },
};
