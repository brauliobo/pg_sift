use crate::preagg::pdl::{SiftErrBuf, SiftError, SiftStatus, c_void};
use core::ffi::{c_char, c_int};
use sift_abi::{HostMemCtx, HostRel, HostSlot, HostSnap, PgList, PgNode};
use sift_pg_agg_exec::abi::pg_sys as agg_pg;
use sift_pg_agg_plan::plan::host::externs as plan_ext;
use sift_pg_base::pg::{externs as pge, server as pgs};
unsafe extern "C" {
    fn set_sa_opfuncid(opexpr: *mut PgNode);
    fn attnameAttNum(rd: *mut HostRel, attname: *const c_char, sys_col_ok: bool) -> c_int;
    fn op_input_types(opno: u32, lefttype: *mut u32, righttype: *mut u32);
    fn toast_raw_datum_size(value: usize) -> usize;
}
leaf!(sift_pdl_pg_parse_where(p0: *const c_char) -> (out_p1: *mut PgNode, out_p2: *mut c_void, out_u0: u64));
leaf!(sift_pdl_pg_prepare_where(p0: *mut c_void, p1: *mut c_void, p2: *const c_char, u0: u64) -> (out_p3: *mut c_void, out_p4: *mut c_void));
leaf!(sift_pdl_pg_expression_tree_walker(i1: i64, p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_expression_tree_mutator(i1: i64, p0: *mut c_void, p1: *mut c_void) -> (out_p2: *mut c_void));
leaf!(sift_pdl_pg_raw_expression_tree_walker(i1: i64, p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_set_opfuncid(p0: *mut PgNode) -> ());
pg_try_fn!(sift_pdl_pg_set_sa_opfuncid(p0: *mut PgNode) -> () => set_sa_opfuncid(p0));
pg_try_fn!(sift_pdl_pg_expr_type(p0: *mut PgNode) -> u64 => u64::from(pgs::exprType(p0)));
pg_try_fn!(sift_pdl_pg_expr_collation(p0: *mut PgNode) -> u64 => u64::from(pgs::exprCollation(p0)));
pg_try_fn!(sift_pdl_pg_expr_typmod(p0: *mut PgNode) -> u64 => i64::from(agg_pg::exprTypmod(p0.cast())) as u64);
pg_try_fn!(sift_pdl_pg_make_relabel_type(i2: i64, p0: *mut c_void, u0: u64, u1: u64) -> *mut c_void => pge::makeRelabelType(p0.cast(), u0 as u32, i2 as i32, u1 as u32, sift_pg_agg_plan::plan::abi::unnest::COERCE_IMPLICIT_CAST).cast());
leaf!(sift_pdl_pg_make_coalesce(p0: *mut c_void, p1: *mut sift_abi::PgList) -> (out_p2: *mut c_void));
leaf!(sift_pdl_pg_make_var(i2: i64, p0: *mut c_void) -> (out_p1: *mut c_void));
leaf!(sift_pdl_pg_make_range_table(u0: u64) -> (out_p0: *mut PgList));
pg_try_fn!(sift_pdl_pg_eval_const_expressions(p0: *mut PgNode) -> *mut PgNode => pge::eval_const_expressions(core::ptr::null_mut(), p0.cast()).cast());
leaf!(sift_pdl_pg_fix_opfuncids(p0: *mut PgNode) -> ());
leaf!(sift_pdl_pg_equal(p0: *const PgNode, p1: *const PgNode) -> (out_u0: u64));
leaf!(sift_pdl_pg_sys_cache_get_attr(i1: i64, p0: *mut c_void) -> (out_p1: *mut c_void));
leaf!(sift_pdl_pg_pg_class_aclcheck(u0: u64, u1: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_attname_att_num(p0: *mut HostRel, p1: *const c_char) -> u64 => i64::from(attnameAttNum(p0, p1, false)) as u64);
pg_try_fn!(sift_pdl_pg_get_base_type(u0: u64) -> u64 => { let mut tm = -1i32; u64::from(pge::getBaseTypeAndTypmod(u0 as u32, &raw mut tm)) });
pg_try_fn!(sift_pdl_pg_get_atttype(i2: i64, u0: u64) -> u64 => u64::from(pge::get_atttype(u0 as u32, i2 as i16)));
pg_try_fn!(sift_pdl_pg_get_typlen(u0: u64) -> u64 => i64::from(pge::get_typlen(u0 as u32)) as u64);
leaf!(sift_pdl_pg_get_typlenbyvalalign(u0: u64) -> (out_i2: i64, out_u1: u64, out_u2: u64));
pg_try_fn!(sift_pdl_pg_get_collation_isdeterministic(u0: u64) -> u64 => u64::from(sift_pg_agg_exec::two::ops::get_collation_isdeterministic(u0 as u32)));
pg_try_fn!(sift_pdl_pg_get_attname(i2: i64, u0: u64) -> *const c_char => agg_pg::get_attname(u0 as u32, i2 as i16, false).cast_const());
pg_try_fn!(sift_pdl_pg_get_attnum(p0: *const c_char, u0: u64) -> u64 => i64::from(pge::get_attnum(u0 as u32, p0)) as u64);
leaf!(sift_pdl_pg_get_opfamily_member(i2: i64, u0: u64, u1: u64, u2: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_get_opcode(u0: u64) -> u64 => u64::from(agg_pg::get_opcode(u0 as u32)));
pg_try_fn!(sift_pdl_pg_get_commutator(u0: u64) -> u64 => u64::from(pgs::get_commutator(u0 as u32)));
pg_try_fn!(sift_pdl_pg_get_op_opfamily_strategy(u0: u64, u1: u64) -> u64 => i64::from(pge::get_op_opfamily_strategy(u0 as u32, u1 as u32)) as u64);
pg_try_fn!(sift_pdl_pg_op_input_types(u0: u64) -> (u64, u64) => {
    let (mut lt, mut rt) = (0u32, 0u32);
    op_input_types(u0 as u32, &raw mut lt, &raw mut rt);
    (u64::from(lt), u64::from(rt))
});
pg_try_fn!(sift_pdl_pg_get_opfamily_proc(i2: i64, u0: u64, u1: u64, u2: u64) -> u64 => u64::from(pgs::get_opfamily_proc(u0 as u32, u1 as u32, u2 as u32, i2 as i16)));
pg_try_fn!(sift_pdl_pg_get_opname(u0: u64) -> *const c_char => agg_pg::get_opname(u0 as u32).cast_const());
pg_try_fn!(sift_pdl_pg_get_func_namespace(u0: u64) -> u64 => u64::from(pgs::get_func_namespace(u0 as u32)));
pg_try_fn!(sift_pdl_pg_get_func_name(u0: u64) -> *const c_char => pge::get_func_name(u0 as u32).cast_const());
leaf!(sift_pdl_pg_builtin_internal(u0: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_attcollation(i2: i64, p0: *mut HostRel) -> u64 => u64::from(sift_pg_sys::pg_att_collation(sift_pg_sys::pg_tupdesc_full_attr(sift_pg_sys::pg_relation_desc(p0.cast()), (i2 - 1) as usize))));
leaf!(sift_pdl_pg_try_prepare_where(p0: *mut c_void, p1: *mut c_void, p2: *const c_char) -> (out_p3: *mut c_void, out_u0: u64));
pg_try_fn!(sift_pdl_pg_f2_journal_take(p0: *mut c_void, p1: *mut c_void, p2: *mut sift_abi::HostSnap, p3: *mut c_void, u0: u64) -> u64 => sift_pg_f2_storage::storage::root::journal::ops::sift_f2_journal_take(p0.cast(), p1.cast(), p2, u0 != 0, p3.cast()) as u64);
pg_try_fn!(sift_pdl_pg_jrnl_unchanged(p0: *mut HostRel, p1: *mut HostRel, p2: *const c_void, p3: *mut sift_abi::HostSnap) -> u64 => u64::from(sift_pg_col::am::index_api::sift_jrnl_unchanged(p0, p1, p2.cast(), p3)));
pg_try_fn!(sift_pdl_pg_f2_journal_unaffected(p0: *mut HostRel, p1: *mut HostRel, p2: *const c_void, p3: *mut sift_abi::HostSnap, u0: u64) -> u64 => u64::from(sift_pg_f2_storage::storage::root::journal::ops::sift_f2_journal_unaffected(p0, p1, p2.cast(), p3, u0)));
leaf!(sift_pdl_pg_f2_journal_key(p0: *mut HostRel, p1: *mut HostRel) -> (out_i2: i64, out_u0: u64));
pg_try_fn!(sift_pdl_pg_f2_journal_dirty(p0: *mut c_void, p1: *mut c_void, p2: *const c_void, p3: *mut c_void, p4: *mut c_void, u0: u64, u1: u64, u2: u64) -> u64 => sift_pg_f2_storage::storage::root::journal::lookup::sift_f2_journal_dirty(p0.cast(), p1.cast(), p2.cast(), p3.cast(), u0, u1 as u32, u2, p4.cast()) as u64);
leaf!(
    sift_pdl_pg_f2_journal_resolve(
        i2: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *mut c_void,
        u0: u64,
    ) -> ()
);
pg_try_fn!(sift_pdl_pg_f2_journal_ready(p0: *mut HostRel, p1: *mut HostRel) -> u64 => u64::from(sift_pg_f2_storage::storage::root::journal::ops::sift_f2_journal_ready(p0, p1)));
leaf!(
    sift_pdl_pg_f2_journal_bind_lock(
        i2: i64,
        p0: *mut c_void,
        p1: *mut c_void,
        p2: *const c_char,
        p3: *mut c_void,
    ) -> ()
);
pg_try_fn!(sift_pdl_pg_f2_journal_enable(i2: i64, p0: *mut HostRel, p1: *mut HostRel) -> () => sift_pg_f2_storage::storage::root::journal::ops::sift_f2_journal_enable(p0, p1, i2 as i16));
pg_try_fn!(sift_pdl_pg_f2_track_install(p0: *mut HostRel, p1: *mut HostRel, u0: u64) -> () => sift_pg_f2_storage::storage::root::dml::track::sift_f2_track_install(p0, p1, u0 != 0));
pg_try_fn!(sift_pdl_pg_col_drain_writers(u0: u64, u1: u64) -> () => sift_pg_col::am::tramps::sift_col_drain_writers(u0 as u32, u1 as c_int));
pg_try_fn!(sift_pdl_pg_jrnl_on(p0: *mut HostRel) -> u64 => u64::from(sift_pg_col::am::index_api::sift_jrnl_on(p0)));
leaf!(sift_pdl_pg_conn_relation_oid(p0: *const c_char, p1: *const c_char, u0: u64, u1: u64, u2: u64) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_conn_keys_free(p0: *mut c_void) -> () => crate::host::sift_conn_keys_free(p0.cast()));
leaf!(sift_pdl_pg_conn_depend(p0: *mut c_void, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_col_row_key_unique(i2: i64, p0: *mut HostRel) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_agg_relid_has_rls(u0: u64) -> u64 => u64::from(sift_pg_agg_plan::ile::safety::agg_relid_has_rls(u0 as u32)));
pg_try_fn!(sift_pdl_pg_col_is_index(p0: *const HostRel) -> u64 => u64::from(sift_pg_col::am::index_api::sift_col_is_index(p0.cast_mut())));
pg_try_fn!(sift_pdl_pg_col_is_index_oid(u0: u64) -> u64 => u64::from(sift_pg_col::am::index_api::sift_col_is_index_oid(u0 as u32)));
leaf!(sift_pdl_pg_col_track_on(p0: *mut HostRel) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_options_row_key(p0: *mut HostRel) -> (out: *const c_char));
pg_try_fn!(sift_pdl_pg_col_options_preagg(p0: *mut HostRel) -> *const c_char => sift_pg_col::am::connection_api::sift_col_options_preagg(p0));
leaf!(sift_pdl_pg_meta_resolve_major(p0: *mut HostRel) -> (out_u0: u64));
leaf!(sift_pdl_pg_f2_def_top_key(p0: *mut HostRel) -> (out_u0: u64));
leaf!(sift_pdl_pg_ident_take(p0: *const c_char, p2: *const c_char) -> (out_p0: *mut c_void, out_p1: *mut c_void));
leaf!(sift_pdl_pg_col_schema(p0: *mut HostRel) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_options(p0: *const HostRel) -> (out_u0: u64));
leaf!(sift_pdl_pg_depend_scan_begin(p0: *mut c_void, u0: u64, u1: u64) -> ());
leaf!(sift_pdl_pg_depend_scan_next(p0: *mut c_void, p1: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_depend_scan_end(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_dependencies(p0: *mut HostRel, p1: *const c_void) -> ());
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
pg_try_fn!(sift_pdl_pg_register_snapshot(p0: *mut HostSnap) -> *mut HostSnap => agg_pg::RegisterSnapshot(p0));
leaf!(sift_pdl_pg_get_latest_snapshot() -> (out: *mut sift_abi::HostSnap));
leaf!(sift_pdl_pg_active_snapshot_set() -> (out: *mut HostSnap));
pg_try_fn!(#[cfg(feature = "testing")] sift_pdl_pg_get_active_snapshot() -> *mut sift_abi::HostSnap => pgs::GetActiveSnapshot());
leaf!(sift_pdl_pg_table_beginscan(p0: *mut HostRel, p1: *mut HostSnap) -> (out: *mut c_void));
leaf!(sift_pdl_pg_table_scan_getnextslot(p0: *mut c_void, p1: *mut HostSlot) -> (out_u0: u64));
leaf!(sift_pdl_pg_table_endscan(p0: *mut c_void) -> ());
pg_try_fn!(sift_pdl_pg_table_slot_create(p0: *mut HostRel, p1: *mut c_void) -> *mut HostSlot => pgs::table_slot_create(p0, p1.cast()));
pg_try_fn!(sift_pdl_pg_exec_drop_single_tuple_table_slot(p0: *mut HostSlot) -> () => pgs::ExecDropSingleTupleTableSlot(p0));
leaf!(sift_pdl_pg_exec_clear_tuple(p0: *mut HostSlot) -> ());
leaf!(sift_pdl_pg_slot_getattr(i2: i64, p0: *mut HostSlot) -> (out_u0: u64, out_u1: u64));
pg_try_fn!(sift_pdl_pg_toast_raw_datum_size(u0: u64) -> u64 => toast_raw_datum_size(u0 as usize) as u64);
leaf!(sift_pdl_pg_datum_get_text_pp(u0: u64) -> (out_p0: *mut c_void, out_p1: *mut c_void, out_u1: u64, out_u2: u64));
pg_try_fn!(sift_pdl_pg_cstring_to_text_with_len(p0: *const c_char, u0: u64) -> *mut sift_abi::handles::Varlena => pgs::cstring_to_text_with_len(p0, u0 as c_int));
leaf!(sift_pdl_pg_construct_array(i2: i64, i3: i64, p0: *mut c_void, u0: u64, u1: u64, u2: u64) -> (out: *mut c_void));
pg_try_fn!(sift_pdl_pg_ixscan_init2(i2: i64, i3: i64, p0: *mut c_void, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void) -> () => sift_pg_col::am::tramps::sift_ixscan_init2(p0.cast(), p1.cast(), p2.cast(), p3.cast(), 1, i2 as i16, i3 as i16));
pg_try_fn!(sift_pdl_pg_ixscan_rescan(p0: *mut c_void, p1: *mut c_void) -> () => sift_pg_col::am::tramps::sift_ixscan_rescan(p0.cast(), p1.cast()));
leaf!(sift_pdl_pg_ixscan_next(p0: *mut c_void) -> (out_u0: u64, out_u1: u64, out_u2: u64, out_u3: u64, out_u4: u64));
leaf!(sift_pdl_pg_index_beginscan(i2: i64, p0: *mut HostRel, p1: *mut HostRel, p2: *mut HostSnap) -> (out_p3: *mut c_void));
pg_try_fn!(sift_pdl_pg_index_rescan(i2: i64, p0: *mut c_void, p1: *mut c_void) -> () => plan_ext::index_rescan(p0.cast(), p1.cast(), i2 as c_int, core::ptr::null_mut(), 0));
leaf!(sift_pdl_pg_index_getnext_slot(p0: *mut c_void, p1: *mut HostSlot) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_index_endscan(p0: *mut c_void) -> () => sift_pg_agg_abi::externs::index_endscan(p0.cast()));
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
leaf!(sift_pdl_pg_hash_create(i2: i64, p0: *const c_char, p1: *mut c_void, u0: u64, u1: u64) -> (out_p2: *mut c_void));
pg_try_fn!(sift_pdl_pg_hash_search(i2: i64, p0: *mut c_void, p1: *const c_void) -> (*mut c_void, u64) => {
    let mut found = false;
    let out_p2 = sift_pg_agg_plan::plan::host::scope::run::hash_search(p0, p1.cast_mut(), i2 as c_int, &raw mut found);
    (out_p2, u64::from(found))
});
pg_try_fn!(sift_pdl_pg_create_executor_state() -> *mut sift_abi::PgExecutorState => pgs::CreateExecutorState());
pg_try_fn!(sift_pdl_pg_exec_init_qual(p0: *mut c_void) -> *mut c_void => plan_ext::ExecInitQual(p0.cast(), core::ptr::null_mut()).cast());
leaf!(sift_pdl_pg_get_per_tuple_expr_context(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_exec_reset_tuple_table(p0: *mut c_void) -> ());
leaf!(sift_pdl_pg_relation_get_index_attr_bitmap(p0: *mut HostRel) -> (out: *const sift_abi::PgBitmapset));
leaf!(sift_pdl_pg_eval_qual(p0: *mut c_void, p1: *mut c_void, u0: u64) -> ());
pg_try_fn!(sift_pdl_pg_datum_estimate_space(i2: i64, u0: u64, u2: u64) -> u64 => agg_pg::datumEstimateSpace(u0, false, u2 != 0, i2 as c_int) as u64);
pg_try_fn!(sift_pdl_pg_datum_serialize(i2: i64, p0: *mut c_char, u0: u64, u1: u64) -> *mut c_char => {
    let mut ptr = p0;
    agg_pg::datumSerialize(u0, false, u1 != 0, i2 as c_int, &raw mut ptr);
    ptr
});
pg_try_fn!(sift_pdl_pg_datum_restore(p0: *mut c_char) -> (*mut c_char, u64) => {
    let mut ptr = p0;
    let mut isnull = false;
    let val = agg_pg::datumRestore(&raw mut ptr, &raw mut isnull);
    (ptr, val)
});
pg_try_fn!(sift_pdl_pg_mem_init(i2: i64, i3: i64, p0: *mut c_void, p1: *const c_char, p2: *mut c_void, u0: u64, u1: u64) -> () => crate::host::sift_mem_init(p0.cast(), p1, p2.cast(), u0 != 0, u1 as c_int, i2 as c_int, i3 as c_int));
leaf!(sift_pdl_pg_mem_generation_create(p0: *mut HostMemCtx, p1: *const c_char) -> (out: *mut HostMemCtx));
leaf!(sift_pdl_pg_commit_memory(p0: *mut c_void, u0: u64) -> ());
pg_try_fn!(sift_pdl_pg_pag_sample_distinct(i2: i64, i3: i64, p0: *const c_void) -> u64 => u64::from(crate::preagg::plan::sift_pag_sample_distinct(p0.cast(), i2 as c_int, i3 as u32)));
leaf!(sift_pdl_pg_parse_select(p0: *const c_char) -> (out_p1: *mut c_void));
leaf!(sift_pdl_pg_agg_date_trunc_source(p0: *const PgNode) -> (out_i1: i64, out_p1: *mut PgNode));
leaf!(sift_pdl_pg_const_literal(p0: *const PgNode, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_cdi_gran_remaps(p0: *const c_void, p1: *mut c_void, u0: u64) -> (out_u1: u64));
leaf!(sift_pdl_pg_vis_inserted(p0: *const c_void, p1: *mut c_void, u0: u64) -> (out_i2: i64));
leaf!(sift_pdl_pg_tbl_f2_vis_begin(p0: *mut HostRel, p1: *mut c_void, p2: *mut c_void, p3: *mut HostSnap, u0: u64, u1: u64, u2: u64, u3: u64) -> (out_p4: *mut c_void));
leaf!(sift_pdl_pg_col_delta_read_captured_chain(p0: *mut HostRel, p1: *const c_void, p2: *const c_void, p3: *mut c_void, p4: *const c_void, p5: *const c_void, p6: *const c_void, u0: u64, u1: u64, u2: u64, u3: u64, u4: u64) -> (out_p7: *mut c_void));
leaf!(sift_pdl_pg_decode_dv(p0: *const c_void, p1: *const c_void, u0: u64, u1: u64, u2: u64) -> (out_p3: *mut c_void, out_p4: *mut c_void));
leaf!(sift_pdl_pg_serialize_dv(p0: *const c_void) -> (out_p1: *mut c_void, out_u0: u64));
leaf!(sift_pdl_pg_serialize_dv_chain(p0: *const c_void, p1: *const c_void) -> (out_p2: *mut c_void, out_u0: u64));
leaf!(sift_pdl_pg_read_dv(p0: *const c_void, p1: *mut c_void, u0: u64, u1: u64, u2: u64) -> (out_p2: *mut c_void));
leaf!(sift_pdl_pg_pgstat_count_index_scan(p0: *mut HostRel) -> ());
pg_try_fn!(sift_pdl_pg_stat_add(i2: i64, i3: i64) -> () => sift_pg_agg_plan::plan::bridge::support::sift_stat_add(i2 as c_int, i3));
