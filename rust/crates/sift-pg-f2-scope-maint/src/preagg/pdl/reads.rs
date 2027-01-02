use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostMemCtx, HostRel, HostSnap, PgBitmapset, PgIndexInfo, PgList, PgNode};
use sift_pg_base::pg::{externs as pge, server as pgs};
use sift_pg_sys as sys;
use sift_pg_sys::pg::{self, IndexVacuumInfo};
unsafe extern "C" {
    fn hash_get_num_entries(hashp: *mut c_void) -> core::ffi::c_long;
}
macro_rules! read {
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        #[inline]
        pub(super) fn $name($($arg:$ty),*) -> $ret {
            unsafe extern "C" { fn $name($($arg:$ty),*) -> $ret; }
            unsafe { $name($($arg),*) }
        }
    }
}
pg_read_fn!(rel_oid(p0: *const HostRel) -> u32 => if p0.is_null() { 0 } else { sys::pg_relation_id(p0.cast()) });
pg_read_fn!(rel_am(p0: *const HostRel) -> u32 => sys::pg_pg_class_am(sys::pg_relation_class(p0.cast())));
pg_read_fn!(rel_kind(p0: *const HostRel) -> u64 => u64::from(sys::pg_pg_class_relkind(sys::pg_relation_class(p0.cast()))));
pg_read_fn!(sift_pdl_persistence(p0: *const HostRel) -> u64 => u64::from(sys::pg_pg_class_persistence(sys::pg_relation_class(p0.cast()))));
pg_read_fn!(sift_pdl_is_partition(p0: *const HostRel) -> u64 => u64::from(sys::pg_pg_class_ispartition(sys::pg_relation_class(p0.cast()))));
pg_read_fn!(sift_pdl_owner(p0: *const HostRel) -> u64 => u64::from((*(*p0.cast::<pg::RelationData>()).rd_rel).relowner));
pg_read_fn!(rel_name_ptr(p0: *const HostRel) -> *const c_char => pge::sift_r3_host_rel_name(p0.cast_mut()));
pg_read_fn!(rel_options(p0: *const HostRel) -> *const c_void => sys::pg_relation_options(p0.cast()).cast());
pg_read_fn!(sift_pdl_rel_number(p0: *const HostRel) -> u32 => p0.cast::<u8>().byte_add(sys::pg_layout().relation_number).cast::<u32>().read_unaligned());
pg_read_fn!(sift_pdl_tablespace(p0: *const HostRel) -> u32 => p0.cast::<u8>().byte_add(sys::pg_layout().relation_spc).cast::<u32>().read_unaligned());
pg_read_fn!(sift_pdl_database(p0: *const HostRel) -> u32 => p0.cast::<u8>().byte_add(sys::pg_layout().relation_db).cast::<u32>().read_unaligned());
pg_read_fn!(rel_indrelid(p0: *const HostRel) -> u32 => { let i = sys::pg_relation_index(p0.cast()); if i.is_null() { 0 } else { sys::pg_pg_index_indrelid(i) } });
pg_read_fn!(sift_pdl_index_flags(p0: *const HostRel) -> u64 => {
    let idx = (*p0.cast::<pg::RelationData>()).rd_index;
    if idx.is_null() { 0 } else {
        u64::from((*idx).indisvalid) | (u64::from((*idx).indisready) << 1)
            | (u64::from((*idx).indisunique) << 2) | (u64::from((*idx).indcheckxmin) << 3)
    }
});
pg_read_fn!(rel_natts(p0: *const HostRel) -> i32 => sys::pg_tupdesc_natts(sys::pg_relation_desc(p0.cast())));
pg_read_fn!(sift_pdl_index_natts(p0: *const HostRel) -> u64 => sys::pg_pg_index_natts(sys::pg_relation_index(p0.cast())) as u64);
pg_read_fn!(sift_pdl_index_nkeys(p0: *const HostRel) -> u64 => sys::pg_pg_index_nkeyatts(sys::pg_relation_index(p0.cast())) as u64);
pg_read_fn!(sift_pdl_indkey(p0: *const HostRel) -> *const i16 => (*(*p0.cast::<pg::RelationData>()).rd_index).indkey.values.as_ptr());
pg_read_fn!(sift_pdl_indoption(p0: *const HostRel) -> *const i16 => sys::pg_relation_indoption(p0.cast()));
pg_read_fn!(sift_pdl_indcollation(p0: *const HostRel) -> *const u32 => (*p0.cast::<pg::RelationData>()).rd_indcollation);
pg_read_fn!(sift_pdl_opfamily(p0: *const HostRel) -> *const u32 => (*p0.cast::<pg::RelationData>()).rd_opfamily);
pg_read_fn!(sift_pdl_opcintype(p0: *const HostRel) -> *const u32 => sys::pg_relation_opcintype(p0.cast()));
pg_read_fn!(rel_nblocks(p0: *const HostRel) -> u32 => pgs::RelationGetNumberOfBlocksInFork(p0.cast_mut(), sys::pg_layout().main_forknum));
pg_read_fn!(sift_pdl_attname(p0: *const HostRel, p1: usize) -> *const c_char => sys::pg_tupdesc_full_attr(sys::pg_relation_desc(p0.cast()), p1).cast::<u8>().byte_add(sys::pg_layout().att_name).cast());
pg_read_fn!(sift_pdl_atttype(p0: *const HostRel, p1: usize) -> u64 => u64::from(sys::pg_att_type(sys::pg_tupdesc_full_attr(sys::pg_relation_desc(p0.cast()), p1))));
pg_read_fn!(sift_pdl_not_null(p0: *const HostRel, p1: usize) -> u64 => u64::from(sys::pg_att_notnull(sys::pg_tupdesc_full_attr(sys::pg_relation_desc(p0.cast()), p1))));
read!(sift_pdl_parallel_workers(p0: *const HostRel) -> i32);
pg_read_fn!(sift_pdl_local(p0: *const HostRel) -> u64 => {
    let r = &*p0.cast::<pg::RelationData>();
    u64::from(r.rd_islocaltemp || r.rd_createSubid != 0)
});
read!(sift_pdl_proj_am() -> u32);
read!(sift_pdl_preagg_am() -> u32);
read!(sift_pdl_scope_am() -> u32);
read!(sift_pdl_col_am() -> u32);
read!(sift_pdl_tbl_am() -> u32);
pg_read_fn!(sift_pdl_my_database() -> u32 => pge::MyDatabaseId);
pg_read_fn!(sift_pdl_parallel_worker() -> u64 => u64::from(pge::sift_pg_is_parallel_worker()));
pg_read_fn!(sift_pdl_worker_number() -> i32 => pge::ParallelWorkerNumber);
pg_read_fn!(sift_pdl_current_context() -> *mut HostMemCtx => sift_pg_base::pg::mcxt::mcxt_current());
pg_read_fn!(sift_pdl_invalidations() -> u64 => sift_pg_sys::pg::SharedInvalidMessageCounter);
pg_read_fn!(sift_pdl_command_id() -> u32 => pge::GetCurrentCommandId(false));
pg_read_fn!(sift_pdl_wal_bytes() -> u64 => pge::pgWalUsage.wal_bytes);
read!(sift_pdl_refresh_threshold() -> i32);
read!(sift_pdl_refresh_scale() -> u64);
read!(sift_pdl_refresh_delay() -> i32);
read!(sift_pdl_async_maintenance() -> u64);
read!(sift_pdl_maintenance_flags() -> u64);
pg_read_fn!(sift_pdl_max_workers() -> i32 => sift_pg_sys::pg::max_parallel_workers);
read!(sift_pdl_max_maintenance_workers() -> i32);
pg_read_fn!(sift_pdl_max_dims() -> c_int => sift_pg_base::c::sift_host_limit_get(c"preagg_dims".as_ptr(), 16) as c_int);
pg_read_fn!(sift_pdl_max_measures() -> c_int => sift_pg_base::c::sift_host_limit_get(c"preagg_meas".as_ptr(), 16) as c_int);
pg_read_fn!(sift_pdl_max_leaves() -> c_int => sift_pg_base::c::sift_host_limit_get(c"preagg_rleaves".as_ptr(), 16) as c_int);
pg_read_fn!(sift_pdl_max_offset() -> u64 => sift_pg_base::c::sift_host_limit_get(c"preagg_off_max".as_ptr(), i64::from(u32::MAX)) as u64);
pg_read_fn!(list_len(p0: *const PgList) -> i32 => sys::pg_list_len(p0.cast()) as i32);
pg_read_fn!(list_nth_oid(p0: *const PgList, p1: i32) -> u32 => sift_pg_base::pg::list_nth_oid(p0, p1 as usize).unwrap_or(0));
pg_read_fn!(list_nth_ptr(p0: *const PgList, p1: i32) -> *mut c_void => sift_pg_base::pg::list_nth(p0, p1 as usize).unwrap_or(core::ptr::null_mut()));
pg_read_fn!(list_ptrs(p0: *const PgList) -> sift_pg_base::pg::ast::PgListPtrIter<c_void> => sift_pg_base::pg::ast::list_iter_ptr::<c_void>(p0.cast()));
pg_read_fn!(sift_pdl_bms_has(p0: *const PgBitmapset, p1: usize) -> u64 => u64::from(pge::bms_is_member(p1 as c_int, p0.cast())));
pg_read_fn!(sift_pdl_concurrent(p0: *const PgIndexInfo) -> u64 => u64::from(p0.cast::<u8>().byte_add(sys::pg_layout().index_concurrent).cast::<bool>().read()));
pg_read_fn!(sift_pdl_workers(p0: *const PgIndexInfo) -> i32 => sys::pg_iinfo_parallel_workers(p0.cast()));
pg_read_fn!(sift_pdl_set_workers(p0: *const PgIndexInfo, p1: usize) -> u64 => {
    let ii = &mut *p0.cast_mut().cast::<pg::IndexInfo>();
    ii.ii_Concurrent = true;
    ii.ii_ParallelWorkers = p1 as c_int;
    0
});
pg_read_fn!(vacuum_rels(p0: *const IndexVacuumInfo) -> (*mut HostRel, *mut HostRel) => ((*p0).index.cast(), (*p0).heaprel.cast()));
pg_read_fn!(vacuum_reports_progress(p0: *const IndexVacuumInfo) -> bool => (*p0).report_progress);
pg_read_fn!(vacuum_analyze_only(p0: *const IndexVacuumInfo) -> bool => (*p0).analyze_only);
pg_read_fn!(sift_pdl_vacuum_result(p0: *const c_void, p1: *const u64) -> u64 => {
    let (st, o) = (&mut *p0.cast_mut().cast::<pg::IndexBulkDeleteResult>(), p1.cast::<[u64; 2]>().read());
    (st.num_pages, st.num_index_tuples, st.estimated_count) = (o[0] as u32, o[1] as f64, true);
    0
});
pg_read_fn!(sift_pdl_build_result(p0: *const c_void, p1: usize) -> u64 => {
    let br = &mut *p0.cast_mut().cast::<pg::IndexBuildResult>();
    (br.heap_tuples, br.index_tuples) = (-1.0, p1 as f64);
    0
});
read!(sift_pdl_ddl_stmt(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_partition_cmd(p0: *const c_void, p1: *const c_void) -> u64);
read!(sift_pdl_check_lag(p0: *const c_void) -> u64);
read!(sift_pdl_leader(p0: *const sift_abi::handles::SiftParLeader, p1: *mut u64) -> u64);
read!(sift_pdl_worker(p0: *const c_void, p1: *mut u64) -> u64);
read!(sift_pdl_worker_heap(p0: *const c_void, p1: *const HostRel) -> u64);
pg_read_fn!(sift_pdl_store_natts(p0: *const c_void) -> i32 => (*p0.cast::<sift_pg_table::types::CSiftF2Store>()).natts);
pg_read_fn!(sift_pdl_store_first(p0: *const c_void) -> *const i32 => (*p0.cast::<sift_pg_table::types::CSiftF2Store>()).att_first);
pg_read_fn!(sift_pdl_store_ncols(p0: *const c_void) -> u64 => i64::from((*p0.cast::<sift_pg_table::types::CSiftF2Store>()).ncols) as u64);
pg_read_fn!(sift_pdl_store_nkey(p0: *const c_void) -> i32 => (*p0.cast::<sift_pg_table::types::CSiftF2Store>()).nkey);
pg_read_fn!(sift_pdl_store_sort(p0: *const c_void) -> *const u8 => (*p0.cast::<sift_pg_table::types::CSiftF2Store>()).spec.sort_flags.as_ptr());
pg_read_fn!(sift_pdl_store_keys(p0: *const c_void) -> *const u16 => (*p0.cast::<sift_pg_table::types::CSiftF2Store>()).key_cols.as_ptr());
pg_read_fn!(sift_pdl_schema_hash(p0: *const c_void) -> u32 => (*p0.cast::<sift_pg_table::types::CSiftF2Store>()).schema_hash);
pg_read_fn!(sift_pdl_schema(p0: *const c_void) -> u64 => (*p0.cast::<sift_pg_table::types::CSiftF2Store>()).schema as usize as u64);
read!(sift_pdl_worker_size() -> usize);
read!(sift_pdl_node_tag(p0: *const PgNode) -> u64);
read!(sift_pdl_var(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_constant(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_relabel(p0: *const PgNode) -> *mut PgNode);
read!(sift_pdl_null_test(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_bool_test(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_bool_expr(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_coalesce(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_function(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_operator(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_scalar_array_expr(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_column_fields(p0: *const PgNode) -> *const PgList);
read!(sift_pdl_func_call(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_literal(p0: *const PgNode, p1: *const c_void) -> u64);
read!(sift_pdl_raw_expr(p0: *const PgNode, p1: *mut u64) -> u64);
read!(sift_pdl_target(p0: *const PgNode, p1: *mut u64) -> u64);
pg_read_fn!(sift_pdl_string(p0: *const PgNode) -> *const c_char => if p0.is_null() { core::ptr::null() } else { sys::pg_str_value(p0.cast()).cast() });
pg_read_fn!(sift_pdl_snapshot(p0: *const HostSnap, p1: *mut u64) -> u64 => {
    let s = &*p0.cast::<pg::SnapshotData>();
    let out = [u64::from(s.snapshot_type == pg::SnapshotType::SNAPSHOT_MVCC), s.snapXactCompletionCount, u64::from(s.curcid), u64::from(s.xmin)];
    p1.cast::<[u64; 4]>().write(out);
    1
});
read!(sift_pdl_btree_usable(p0: *const HostRel, p1: *const HostSnap) -> u64);
read!(sift_pdl_xmin_pending(p0: *const HostRel, p1: *const HostSnap) -> u64);
pg_read_fn!(sift_pdl_has_predicate(p0: *const HostRel) -> u64 => u64::from(!pg::heap_attisnull((*p0.cast::<pg::RelationData>()).rd_indextuple, pg::Anum_pg_index_indpred, core::ptr::null_mut())));
pg_read_fn!(sift_pdl_no_expr(p0: *const HostRel) -> u64 => u64::from(pg::heap_attisnull((*p0.cast::<pg::RelationData>()).rd_indextuple, pg::Anum_pg_index_indpred - 1, core::ptr::null_mut())));
read!(sift_pdl_validation_room(p0: *const c_void, p1: usize) -> u64);
pg_read_fn!(sift_pdl_cache_room(p0: *const c_void, p1: usize) -> u64 => {
    let charge = (256usize * 1024).max(((p1 + 7) & !7) + 8 * 1024);
    u64::from(pge::MemoryContextMemAllocated(p0.cast_mut().cast(), true) + charge <= (36usize << 20))
});
pg_read_fn!(sift_pdl_chunk_context(p0: *const c_void) -> *mut HostMemCtx => pge::sift_r3_host_mcxt_chunk_ctx(p0 as *mut _));
pg_read_fn!(sift_pdl_hash_bytes(p0: *const u8, p1: usize) -> u32 => pge::hash_bytes(p0, p1 as c_int));
pg_read_fn!(sift_pdl_interval(p0: usize, p1: *mut i64) -> u64 => {
    let iv = &*(p0 as *const pg::Interval);
    p1.cast::<[i64; 3]>().write([i64::from(iv.month), i64::from(iv.day), iv.time]);
    1
});
read!(sift_pdl_cache_fields(p0: *const c_void, p1: *mut u64) -> u64);
pg_read_fn!(sift_pdl_scan_key(p0: *const u8, p1: *mut u64) -> u64 => {
    let sk = &*p0.cast::<pg::ScanKeyData>();
    p1.cast::<[u64; 5]>().write([i64::from(sk.sk_attno) as u64, u64::from(sk.sk_subtype), u64::from(sk.sk_collation), u64::from(sk.sk_func.fn_oid), sk.sk_argument as u64]);
    1
});
pg_read_fn!(sift_pdl_scan_argument(p0: *const u8, p1: usize) -> u64 => {
    (*p0.cast_mut().cast::<pg::ScanKeyData>()).sk_argument = p1;
    1
});
read!(sift_pdl_tuple_table(p0: *const c_void) -> *mut c_void);
#[inline]
pub(super) const fn sift_pdl_scan_key_size() -> usize {
    core::mem::size_of::<pg::ScanKeyData>()
}
read!(sift_pdl_cache_size() -> usize);
read!(sift_pdl_integer_type(p0: usize) -> u64);
read!(sift_pdl_list_lookup(p0: *const c_void) -> c_int);
#[cfg(feature = "testing")]
read!(sift_pdl_dependency_stats(p0: *mut u64, p1: *const c_void) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_dependency_hit() -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_dependency_scan() -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_note_reads(p0: usize, p1: usize) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_read_stats(p0: *mut u64) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_cancel() -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_entity_batches() -> u32);
#[cfg(feature = "testing")]
read!(sift_pdl_note_batches(p0: usize) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_arguments(p0: *const sift_abi::HostCallInfo, p1: *mut u64) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_date_month(p0: usize) -> i32);
#[cfg(feature = "testing")]
read!(sift_pdl_first_key(p0: *const HostRel) -> i32);
#[cfg(feature = "testing")]
read!(sift_pdl_compact_globals(p0: *mut u64) -> u64);
#[cfg(feature = "testing")]
read!(sift_pdl_request_keys() -> *mut u64);
pg_read_fn!(strip_relabel_const(node: Option<&PgNode>) -> *const PgNode =>
    sift_pg_agg_exec::abi::inline::sift_strip_relabel(node.map_or(core::ptr::null_mut(), PgNode::as_ptr)).cast_const());
read!(sift_pdl_pg_is_notclause(p0: *const PgNode) -> u64);
read!(sift_pdl_pg_get_notclausearg(p0: *const PgNode) -> u64);
read!(sift_pdl_pg_index_ready(p0: *const HostRel) -> u64);
read!(sift_pdl_pg_isolation_is_serializable() -> u64);
pg_read_fn!(sift_pdl_pg_hash_get_num_entries(p0: *mut c_void) -> u64 => hash_get_num_entries(p0) as u64);
read!(sift_pdl_pg_f24_cost_synopsis_write_allowed() -> u64);
read!(sift_pdl_pg_f25_write_allowed() -> u64);
read!(sift_pdl_pg_f2_granule_rows() -> u64);
read!(sift_pdl_pg_preagg_decl_disabled(p0: *const c_char) -> u64);
read!(sift_pdl_pg_catmemo_valid(u0: u64) -> u64);
pg_read_fn!(sift_pdl_pg_list_member_oid(p0: *const PgList, u0: u64) -> u64 => u64::from(pge::list_member_oid(p0.cast(), u0 as u32)));
