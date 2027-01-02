use sift_pg_agg_plan::hooks::SysCrtHostHooks;
use sift_pg_base::pg::pg_try_call;
/// A function of the runtime that raises, as one that returns the error.
macro_rules! guarded {
    (|$($arg:ident),*| $call:expr) => {
        |$($arg),*| {
            #[allow(unused_unsafe)]
            pg_try_call(|| unsafe { $call })
        }
    };
}
pub(super) use guarded;
pub const SYS_CRT_HOST: SysCrtHostHooks = SysCrtHostHooks {
    sift_mem_allocset_create_export: crate::sys::crt::host::runtime_ext::sift_mem_allocset_create,
    sift_mem_allocset_exact_create_export: crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
    cache_adopt: guarded!(|cx| crate::sys::crt::host::cache_prog::sift_cache_adopt(cx)),
    cache_prog_sift_cache_adopt_in: crate::sys::crt::host::cache_prog::sift_cache_adopt_in,
    cache_prog_sift_cache_commit: crate::sys::crt::host::cache_prog::sift_cache_commit,
    sift_cache_create_context: crate::sys::crt::host::cache_prog::sift_cache_create_context,
    sift_cache_create_context_in: crate::sys::crt::host::cache_prog::sift_cache_create_context_in,
    sift_cache_resync_context: crate::sys::crt::host::cache_prog::sift_cache_resync_context,
    cache_prog_sift_cache_room: crate::sys::crt::host::cache_prog::sift_cache_room,
    sift_r3_host_mcxt_delete: crate::sys::crt::host::cache_prog::sift_r3_host_mcxt_delete,
    hybrid_a_accept: |run, key| unsafe { crate::sys::crt::host::hybrid_driver::hybrid_a_accept(&mut *run.cast(), key) },
    hybrid_a_bridge: |run, want_rowloc, plan_recheck| unsafe {
        Ok(crate::sys::crt::host::hybrid_driver::hybrid_a_bridge(&mut *run.cast(), want_rowloc, plan_recheck)?.cast())
    },
    sift_hybrid_b_chunk: |a0, a1, a2, a3| unsafe {
        crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk(a0.cast(), a1, a2, a3)
    },
    sift_hybrid_b_chunk_pages: |a0, a1, a2| unsafe {
        crate::sys::crt::host::hybrid_driver::sift_hybrid_b_chunk_pages(a0.cast(), a1, a2)
    },
    sift_hybrid_b_emit: |a0, a1, a2| unsafe {
        crate::sys::crt::host::hybrid_driver::sift_hybrid_b_emit(a0.cast(), a1, a2)
    },
    sift_hybrid_begin: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::sys::crt::host::hybrid_driver::sift_hybrid_begin(a0, a1, a2.cast(), a3, a4, a5).cast()
    },
    hybrid_end: guarded!(|run| crate::sys::crt::host::hybrid_driver::sift_hybrid_end(run.cast())),
    sift_hybrid_set_batch_check: |a0, a1| unsafe {
        crate::sys::crt::host::hybrid_driver::sift_hybrid_set_batch_check(a0.cast(), a1)
    },
    sift_hybrid_set_limit: |a0, a1| unsafe {
        crate::sys::crt::host::hybrid_driver::sift_hybrid_set_limit(a0.cast(), a1)
    },
    default_btree_opclass: guarded!(|oid| crate::sys::crt::host::misc::sift_default_btree_opclass(oid)),
    explain_index: guarded!(|es, oid| crate::sys::crt::host::misc::sift_explain_index(es, oid)),
    sift_explain_wanted: crate::sys::crt::host::misc::sift_explain_wanted,
    sift_mem_alloc: crate::sys::crt::host::runtime_ext::sift_mem_alloc,
    runtime_ext_sift_mem_allocset_create: crate::sys::crt::host::runtime_ext::sift_mem_allocset_create,
    runtime_ext_sift_mem_allocset_exact_create: crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create,
    sift_mem_commit: |a0, a1, a2| unsafe { crate::sys::crt::host::runtime_ext::sift_mem_commit(a0.cast(), a1, a2) },
    mem_init: guarded!(|t, name, parent, child, cls, np, no| crate::sys::crt::host::runtime_ext::sift_mem_init(
        t, name, parent, child, cls, np, no
    )),
    sift_shm_mem_pressure: crate::sys::crt::host::shm_budget::sift_shm_mem_pressure,
    sift_api_check_desc: crate::sys::crt::host::sql::sift_api_check_desc,
    argext_aggref_dir: crate::sys::crt::host::sql_inspect::argext_aggref_dir,
    sift_json_build_object_calls: |a0| unsafe {
        crate::sys::crt::host::sql_inspect::sift_json_build_object_calls(a0.cast())
    },
    sift_may_inspect_rel: crate::sys::crt::host::sql_inspect::sift_may_inspect_rel,
    store_bool_qual: crate::sys::crt::host::store::store_bool_qual,
    store_caps_intersect: |a, b, cx| unsafe {
        Ok(crate::sys::csys::store::sift_rs_store_caps_intersect(
            (!a.is_null()).then(|| &*a.cast()),
            (!b.is_null()).then(|| &*b.cast()),
            cx,
        )?
        .cast())
    },
    store_ops_for_oid: guarded!(
        |oid, is_table| crate::sys::crt::host::store::sift_store_ops_for_oid(oid, is_table).cast()
    ),
    sift_store_ops_require: |a0, a1| crate::sys::crt::host::store::sift_store_ops_require(a0, a1).cast(),
    store_order_ops: guarded!(|oid, is_table| crate::sys::crt::host::store::sift_store_order_ops(oid, is_table).cast()),
    store_table_operand_exact: crate::sys::csys::store_qual::sift_rs_store_table_operand_exact,
    store_table_qual: guarded!(|schema, clause| crate::sys::crt::host::store::sift_store_table_qual(schema, clause)),
    sift_worker_subject: crate::sys::crt::host::worker_par::sift_worker_subject,
    sift_col_plan_begin: sift_pg_table::col_am::rel::sift_col_plan_begin,
    sift_col_plan_end: |active| {
        let _ = sift_pg_table::col_am::rel::sift_rs_col_plan_end(active);
    },
};
