use super::crt_host::guarded;
use crate::sys::csys::vis::{self, Visibility};
use sift_pg_agg_plan::hooks::SysCsysHooks;
use sift_pg_base::pg::{OnRelation, pg_try_call};
pub const SYS_CSYS: SysCsysHooks = SysCsysHooks {
    sift_par_pool_threads: crate::sys::csys::par_pool::sift_par_pool_threads,
    sift_par_pool_usable: crate::sys::csys::par_pool::sift_par_pool_usable,
    sift_par_pool_start: crate::sys::csys::par_pool::sift_par_pool_start,
    sift_par_pool_wait: crate::sys::crt::host::par::sift_par_pool_wait,
    keyed_shm_attach: crate::sys::shm::keyed::attach,
    keyed_shm_probes: crate::sys::shm::keyed::probes,
    keyed_shm_size: crate::sys::shm::keyed::size,
    keyed_shm_epochs: crate::sys::shm::keyed::epochs,
    keyed_shm_bump_expr: crate::sys::shm::keyed::bump_expr,
    keyed_shm_bump_type: crate::sys::shm::keyed::bump_type,
    keyed_shm_scope_lock: crate::sys::shm::keyed::scope_lock,
    keyed_shm_scope_unlock: crate::sys::shm::keyed::scope_unlock,
    keyed_shm_generation: crate::sys::shm::keyed::generation,
    note_mapped_bytes: crate::sys::csys::shm_dsmreg::note_mapped_bytes,
    sift_store_ops_any: crate::sys::csys::store::sift_store_ops_any,
    sift_store_ops_at: |a0| crate::sys::csys::store::sift_store_ops_at(a0).cast(),
    sift_store_ops_count: crate::sys::csys::store::sift_store_ops_count,
    sift_store_ops_may_own: crate::sys::csys::store::sift_store_ops_may_own,
    store_table_col_exact: guarded!(|schema, attno| crate::sys::csys::store_qual::sift_store_table_col_exact(
        schema, attno
    )),
    vis_end: |v| unsafe {
        let Some(mut v) = Visibility::of((!v.is_null()).then(|| &mut *v.cast())) else { return Ok(()) };
        v.end().on_relation(&*v.heap())
    },
    vis_begin: |v, heap, snapshot, index, dir_version| unsafe {
        vis::begin(&mut *v.cast(), &*heap, snapshot.as_ref(), index.as_ref(), dir_version).on_relation(&*heap)
    },
    vis_blocks_allvisible: |v, blocks, bits| unsafe {
        let Some(mut v) = Visibility::of((!v.is_null()).then(|| &mut *v.cast())) else { return Ok(()) };
        v.visible_blocks(blocks, bits).on_relation(&*v.heap())
    },
    sift_vis_fetch: |v, tid, slot| unsafe { crate::sys::csys::vis_entry::sift_vis_fetch(v.cast(), tid, slot) },
    vis_filter_page: |v, blk, rows| unsafe {
        let Some(mut v) = Visibility::of((!v.is_null()).then(|| &mut *v.cast())) else { return Ok(()) };
        v.filter_page(blk, rows).map(drop).on_relation(&*v.heap())
    },
};
