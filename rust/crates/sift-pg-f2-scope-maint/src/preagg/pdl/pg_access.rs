use crate::preagg::derived::maintenance::{ConditionalLockRelation, ConditionalLockRelationOid};
use crate::preagg::pdl::{SiftErrBuf, SiftError, SiftStatus, c_void};
use core::ffi::{c_char, c_int};
use sift_abi::handles::StringInfoData;
use sift_abi::{HostRel, HostSnap, PgBitmapset, PgIndexInfo, PgList, PgNode};
use sift_pg_agg_exec::abi::pg_sys as agg_pg;
use sift_pg_base::pg::externs::{
    CacheInvalidateRelcache, LockRelationOid, RelationGetIndexList, find_inheritance_children,
    get_relname_relid, try_table_open,
};
use sift_pg_base::pg::{externs as pge, server as pgs};
unsafe extern "C" {
    fn build_reloptions(
        reloptions: usize,
        validate: bool,
        kind: u32,
        relopt_struct_size: c_int,
        relopt_elems: *const u8,
        num_relopt_elems: c_int,
    ) -> *mut u8;
    fn LockRelation(rel: *mut HostRel, lockmode: c_int);
    fn AcceptInvalidationMessages();
    fn get_rel_relispartition(relid: u32) -> bool;
    fn get_partition_ancestors(relid: u32) -> *mut PgList;
    fn get_partition_parent(relid: u32, even_if_detached: bool) -> u32;
    fn quote_qualified_identifier(qualifier: *const c_char, ident: *const c_char) -> *mut c_char;
    fn sift_index_ident(index: *mut HostRel) -> *const c_char;
    fn sift_pg_f1_col_set_option(
        index: *mut HostRel,
        name: *const c_char,
        value: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn free_attrmap(map: *mut u8);
    fn predicate_implied_by(
        predicate_list: *mut PgList,
        clause_list: *mut PgList,
        weak: bool,
    ) -> bool;
    fn appendStringInfoString(str: *mut sift_abi::handles::StringInfoData, s: *const c_char);
    fn sift_subxact_rethrow(e: *mut sift_abi::PgErrorData);
    fn plan_create_index_workers(table_oid: u32, index_oid: u32) -> c_int;
    fn sift_xact_touch();
    fn SplitIdentifierString(
        rawstring: *mut c_char,
        separator: c_char,
        namelist: *mut *mut PgList,
    ) -> bool;
    fn build_attrmap_by_name(
        indesc: *mut sift_abi::PgTupleDesc,
        outdesc: *mut sift_abi::PgTupleDesc,
        missing_ok: bool,
    ) -> *mut u8;
}
pg_try_fn!(sift_pdl_pg_build_reloptions(p1: *const u8, u0: u64, u1: u64, u2: u64, u3: u64, u4: u64) -> *mut u8 => build_reloptions(u0 as usize, u1 != 0, u2 as u32, u3 as c_int, p1, u4 as c_int));
leaf!(sift_pdl_pg_add_reloption_kind() -> (out_u0: u64));
leaf!(
    sift_pdl_pg_ereport(
        i1: i64,
        p0: *const c_char,
        p1: *const c_char,
        p2: *const c_char,
        u0: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_corrupt(p0: *mut HostRel, p1: *const c_char) -> ());
leaf!(sift_pdl_pg_seg_corrupt(p0: *mut HostRel, p1: *const c_char, u0: u64) -> ());
leaf!(sift_pdl_pg_fail_corrupt(p0: *const c_char) -> ());
pg_try_fn!(sift_pdl_pg_aclcheck_error(p0: *const c_char) -> () => pgs::aclcheck_error(1, 35, p0));
leaf!(sift_pdl_pg_error_rethrow(p0: *mut sift_abi::PgErrorData) -> ());
pg_try_fn!(sift_pdl_pg_subxact_rethrow(p0: *mut sift_abi::PgErrorData) -> () => sift_subxact_rethrow(p0));
leaf!(sift_pdl_pg_subxact_warn_free(p0: *mut sift_abi::PgErrorData, p1: *const c_char) -> ());
pg_try_fn!(sift_pdl_pg_free_error_data(p0: *mut sift_abi::PgErrorData) -> () => pge::FreeErrorData(p0));
#[inline]
pub(super) fn sift_pdl_pg_check_for_interrupts() -> Result<(), SiftError> {
    sift_pg_base::pg::check_interrupts()
}
pg_try_fn!(sift_pdl_pg_check_stack_depth() -> () => pge::check_stack_depth());
leaf!(sift_pdl_pg_table_open(u0: u64, u1: u64, u2: u64) -> (out_p0: *mut HostRel));
pg_try_fn!(sift_pdl_pg_table_close(p0: *mut HostRel, u0: u64) -> () => pge::table_close(p0, u0 as c_int));
leaf!(sift_pdl_pg_index_open(u0: u64, u1: u64, u2: u64) -> (out_p0: *mut HostRel));
pg_try_fn!(sift_pdl_pg_index_close(p0: *mut HostRel, u0: u64) -> () => pge::index_close(p0, u0 as c_int));
leaf!(sift_pdl_pg_relation_open(u0: u64, u1: u64, u2: u64) -> (out_p0: *mut HostRel));
pg_try_fn!(sift_pdl_pg_relation_close(p0: *mut HostRel, u0: u64) -> () => pge::relation_close(p0, u0 as c_int));
pg_try_fn!(sift_pdl_pg_try_relation_open(u0: u64, u1: u64) -> *mut HostRel => pge::try_relation_open(u0 as u32, u1 as c_int));
pg_try_fn!(sift_pdl_pg_try_index_open(u0: u64, u1: u64) -> *mut HostRel => pgs::try_index_open(u0 as u32, u1 as c_int));
pg_try_fn!(sift_pdl_pg_try_table_open(u0: u64, u1: u64) -> *mut HostRel => try_table_open(u0 as u32, u1 as c_int));
leaf!(sift_pdl_pg_try_index_open_nowait(u0: u64, u1: u64) -> (out_p0: *mut HostRel));
pg_try_fn!(sift_pdl_pg_conditional_lock_relation_oid(u0: u64, u1: u64) -> u64 => u64::from(ConditionalLockRelationOid(u0 as u32, u1 as c_int)));
pg_try_fn!(sift_pdl_pg_unlock_relation_oid(u0: u64, u1: u64) -> () => pge::UnlockRelationOid(u0 as u32, u1 as c_int));
pg_try_fn!(sift_pdl_pg_lock_relation_oid(u0: u64, u1: u64) -> () => LockRelationOid(u0 as u32, u1 as c_int));
pg_try_fn!(sift_pdl_pg_lock_relation(p0: *mut HostRel, u0: u64) -> () => LockRelation(p0, u0 as c_int));
pg_try_fn!(sift_pdl_pg_conditional_lock_relation(p0: *mut HostRel, u0: u64) -> u64 => u64::from(ConditionalLockRelation(p0, u0 as c_int)));
pg_try_fn!(sift_pdl_pg_cache_invalidate_relcache(p0: *mut HostRel) -> () => { CacheInvalidateRelcache(p0); AcceptInvalidationMessages(); });
pg_try_fn!(sift_pdl_pg_relation_get_index_list(p0: *mut HostRel) -> *mut PgList => RelationGetIndexList(p0));
pg_try_fn!(sift_pdl_pg_index_get_relation(u0: u64, u1: u64) -> u64 => u64::from(pge::IndexGetRelation(u0 as u32, u1 != 0)));
leaf!(sift_pdl_pg_relid_relam(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_rel_name(u0: u64) -> (out: *const c_char));
pg_try_fn!(sift_pdl_pg_get_rel_namespace(u0: u64) -> u64 => u64::from(pge::get_rel_namespace(u0 as u32)));
leaf!(sift_pdl_pg_namespace_name(u0: u64) -> (out: *const c_char));
pg_try_fn!(sift_pdl_pg_get_rel_name(u0: u64) -> *const c_char => pge::get_rel_name(u0 as u32).cast_const());
pg_try_fn!(sift_pdl_pg_get_rel_relispartition(u0: u64) -> u64 => u64::from(get_rel_relispartition(u0 as u32)));
pg_try_fn!(sift_pdl_pg_get_partition_ancestors(u0: u64) -> *mut PgList => get_partition_ancestors(u0 as u32));
pg_try_fn!(sift_pdl_pg_get_partition_parent(u0: u64, u1: u64) -> u64 => u64::from(get_partition_parent(u0 as u32, u1 != 0)));
pg_try_fn!(sift_pdl_pg_find_inheritance_children(u0: u64, u1: u64) -> *mut PgList => find_inheritance_children(u0 as u32, u1 as c_int));
leaf!(sift_pdl_pg_range_var_get_relid(p0: *mut c_void, u1: u64, u2: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_get_namespace_oid(p0: *const c_char, u1: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_get_relname_relid(p0: *const c_char, u1: u64) -> u64 => u64::from(get_relname_relid(p0, u1 as u32)));
pg_try_fn!(sift_pdl_pg_quote_qualified_identifier(p0: *const c_char, p1: *const c_char) -> *const c_char => quote_qualified_identifier(p0, p1).cast_const());
pg_try_fn!(sift_pdl_pg_quote_identifier(p0: *const c_char) -> *const c_char => agg_pg::quote_identifier(p0));
pg_try_fn!(sift_pdl_pg_index_ident(p0: *mut HostRel) -> *const c_char => sift_index_ident(p0));
#[inline]
pub(super) fn sift_pdl_pg_col_set_option(
    p0: *mut HostRel,
    p1: *const c_char,
    p2: *const c_char,
) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_pg_f1_col_set_option(p0, p1, p2)) }
}
pg_try_fn!(sift_pdl_pg_split_identifier_string(p0: *const c_char, u0: u64) -> (*mut PgList, u64) => {
    let mut out_p1 = core::ptr::null_mut();
    let ok = SplitIdentifierString(
        pge::MemoryContextStrdup(pge::CurrentMemoryContext, p0),
        u0 as c_char,
        &raw mut out_p1,
    );
    (out_p1, u64::from(ok))
});
pg_try_fn!(sift_pdl_pg_get_am_name(u0: u64) -> *const c_char => pge::get_am_name(u0 as u32).cast_const());
leaf!(sift_pdl_pg_find_base(p0: *mut HostRel, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_base_dependencies(u0: u64, u1: u64, u2: u64) -> ());
leaf!(sift_pdl_pg_update_options(p0: *mut HostRel, p1: *const c_void) -> ());
leaf!(sift_pdl_pg_attach_partition(p0: *const c_char) -> ());
leaf!(sift_pdl_pg_compare_index_info(p0: *mut HostRel, p1: *mut HostRel, p2: *mut PgIndexInfo, p3: *mut u8) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_build_index_info(p0: *mut HostRel) -> *mut PgIndexInfo => pgs::BuildIndexInfo(p0).cast());
pg_try_fn!(sift_pdl_pg_build_attrmap_by_name(p0: *mut HostRel, p1: *mut HostRel) -> *mut u8 => build_attrmap_by_name(sift_pg_sys::pg_relation_desc(p0.cast()).cast(), sift_pg_sys::pg_relation_desc(p1.cast()).cast(), false));
pg_try_fn!(sift_pdl_pg_free_attrmap(p0: *mut u8) -> () => free_attrmap(p0));
pg_try_fn!(sift_pdl_pg_relation_get_index_predicate(p0: *mut HostRel) -> *mut PgList => sift_pg_agg_plan::plan::host::exec::leaf::RelationGetIndexPredicate(p0.cast()).cast());
pg_try_fn!(sift_pdl_pg_relation_get_index_expressions(p0: *mut HostRel) -> *mut PgList => sift_pg_agg_plan::plan::host::exec::leaf::RelationGetIndexExpressions(p0.cast()).cast());
pg_try_fn!(sift_pdl_pg_predicate_implied_by(p0: *mut PgList, p1: *mut PgList) -> u64 => u64::from(predicate_implied_by(p0, p1, false)));
leaf!(sift_pdl_pg_pull_varattnos(node: *mut PgNode, attrs: *mut PgBitmapset) -> (out: *mut PgBitmapset));
pg_try_fn!(sift_pdl_pg_node_to_string(p0: *const PgNode) -> *mut c_char => agg_pg::nodeToString(p0.cast_mut().cast()));
leaf!(sift_pdl_pg_make_options(p0: *mut PgList, p1: *const c_char, p2: *const c_char) -> (out_p0: *mut PgList));
pg_try_fn!(sift_pdl_pg_f2_store_open(p0: *mut HostRel) -> *mut c_void => crate::host::sift_f2_store_open(p0).cast());
leaf!(sift_pdl_pg_meta_peek_format(p0: *mut HostRel, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_col_rel(p0: *mut HostRel, u1: u64, u2: u64, u3: u64, u4: u64) -> (out_p1: *mut c_void, out_u0: u64, out_u1: u64));
leaf!(sift_pdl_pg_describe_columns(p0: *mut HostRel, p1: *const c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_describe_keys(p0: *mut HostRel, p1: *mut HostRel, p2: *const c_void, p3: *const c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_scope_journal_managed(u0: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_append_string_info_string(p0: *mut StringInfoData, p1: *const c_char) -> () => appendStringInfoString(p0, p1));
leaf!(sift_pdl_pg_validate(p0: *const c_void, p2: *mut HostRel, p3: *const c_void, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_prepare(p0: *const c_void, p1: *mut HostRel, p2: *mut HostRel, p3: *const c_void, u0: u64) -> (out_p4: *mut c_void));
leaf!(sift_pdl_pg_base_error(p0: *const c_void, p1: *mut HostRel, p2: *mut HostRel, p3: *const c_void) -> (out_p4: *const c_char));
leaf!(sift_pdl_pg_covers(p0: *const c_void, p2: *mut HostRel, p3: *const c_void) -> (out_u0: u64));
leaf!(
    sift_pdl_pg_prepare_build(
        p0: *const c_void,
        p1: *mut HostRel,
        p2: *mut HostRel,
        p3: *mut c_void,
    ) -> ()
);
leaf!(
    sift_pdl_pg_prepare_concurrent_scan(p0: *const c_void, p1: *mut HostRel, p2: *mut c_void) -> ()
);
pg_try_fn!(sift_pdl_pg_progress_build(p0: *mut HostRel, p1: *mut HostRel, p2: *const c_char) -> () => crate::host::sift_progress_build(p0, p1, p2));
pg_try_fn!(sift_pdl_pg_progress_build_end() -> () => crate::host::sift_progress_build_end());
pg_try_fn!(sift_pdl_pg_f2_progress_parts(p0: *mut HostRel, u0: u64, u1: u64) -> () => sift_pg_f2_storage::manifest::prog_vm_rt::sift_f2_progress_parts(p0, u0, u1 as c_int));
pg_try_fn!(sift_pdl_pg_f2_progress_heap(p0: *mut HostRel) -> () => sift_pg_f2_storage::manifest::prog_vm_rt::sift_f2_progress_heap(p0));
leaf!(sift_pdl_pg_f2_progress_phase(u0: u64) -> ());
leaf!(sift_pdl_pg_col_meta_init(p0: *mut HostRel, u0: u64, u1: u64, u2: u64) -> ());
pg_try_fn!(sift_pdl_pg_col_meta_read(p0: *mut HostRel, p1: *mut c_void) -> () => core::ptr::write(p1.cast(), sift_pg_f2_storage::storage::root::rel::meta_ops::sift_col_meta_read(p0)));
pg_try_fn!(sift_pdl_pg_concurrent_validation_remember(p0: *mut HostRel, p1: *mut HostRel) -> () => sift_pg_table::am::utility::sift_concurrent_validation_remember(p0, p1, core::ptr::null_mut()));
pg_try_fn!(sift_pdl_pg_concurrent_validation_start(p0: *mut HostRel, p1: *mut HostRel) -> u64 => u64::from(sift_pg_table::am::utility::sift_concurrent_validation_start(p0, p1)));
pg_try_fn!(sift_pdl_pg_concurrent_validation_arm(p0: *mut HostRel) -> () => sift_pg_table::am::utility::sift_concurrent_validation_arm(p0));
pg_try_fn!(sift_pdl_pg_tbl_defer_derived_build(u0: u64) -> i64 => i64::from(sift_pg_table::am::utility::sift_tbl_defer_derived_build(u0 as u32)));
pg_try_fn!(sift_pdl_pg_tbl_track_reindex_build(u0: u64, u1: u64) -> () => sift_pg_table::am::utility::sift_tbl_track_reindex_build(u0 as u32, u1 != 0));
pg_try_fn!(sift_pdl_pg_plan_create_index_workers(u0: u64, u1: u64) -> i64 => i64::from(plan_create_index_workers(u0 as u32, u1 as u32)));
leaf!(sift_pdl_pg_quarantine_skips(p0: *mut HostRel, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_vacuum_defer(p0: *mut HostRel) -> (out_u0: u64));
leaf!(sift_pdl_pg_run_in_subxact(p0: *mut c_void, p1: *mut sift_abi::HostMemCtx, p2: *mut c_void, p3: *mut c_void, u0: u64, u1: u64) -> (out_p0: *mut sift_abi::PgErrorData));
leaf!(sift_pdl_pg_f2_queue_refresh(p0: *mut HostRel, p1: *const c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_f2_queue_refresh_wake(p0: *mut HostRel, p1: *const c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_catmemo_begin() -> (out_u0: u64));
leaf!(sift_pdl_pg_register_demand_cleanup() -> ());
pg_try_fn!(sift_pdl_pg_xact_touch() -> () => sift_xact_touch());
leaf!(sift_pdl_pg_push_active_snapshot(p0: *mut HostSnap) -> ());
leaf!(sift_pdl_pg_pop_active_snapshot() -> ());
pg_try_fn!(sift_pdl_pg_horizon_read_guard(p0: *mut HostRel) -> u64 => u64::from(crate::host::sift_horizon_read_guard(p0)));
pg_try_fn!(sift_pdl_pg_horizon_read_unguard(p0: *mut HostRel, u0: u64) -> () => crate::host::sift_horizon_read_unguard(p0, u0 != 0));
