use super::crt_host::guarded;
use sift_pg_agg_plan::hooks::SysCsysHooks;
use sift_pg_base::host_result;
use sift_pg_base::pg::{OnRelation, pg_try_call};
pub const SYS_CSYS: SysCsysHooks = SysCsysHooks {
    sift_par_pool_threads: crate::sys::csys::par_pool::sift_par_pool_threads,
    sift_par_pool_usable: crate::sys::csys::par_pool::sift_par_pool_usable,
    sift_dsm_note_mapped_bytes: crate::sys::csys::shm_dsmreg::sift_dsm_note_mapped_bytes,
    sift_store_ops_any: crate::sys::csys::store::sift_store_ops_any,
    sift_store_ops_at: {
        extern "C" fn sift_store_ops_at(a0: core::ffi::c_int) -> *const sift_abi::handles::SiftStoreOps {
            crate::sys::csys::store::sift_store_ops_at(a0).cast()
        }
        sift_store_ops_at
    },
    sift_store_ops_count: crate::sys::csys::store::sift_store_ops_count,
    sift_store_ops_may_own: crate::sys::csys::store::sift_store_ops_may_own,
    store_table_col_exact: guarded!(|schema, attno| crate::sys::csys::store_qual::sift_store_table_col_exact(
        schema, attno
    )),
    vis_end: guarded!(|v| crate::sys::csys::vis::sift_vis_end(v.cast())),
    vis_begin: |v, heap, snapshot, index, dir_version| unsafe {
        host_result!(crate::sys::csys::vis::sift_rs_vis_begin(v.cast(), heap, snapshot, index, dir_version))
            .on_relation(&*heap)
    },
    vis_blocks_allvisible: |v, blocks, n, bits| unsafe {
        let v = v.cast::<crate::sys::csys::vis::CSiftVis>();
        host_result!(crate::sys::csys::vis::sift_rs_vis_blocks_allvisible(v, blocks, n, bits)).on_relation(&*(*v).heap)
    },
    sift_vis_fetch: {
        unsafe extern "C" fn sift_vis_fetch(
            a0: *mut sift_abi::handles::SiftVis,
            a1: *mut core::ffi::c_void,
            a2: *mut sift_abi::HostSlot,
        ) -> bool {
            unsafe { crate::sys::csys::vis_entry::sift_vis_fetch(a0.cast(), a1, a2.cast()) }
        }
        sift_vis_fetch
    },
    vis_filter_page: |v, blk, offmask| unsafe {
        let v = v.cast::<crate::sys::csys::vis::CSiftVis>();
        host_result!(crate::sys::csys::vis::sift_rs_vis_filter_page(v, blk, offmask, &mut 0)).on_relation(&*(*v).heap)
    },
};
