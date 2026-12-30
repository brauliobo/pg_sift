use sift_pg_base::pg::frame::global as pg_global;
pub mod bounds;
pub mod bounds_exists;
pub mod call_raises;
pub mod call_raises_ops;
pub mod dim_keys;
pub mod exists_plan;
pub mod exists_rel;
pub mod exists_split;
pub mod host_spec;
pub mod inset;
pub mod jsonb;
pub mod jsonb_exact;
pub mod keys_src;
pub mod lat_keys;
pub mod lat_memo;
pub mod lat_plan;
pub mod lat_run;
mod leaf;
mod native;
pub mod periodic_text;
pub mod pg;
pub mod root_pg_cb;
pub mod safety;
pub mod safety_host;
pub mod safety_pred;
pub mod sip;
pub mod sip_plan;
pub mod unique_key;
pub mod util;

pub(crate) fn pg_entry<T: Copy>(default: T, call: impl FnOnce() -> Result<T, sift_host::SiftError>) -> T {
    unsafe {
        pg_global::result_out(default, |out| {
            *out = call()?;
            Ok(())
        })
    }
}

#[macro_export]
macro_rules! ile_pg_entry {
    ($default:expr, $body:block) => {
        $crate::ile::pg_entry($default, || $body)
    };
}
#[unsafe(no_mangle)]
pub static sift_vtbl_agg_plan_ile: sift_pg_base::FnTable<58> = sift_pg_base::FnTable([
    bounds_exists::agg_date_in_range as *const (),
    bounds_exists::agg_int_const_in as *const (),
    bounds_exists::agg_interval_day_bounds as *const (),
    call_raises::agg_rte_raises_itself as *const (),
    call_raises::agg_volatile_call_quiet as *const (),
    call_raises_ops::agg_builtin_call_raises_queries as *const (),
    call_raises_ops::agg_type_user_compared as *const (),
    host_spec::sift_agg_spec_of_source as *const (),
    host_spec::sift_agg_xdim_key_col as *const (),
    inset::sift_agg_array_elems as *const (),
    inset::sift_agg_array_ints as *const (),
    inset::sift_agg_inset_of as *const (),
    inset::sift_agg_text_cost as *const (),
    keys_src::sift_agg_base_rel_ok as *const (),
    keys_src::sift_agg_plan_scan_quals as *const (),
    keys_src::sift_agg_rel_sources_alloc as *const (),
    keys_src::sift_agg_source_usable as *const (),
    keys_src::sift_agg_table_lead as *const (),
    keys_src::sift_agg_table_spec_cost as *const (),
    safety::agg_aggref_raises as *const (),
    safety::agg_query_has_rls as *const (),
    safety::agg_rel_security_ok as *const (),
    safety::agg_relid_has_rls as *const (),
    safety::agg_rinfos_may_raise as *const (),
    safety::agg_rte_has_rls as *const (),
    safety::agg_sort_raises as *const (),
    safety::agg_window_frame_raises as *const (),
    safety_pred::agg_index_col as *const (),
    safety_pred::agg_index_complete as *const (),
    safety_pred::agg_node_alone as *const (),
    safety_pred::agg_node_has_exec_param as *const (),
    safety_pred::agg_node_has_extern_param as *const (),
    safety_pred::agg_node_has_param as *const (),
    safety_pred::agg_node_null_on_null as *const (),
    safety_pred::agg_op_strategy as *const (),
    safety_pred::agg_planned_query_may_raise as *const (),
    safety_pred::agg_planned_virtual_expr_may_raise_opt as *const (),
    safety_pred::agg_unplanned_node_may_raise as *const (),
    sip_plan::sift_agg_sip_begin_attrs as *const (),
    sip_plan::sift_agg_sip_plan_init as *const (),
    sip_plan::sift_agg_sip_read_attrs as *const (),
    sip_plan::sift_agg_sip_rel_paths as *const (),
    unique_key::sift_agg_unique_column as *const (),
    unique_key::sift_agg_unique_key as *const (),
    util::jsonb_lit as *const (),
    util::jsonpath_key as *const (),
    util::jsonpath_lit as *const (),
    util::jsonpath_vars as *const (),
    util::sift_agg_force_price as *const (),
    util::sift_agg_input_holds as *const (),
    util::sift_agg_packed_has_volatile as *const (),
    util::sift_agg_rel_open as *const (),
    util::sift_agg_rel_owned as *const (),
    util::sift_agg_session_dependent as *const (),
    util::sift_gj_bits_close as *const (),
    util::sift_gj_bits_get as *const (),
    util::sift_gj_bits_open as *const (),
    util::sift_gj_bits_set as *const (),
]);

pub(crate) fn make_subquery_scan_path(
    sub_rti: u64,
    rte_kind_subquery: u64,
    outer_pt: u64,
    subroot: *mut sift_abi::PgNode,
    proj: u64,
    proj_cost: u64,
) -> Result<u64, sift_host::SiftError> {
    let dim_rel =
        native::make_raw(8, 6, 0, sub_rti, rte_kind_subquery, outer_pt, subroot, 0, core::ptr::null_mut())?[0];
    Ok(native::make_raw(8, 7, dim_rel, proj, proj_cost, 0, core::ptr::null_mut(), 0, core::ptr::null_mut())?[0])
}
