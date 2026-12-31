use super::crt_host::guarded;
use crate::sys::csys::vis::{self, Visibility};
use sift_pg_agg_plan::hooks::SysCsysHooks;
use sift_pg_base::pg::{OnRelation, pg_try_call};
pub const SYS_CSYS: SysCsysHooks = SysCsysHooks {
    sift_par_pool_threads: crate::sys::csys::par_pool::sift_par_pool_threads,
    sift_par_pool_usable: crate::sys::csys::par_pool::sift_par_pool_usable,
    note_mapped_bytes: crate::sys::csys::shm_dsmreg::note_mapped_bytes,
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
    vis_end: |v| unsafe {
        let Some(mut v) = Visibility::of(v.cast()) else { return Ok(()) };
        v.end().on_relation(&*v.heap())
    },
    vis_begin: |v, heap, snapshot, index, dir_version| unsafe {
        vis::begin(v.cast(), heap, snapshot, index, dir_version).on_relation(&*heap)
    },
    vis_blocks_allvisible: |v, blocks, bits| unsafe {
        let Some(mut v) = Visibility::of(v.cast()) else { return Ok(()) };
        v.visible_blocks(blocks, bits).on_relation(&*v.heap())
    },
    sift_vis_fetch: |v, tid, slot| unsafe { crate::sys::csys::vis_entry::sift_vis_fetch(v.cast(), tid, slot) },
    vis_filter_page: |v, blk, rows| unsafe {
        let Some(mut v) = Visibility::of(v.cast()) else { return Ok(()) };
        v.filter_page(blk, rows).map(drop).on_relation(&*v.heap())
    },
};
