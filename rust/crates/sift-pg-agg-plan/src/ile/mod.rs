use sift_pg_base::pg::frame::global as pg_global;
pub mod bounds;
pub mod bounds_exists;
pub mod call_raises;
pub mod call_raises_ops;
pub mod common;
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

pub(crate) fn pg_entry<T: Copy>(
    default: T,
    call: impl FnOnce() -> Result<T, sift_host::SiftError>,
) -> T {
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
    bounds_exists::agg_date_in_range as *const ::core::ffi::c_void,
    bounds_exists::agg_int_const_in as *const ::core::ffi::c_void,
    bounds_exists::agg_interval_day_bounds as *const ::core::ffi::c_void,
    call_raises::agg_rte_raises_itself as *const ::core::ffi::c_void,
    call_raises::agg_volatile_call_quiet as *const ::core::ffi::c_void,
    call_raises_ops::agg_builtin_call_raises_queries as *const ::core::ffi::c_void,
    call_raises_ops::agg_type_user_compared as *const ::core::ffi::c_void,
    host_spec::sift_agg_spec_of_source as *const ::core::ffi::c_void,
    host_spec::sift_agg_xdim_key_col as *const ::core::ffi::c_void,
    inset::sift_agg_array_elems as *const ::core::ffi::c_void,
    inset::sift_agg_array_ints as *const ::core::ffi::c_void,
    inset::sift_agg_inset_of as *const ::core::ffi::c_void,
    inset::sift_agg_text_cost as *const ::core::ffi::c_void,
    keys_src::sift_agg_base_rel_ok as *const ::core::ffi::c_void,
    keys_src::sift_agg_plan_scan_quals as *const ::core::ffi::c_void,
    keys_src::sift_agg_rel_sources_alloc as *const ::core::ffi::c_void,
    keys_src::sift_agg_source_usable as *const ::core::ffi::c_void,
    keys_src::sift_agg_table_lead as *const ::core::ffi::c_void,
    keys_src::sift_agg_table_spec_cost as *const ::core::ffi::c_void,
    safety::agg_aggref_raises as *const ::core::ffi::c_void,
    safety::agg_query_has_rls as *const ::core::ffi::c_void,
    safety::agg_rel_security_ok as *const ::core::ffi::c_void,
    safety::agg_relid_has_rls as *const ::core::ffi::c_void,
    safety::agg_rinfos_may_raise as *const ::core::ffi::c_void,
    safety::agg_rte_has_rls as *const ::core::ffi::c_void,
    safety::agg_sort_raises as *const ::core::ffi::c_void,
    safety::agg_window_frame_raises as *const ::core::ffi::c_void,
    safety_pred::agg_index_col as *const ::core::ffi::c_void,
    safety_pred::agg_index_complete as *const ::core::ffi::c_void,
    safety_pred::agg_node_alone as *const ::core::ffi::c_void,
    safety_pred::agg_node_has_exec_param as *const ::core::ffi::c_void,
    safety_pred::agg_node_has_extern_param as *const ::core::ffi::c_void,
    safety_pred::agg_node_has_param as *const ::core::ffi::c_void,
    safety_pred::agg_node_null_on_null as *const ::core::ffi::c_void,
    safety_pred::agg_op_strategy as *const ::core::ffi::c_void,
    safety_pred::agg_planned_query_may_raise as *const ::core::ffi::c_void,
    safety_pred::agg_planned_virtual_expr_may_raise_opt as *const ::core::ffi::c_void,
    safety_pred::agg_unplanned_node_may_raise as *const ::core::ffi::c_void,
    sip_plan::sift_agg_sip_begin_attrs as *const ::core::ffi::c_void,
    sip_plan::sift_agg_sip_plan_init as *const ::core::ffi::c_void,
    sip_plan::sift_agg_sip_read_attrs as *const ::core::ffi::c_void,
    sip_plan::sift_agg_sip_rel_paths as *const ::core::ffi::c_void,
    unique_key::sift_agg_unique_column as *const ::core::ffi::c_void,
    unique_key::sift_agg_unique_key as *const ::core::ffi::c_void,
    util::jsonb_lit as *const ::core::ffi::c_void,
    util::jsonpath_key as *const ::core::ffi::c_void,
    util::jsonpath_lit as *const ::core::ffi::c_void,
    util::jsonpath_vars as *const ::core::ffi::c_void,
    util::sift_agg_force_price as *const ::core::ffi::c_void,
    util::sift_agg_input_holds as *const ::core::ffi::c_void,
    util::sift_agg_packed_has_volatile as *const ::core::ffi::c_void,
    util::sift_agg_rel_open as *const ::core::ffi::c_void,
    util::sift_agg_rel_owned as *const ::core::ffi::c_void,
    util::sift_agg_session_dependent as *const ::core::ffi::c_void,
    util::sift_gj_bits_close as *const ::core::ffi::c_void,
    util::sift_gj_bits_get as *const ::core::ffi::c_void,
    util::sift_gj_bits_open as *const ::core::ffi::c_void,
    util::sift_gj_bits_set as *const ::core::ffi::c_void,
]);
