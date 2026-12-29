use crate::preagg::pdl::{SiftErrBuf, SiftError, SiftStatus, c_void};
use core::ffi::{c_char, c_int};
use sift_pg_base::pg::{externs as pge, server as pgs};
leaf!(sift_pdl_pg_parse_where(p0: *mut c_void) -> (out_p1: *mut c_void, out_p2: *mut c_void, out_u0: u64));
leaf!(sift_pdl_pg_prepare_where(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, u0: u64) -> (out_p3: *mut c_void, out_p4: *mut c_void));
leaf!(sift_pdl_pg_expression_tree_walker(i1: i64, p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_expression_tree_mutator(i1: i64, p0: *mut c_void, p1: *mut c_void) -> (out_p2: *mut c_void));
leaf!(sift_pdl_pg_raw_expression_tree_walker(i1: i64, p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_set_opfuncid(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_set_sa_opfuncid(p0: *mut c_void) -> ());
pg_try_fn!(sift_pdl_pg_expr_type(p0: *mut c_void) -> u64 => u64::from(pgs::exprType(p0.cast())));
pg_try_fn!(sift_pdl_pg_expr_collation(p0: *mut c_void) -> u64 => u64::from(pgs::exprCollation(p0.cast())));
leaf!(sift_pdl_pg_expr_typmod(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_make_relabel_type(i2: i64, p0: *mut c_void, u0: u64, u1: u64) -> (out: *mut c_void));
leaf!(sift_pdl_pg_make_coalesce(p0: *mut c_void, p1: *mut c_void) -> (out_p2: *mut c_void));
leaf!(sift_pdl_pg_make_var(i2: i64, p0: *mut c_void) -> (out_p1: *mut c_void));
leaf!(sift_pdl_pg_make_range_table(u0: u64) -> (out_p0: *mut c_void));
pg_try_fn!(sift_pdl_pg_eval_const_expressions(p0: *mut c_void) -> *mut c_void => pge::eval_const_expressions(core::ptr::null_mut(), p0.cast()).cast());
leaf!(sift_pdl_pg_fix_opfuncids(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_equal(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_sys_cache_get_attr(i1: i64, p0: *mut c_void) -> (out_p1: *mut c_void));
leaf!(sift_pdl_pg_pg_class_aclcheck(u0: u64, u1: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_attname_att_num(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_get_base_type(u0: u64) -> u64 => { let mut tm = -1i32; u64::from(pge::getBaseTypeAndTypmod(u0 as u32, &raw mut tm)) });
pg_try_fn!(sift_pdl_pg_get_atttype(i2: i64, u0: u64) -> u64 => u64::from(pge::get_atttype(u0 as u32, i2 as i16)));
pg_try_fn!(sift_pdl_pg_get_typlen(u0: u64) -> u64 => i64::from(pge::get_typlen(u0 as u32)) as u64);
leaf!(sift_pdl_pg_get_typlenbyvalalign(u0: u64) -> (out_i2: i64, out_u1: u64, out_u2: u64));
leaf!(sift_pdl_pg_get_collation_isdeterministic(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_get_attname(i2: i64, u0: u64) -> (out: *const c_char));
pg_try_fn!(sift_pdl_pg_get_attnum(p0: *mut c_void, u0: u64) -> u64 => i64::from(pge::get_attnum(u0 as u32, p0.cast())) as u64);
leaf!(sift_pdl_pg_get_opfamily_member(i2: i64, u0: u64, u1: u64, u2: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_get_opcode(u0: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_get_commutator(u0: u64) -> u64 => u64::from(pgs::get_commutator(u0 as u32)));
pg_try_fn!(sift_pdl_pg_get_op_opfamily_strategy(u0: u64, u1: u64) -> u64 => i64::from(pge::get_op_opfamily_strategy(u0 as u32, u1 as u32)) as u64);
leaf!(sift_pdl_pg_op_input_types(u0: u64) -> (out_u1: u64, out_u2: u64));
pg_try_fn!(sift_pdl_pg_get_opfamily_proc(i2: i64, u0: u64, u1: u64, u2: u64) -> u64 => u64::from(pgs::get_opfamily_proc(u0 as u32, u1 as u32, u2 as u32, i2 as i16)));
leaf!(sift_pdl_pg_get_opname(u0: u64) -> (out: *const c_char));
pg_try_fn!(sift_pdl_pg_get_func_namespace(u0: u64) -> u64 => u64::from(pgs::get_func_namespace(u0 as u32)));
pg_try_fn!(sift_pdl_pg_get_func_name(u0: u64) -> *const c_char => pge::get_func_name(u0 as u32).cast_const());
leaf!(sift_pdl_pg_builtin_internal(u0: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_attcollation(i2: i64, p0: *mut c_void) -> u64 => u64::from(sift_pg_sys::pg_att_collation(sift_pg_sys::pg_tupdesc_full_attr(sift_pg_sys::pg_relation_desc(p0.cast()), (i2 - 1) as usize))));
leaf!(sift_pdl_pg_try_prepare_where(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> (out_p3: *mut c_void, out_u0: u64));
leaf!(sift_pdl_pg_f2_journal_take(p0: *mut c_void, p1: *mut c_void, p2: *mut sift_abi::HostSnap, p3: *mut c_void, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_jrnl_unchanged(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut sift_abi::HostSnap) -> (out_u0: u64));
leaf!(sift_pdl_pg_f2_journal_unaffected(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut sift_abi::HostSnap, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_f2_journal_key(p0: *mut c_void, p1: *mut c_void) -> (out_i2: i64, out_u0: u64));
leaf!(sift_pdl_pg_f2_journal_dirty(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void, p4: *mut c_void, u0: u64, u1: u64, u2: u64) -> (out_u0: u64));
leaf!(
    sift_pdl_pg_f2_journal_resolve(
        i2: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u0: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_f2_journal_ready(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(
    sift_pdl_pg_f2_journal_bind_lock(
        i2: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
    ) -> ()
);
leaf!(sift_pdl_pg_f2_journal_enable(i2: i64, p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_f2_track_install(p0: *mut c_void, p1: *mut c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_col_drain_writers(u0: u64, u1: u64) -> ());
leaf!(sift_pdl_pg_jrnl_on(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_conn_relation_oid(p0: *mut c_void, p1: *mut c_void, u0: u64, u1: u64, u2: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_conn_keys_free(p0: *mut c_void) -> () => crate::host::sift_conn_keys_free(p0.cast()));
leaf!(sift_pdl_pg_conn_depend(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_col_row_key_unique(i2: i64, p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_agg_relid_has_rls(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_is_index(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_is_index_oid(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_track_on(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_options_row_key(p0: *mut c_void) -> (out: *const c_char));
leaf!(sift_pdl_pg_col_options_preagg(p0: *mut c_void) -> (out: *const c_char));
leaf!(sift_pdl_pg_meta_resolve_major(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_f2_def_top_key(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_ident_take(p0: *mut c_void, p2: *mut c_void) -> (out_p0: *mut c_void, out_p1: *mut c_void));
leaf!(sift_pdl_pg_col_schema(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_options(p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_depend_scan_begin(p0: *mut c_void, u0: u64, u1: u64) -> ());
leaf!(sift_pdl_pg_depend_scan_next(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_depend_scan_end(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_dependencies(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(
    sift_pdl_pg_object_address_set(
        i2: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        u0: u64,
        u1: u64,
        u2: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_find_options(u0: u64) -> (out_p0: *mut c_void, out_p1: *mut c_void));
leaf!(sift_pdl_pg_am_col_amoptions(u0: u64) -> (out_p0: *mut c_void));
leaf!(sift_pdl_pg_register_snapshot(p0: *mut sift_abi::HostSnap) -> (out: *mut c_void));
leaf!(sift_pdl_pg_get_latest_snapshot() -> (out: *mut sift_abi::HostSnap));
leaf!(sift_pdl_pg_active_snapshot_set() -> (out: *mut c_void));
pg_try_fn!(#[cfg(feature = "testing")] sift_pdl_pg_get_active_snapshot() -> *mut sift_abi::HostSnap => pgs::GetActiveSnapshot());
leaf!(sift_pdl_pg_table_beginscan(p0: *mut c_void, p1: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_table_scan_getnextslot(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_table_endscan(p0: *mut c_void) -> ());
pg_try_fn!(sift_pdl_pg_table_slot_create(p0: *mut c_void, p1: *mut c_void) -> *mut c_void => pgs::table_slot_create(p0.cast(), p1.cast()).cast());
pg_try_fn!(sift_pdl_pg_exec_drop_single_tuple_table_slot(p0: *mut c_void) -> () => pgs::ExecDropSingleTupleTableSlot(p0.cast()));
leaf!(sift_pdl_pg_exec_clear_tuple(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_slot_getattr(i2: i64, p0: *mut c_void) -> (out_u0: u64, out_u1: u64));
leaf!(sift_pdl_pg_toast_raw_datum_size(u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_datum_get_text_pp(u0: u64) -> (out_p0: *mut c_void, out_p1: *mut c_void, out_u1: u64, out_u2: u64));
pg_try_fn!(sift_pdl_pg_cstring_to_text_with_len(p0: *mut c_void, u0: u64) -> *mut sift_abi::handles::Varlena => pgs::cstring_to_text_with_len(p0.cast(), u0 as c_int));
leaf!(sift_pdl_pg_construct_array(i2: i64, i3: i64, p0: *mut c_void, u0: u64, u1: u64, u2: u64) -> (out: *mut c_void));
leaf!(
    sift_pdl_pg_ixscan_init2(
        i2: i64,
        i3: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        p3: *mut c_void,
    ) -> ()
);
leaf!(sift_pdl_pg_ixscan_rescan(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_ixscan_next(p0: *mut c_void) -> (out_u0: u64, out_u1: u64, out_u2: u64, out_u3: u64, out_u4: u64));
leaf!(sift_pdl_pg_index_beginscan(i2: i64, p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> (out_p3: *mut c_void));
#[inline]
pub(super) fn sift_pdl_pg_index_rescan(
    i2: i64,
    p0: *mut c_void,
    p1: *mut c_void,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        pge::sift_pg_index_rescan(p0, p1, i2 as c_int, err)
    })
}
leaf!(sift_pdl_pg_index_getnext_slot(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
#[inline]
pub(super) fn sift_pdl_pg_index_endscan(p0: *mut c_void) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe { pge::sift_pg_index_endscan(p0, err) })
}
leaf!(
    sift_pdl_pg_scan_key_entry_initialize(
        i2: i64,
        i3: i64,
        p0: *mut c_void,
        u0: u64,
        u1: u64,
        u2: u64,
        u3: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_hash_create(i2: i64, p0: *mut c_void, p1: *mut c_void, u0: u64, u1: u64) -> (out_p2: *mut c_void));
leaf!(sift_pdl_pg_hash_search(i2: i64, p0: *mut c_void, p1: *mut c_void) -> (out_p2: *mut c_void, out_u0: u64));
pg_try_fn!(sift_pdl_pg_create_executor_state() -> *mut c_void => pgs::CreateExecutorState().cast());
leaf!(sift_pdl_pg_exec_init_qual(p0: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_get_per_tuple_expr_context(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_exec_reset_tuple_table(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_relation_get_index_attr_bitmap(p0: *mut c_void) -> (out: *const c_void));
leaf!(sift_pdl_pg_eval_qual(p0: *mut c_void, p1: *mut c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_datum_estimate_space(i2: i64, u0: u64, u2: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_datum_serialize(i2: i64, p0: *mut c_void, u0: u64, u1: u64) -> (out_p0: *mut c_void));
leaf!(sift_pdl_pg_datum_restore(p0: *mut c_void) -> (out_p0: *mut c_void, out_u0: u64));
leaf!(
    sift_pdl_pg_mem_init(
        i2: i64,
        i3: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u0: u64,
        u1: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_mem_generation_create(p0: *mut c_void, p1: *mut c_void) -> (out: *mut c_void));
leaf!(sift_pdl_pg_commit_memory(p0: *mut c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_pag_sample_distinct(i2: i64, i3: i64, p0: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_parse_select(p0: *mut c_void) -> (out_p1: *mut c_void));
leaf!(sift_pdl_pg_agg_date_trunc_source(p0: *mut c_void) -> (out_i1: i64, out_p1: *mut c_void));
leaf!(sift_pdl_pg_const_literal(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_cdi_gran_remaps(p0: *mut c_void, p1: *mut c_void, u0: u64) -> (out_u1: u64));
leaf!(sift_pdl_pg_vis_inserted(p0: *mut c_void, p1: *mut c_void, u0: u64) -> (out_i2: i64));
leaf!(sift_pdl_pg_tbl_f2_vis_begin(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut sift_abi::HostSnap, u0: u64, u1: u64, u2: u64, u3: u64) -> (out_p4: *mut c_void));
leaf!(sift_pdl_pg_col_delta_read_captured_chain(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void, p4: *mut c_void, p5: *mut c_void, p6: *mut c_void, u0: u64, u1: u64, u2: u64, u3: u64, u4: u64) -> (out_p7: *mut c_void));
leaf!(sift_pdl_pg_decode_dv(p0: *mut c_void, p1: *mut c_void, u0: u64, u1: u64, u2: u64) -> (out_p3: *mut c_void, out_p4: *mut c_void));
leaf!(sift_pdl_pg_serialize_dv(p0: *mut c_void) -> (out_p1: *mut c_void, out_u0: u64));
leaf!(sift_pdl_pg_serialize_dv_chain(p0: *mut c_void, p1: *mut c_void) -> (out_p2: *mut c_void, out_u0: u64));
leaf!(sift_pdl_pg_read_dv(p0: *mut c_void, p1: *mut c_void, u0: u64, u1: u64, u2: u64) -> (out_p2: *mut c_void));
leaf!(sift_pdl_pg_pgstat_count_index_scan(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_stat_add(i2: i64, i3: i64) -> ());
