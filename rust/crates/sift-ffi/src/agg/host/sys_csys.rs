//! `sift-ffi` targets of the aggregate planner's host table: sys csys.

use sift_pg_agg_plan::hooks::SysCsysHooks;

pub const SYS_CSYS: SysCsysHooks = SysCsysHooks {
    sift_par_pool_threads: crate::sys::csys::par_pool::sift_par_pool_threads,
    sift_par_pool_usable: crate::sys::csys::par_pool::sift_par_pool_usable,
    sift_dsm_note_mapped_bytes: crate::sys::csys::shm_dsmreg::sift_dsm_note_mapped_bytes,
    sift_store_ops_any: crate::sys::csys::store_ops::sift_store_ops_any,
    sift_store_ops_at: {
        extern "C" fn sift_store_ops_at(a0: core::ffi::c_int) -> *const core::ffi::c_void {
            crate::sys::csys::store_ops::sift_store_ops_at(a0).cast()
        }
        sift_store_ops_at
    },
    sift_store_ops_count: crate::sys::csys::store_ops::sift_store_ops_count,
    sift_store_ops_may_own: crate::sys::csys::store_ops::sift_store_ops_may_own,
    sift_store_table_col_exact: crate::sys::csys::store_qual::sift_store_table_col_exact,
    sift_vis_end: {
        unsafe extern "C" fn sift_vis_end(a0: *mut core::ffi::c_void) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::csys::vis::sift_vis_end(a0.cast()) }
        }
        sift_vis_end
    },
    sift_vis_begin: {
        unsafe extern "C" fn sift_vis_begin(
            a0: *mut core::ffi::c_void,
            a1: *mut sift_abi::HostRel,
            a2: *mut sift_abi::HostSnap,
            a3: *mut sift_abi::HostRel,
            a4: u32,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::csys::vis_entry::sift_vis_begin(a0.cast(), a1, a2, a3, a4) }
        }
        sift_vis_begin
    },
    sift_vis_blocks_allvisible: {
        unsafe extern "C" fn sift_vis_blocks_allvisible(
            a0: *mut core::ffi::c_void,
            a1: *const u32,
            a2: u32,
            a3: *mut u64,
        ) {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe {
                crate::sys::csys::vis_entry::sift_vis_blocks_allvisible(a0.cast(), a1, a2, a3)
            }
        }
        sift_vis_blocks_allvisible
    },
    sift_vis_fetch: {
        unsafe extern "C" fn sift_vis_fetch(
            a0: *mut core::ffi::c_void,
            a1: *mut core::ffi::c_void,
            a2: *mut core::ffi::c_void,
        ) -> bool {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::csys::vis_entry::sift_vis_fetch(a0.cast(), a1, a2.cast()) }
        }
        sift_vis_fetch
    },
    sift_vis_filter_page: {
        unsafe extern "C" fn sift_vis_filter_page(
            a0: *mut core::ffi::c_void,
            a1: u32,
            a2: *mut u64,
        ) -> core::ffi::c_int {
            // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
            unsafe { crate::sys::csys::vis_entry::sift_vis_filter_page(a0.cast(), a1, a2) }
        }
        sift_vis_filter_page
    },
};
