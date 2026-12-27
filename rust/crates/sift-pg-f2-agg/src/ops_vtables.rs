//! Format 2 aggregation, scope, order, preagg, and derived C-ABI vtable statics
//! moved from `src/host_pg/` into Rust so their callback implementations need
//! not be `#[unsafe(no_mangle)]`.

use core::ffi::c_void;
use core::ptr;

unsafe extern "C" {
    static sift_agg_scope_plan_methods: c_void;
    fn sift_f2_preagg_cohort_worth_stored(
        specs: *const *const c_void,
        nspecs: i32,
        star_sel: f64,
        dead_probe_cost: f64,
    ) -> bool;
    fn pdl_preagg_reloptions(opts: u64, validate: bool) -> *mut c_void;
    fn scope_options(opts: u64, validate: bool) -> *mut c_void;
    fn sift_scope_hash_options(index: *mut c_void, spec: *mut c_void);
    fn st_proj_options(opts: u64, validate: bool) -> *mut c_void;
}

#[repr(C)]
#[derive(Debug)]
pub struct F2OrderOpsC {
    pub sorted_by: *const c_void,
    pub lead_att: *const c_void,
    pub scan_rows: *const c_void,
    pub rows_end: *const c_void,
    pub rows_serves: u8,
    pub walk_rows: *const c_void,
    pub topn_open: *const c_void,
}
unsafe impl Sync for F2OrderOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_order_ops: F2OrderOpsC = F2OrderOpsC {
    sorted_by: crate::leaf::scan_callbacks::sift_f2_ops_sorted_by as *const c_void,
    lead_att: sift_pg_f2_storage::storage::store::order_preagg_ops::sift_rs_order_lead_att
        as *const c_void,
    scan_rows: crate::scan::fill::scan_morsel::sift_agg_scan_rows as *const c_void,
    rows_end: ptr::null(),
    rows_serves: 1 | 2, // SIFT_ROWS_ALL | SIFT_ROWS_MORSELS
    walk_rows: ptr::null(),
    topn_open: crate::scan::batch::topn::sift_f2_agg_topn_open as *const c_void,
};

#[repr(C)]
#[derive(Debug)]
pub struct F2PreaggOpsC([*const c_void; 5]);
unsafe impl Sync for F2PreaggOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_preagg_ops: F2PreaggOpsC = F2PreaggOpsC([
    sift_pg_f2_storage::storage::store::order_preagg_ops::sift_rs_preagg_keeps_cubes
        as *const c_void,
    sift_pg_f2_storage::storage::store::order_preagg_ops::sift_rs_preagg_answered as *const c_void,
    sift_pg_f2_storage::storage::store::order_preagg_ops::sift_rs_preagg_stored_share
        as *const c_void,
    sift_pg_f2_storage::storage::store::order_preagg_ops::sift_rs_preagg_stored_read_cost
        as *const c_void,
    sift_f2_preagg_cohort_worth_stored as *const c_void,
]);

#[repr(C)]
#[derive(Debug)]
pub struct F2ScopeOpsC([*const c_void; 27]);
unsafe impl Sync for F2ScopeOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_scope_ops: F2ScopeOpsC = F2ScopeOpsC([
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_readable as *const c_void,
    sift_pg_f2_scope::scope::store::cur_rt::pair_currency::sift_f2s_readiness as *const c_void,
    sift_pg_f2_scope::scope::store::storage_api::sift_f2s_derived_readiness as *const c_void,
    sift_pg_f2_scope::scope::store::scope_open_rt::sift_f2_nscopes as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_layout as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_derived_layout as *const c_void,
    sift_pg_f2_scope::scope::store::scope_open_rt::scope_handle::sift_f2_scope_excl_ok
        as *const c_void,
    sift_pg_f2_scope::scope::store::scope_open_rt::scope_handle::sift_f2_scope_ring_eligible
        as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_codes as *const c_void,
    (&raw const sift_agg_scope_plan_methods).cast(),
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_members as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_upper_paths as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_topk_paths as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_route_key as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_route_member as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_rows as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_topk_window_in_reach
        as *const c_void,
    sift_pg_f2_scope::scope::exec::run::core_bridge::sift_f2_scope_members_covered as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_summary_state as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_route_share_est as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_build_router as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_build_member_router
        as *const c_void,
    sift_pg_f2_storage::storage::cube::scope::sift_scope_router_nparts as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_router_counts as *const c_void,
    sift_pg_f2_storage::storage::cube::scope::sift_scope_router_equal as *const c_void,
    sift_pg_f2_storage::storage::cube::scope::sift_scope_router_intersect as *const c_void,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_probe_members as *const c_void,
]);

#[repr(C)]
#[derive(Debug)]
pub struct F2DerivedOpsC {
    pub kind: u32,
    pub options: *const c_void,
    pub ordered: bool,
    pub include: bool,
    pub parallel: bool,
    pub fns: [*const c_void; 17],
}
unsafe impl Sync for F2DerivedOpsC {}

#[unsafe(no_mangle)]
pub static sift_preagg_derived_ops: F2DerivedOpsC = F2DerivedOpsC {
    kind: 6, // SIFT_AM_PREAGG
    options: pdl_preagg_reloptions as *const c_void,
    ordered: false,
    include: true,
    parallel: true,
    fns: [
        sift_pg_f2_scope::preagg::pdl_pg::preagg_spec::part1::sift_preagg_index_base_error
            as *const c_void,
        ptr::null(), // allow_parallel
        ptr::null(), // covers
        ptr::null(), // validate
        ptr::null(), // prepare_build
        ptr::null(), // prepare_concurrent_scan
        sift_pg_f2_scope::preagg::pdl_pg::preagg_spec::part1::sift_preagg_index_prepare
            as *const c_void,
        sift_pg_f2_scope::preagg::api::build_idx::sift_preagg_index_part as *const c_void,
        sift_pg_f2_scope::preagg::api::am_bridge::sift_preagg_reuse_part as *const c_void,
        sift_pg_f2_scope::preagg::api::am_bridge::sift_preagg_index_source_current as *const c_void,
        sift_pg_f2_scope::preagg::api::merge_idx::sift_preagg_index_merge as *const c_void,
        sift_pg_f2_scope::preagg::range_finish_api::sift_preagg_index_finish as *const c_void,
        ptr::null(), // refresh_needed
        ptr::null(), // build
        sift_pg_f2_scope::preagg::pdl_pg::preagg_core::sift_rs_pdl_preagg_hash as *const c_void,
        sift_pg_f2_scope::preagg::pdl_pg::preagg_core::sift_rs_pdl_preagg_col_delta_bloom
            as *const c_void,
        sift_pg_f2_scope::preagg::derived_maint_api::tail::sift_derived_move_idle_tail
            as *const c_void,
    ],
};

#[unsafe(no_mangle)]
pub static sift_scope_derived_ops: F2DerivedOpsC = F2DerivedOpsC {
    kind: 7, // SIFT_AM_SCOPE
    options: scope_options as *const c_void,
    ordered: false,
    include: false,
    parallel: true,
    fns: [
        ptr::null(), // base_error
        ptr::null(), // allow_parallel
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_covers as *const c_void,
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_validate as *const c_void,
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_prepare as *const c_void,
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_prepare_concurrent as *const c_void,
        ptr::null(), // prepare
        ptr::null(), // build_part
        ptr::null(), // reuse_part
        ptr::null(), // check_source
        ptr::null(), // merge_part
        ptr::null(), // finish
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_refresh_needed as *const c_void,
        sift_pg_f2_scope::scope::store::am_rt::summary_maintenance::sift_rs_f2b_am_build
            as *const c_void,
        sift_scope_hash_options as *const c_void,
        ptr::null(), // col_delta_bloom
        sift_pg_f2_scope::scope::store::storage_api::sift_scope_relocate_tail as *const c_void,
    ],
};

#[unsafe(no_mangle)]
pub static sift_proj_derived_ops: F2DerivedOpsC = F2DerivedOpsC {
    kind: 5, // SIFT_AM_PROJ
    options: st_proj_options as *const c_void,
    ordered: true,
    include: true,
    parallel: true,
    fns: [
        ptr::null(), // base_error
        ptr::null(), // allow_parallel
        ptr::null(), // covers
        sift_pg_f2_storage::storage::root::stor_pg::proj_pg::sift_rs_proj_validate as *const c_void,
        ptr::null(), // prepare_build
        ptr::null(), // prepare_concurrent_scan
        sift_pg_f2_storage::storage::root::stor_pg::proj_pg::sift_rs_proj_prepare as *const c_void,
        sift_pg_f2_storage::storage::root::stor_pg::proj_pg::sift_rs_proj_build_part_cb
            as *const c_void,
        sift_pg_f2_storage::storage::root::stor_pg::proj_pg::sift_rs_proj_reuse_part_cb
            as *const c_void,
        ptr::null(), // check_source
        sift_pg_f2_storage::storage::root::stor_pg::proj_pg::sift_rs_proj_merge_part_cb
            as *const c_void,
        ptr::null(), // finish
        ptr::null(), // refresh_needed
        ptr::null(), // build
        sift_pg_f2_storage::storage::root::stor_pg::proj_pg::sift_rs_proj_hash_options_cb
            as *const c_void,
        sift_pg_f2_storage::storage::root::stor_pg::proj_pg::sift_rs_proj_col_delta_bloom_cb
            as *const c_void,
        sift_pg_f2_scope::preagg::derived_maint_api::tail::sift_derived_move_idle_tail
            as *const c_void,
    ],
};

unsafe extern "C" {
    static sift_f2_unnest_par_ops: c_void;
    static sift_f2_delta_ops: c_void;
    static sift_f2_hybrid_ops: c_void;
    static sift_f2_gpu_ops: c_void;
    static sift_f2_zone_ops: c_void;
    static sift_f2_dict_ops: c_void;
    static sift_f2_par_ops: c_void;
    fn sift_agg_unnest_run(
        spec: *const c_void,
        g: *mut c_void,
        heap: *mut c_void,
        index: *mut c_void,
        keys: *mut c_void,
        nkeys: i32,
        snap: *mut c_void,
        router: *const c_void,
        stats: *mut c_void,
        star: *mut c_void,
    );
    fn sift_agg_unnest_run_arms(
        cohort: *mut c_void,
        arms: *const c_void,
        heap: *mut c_void,
        index: *mut c_void,
        snap: *mut c_void,
        alone: *mut bool,
    );
    fn sift_agg_unnest_two_level(
        outer_spec: *const c_void,
        outer_group: *mut c_void,
        plan: *const c_void,
        inner_spec: *const c_void,
        inner_group: *mut c_void,
        heap: *mut c_void,
        index: *mut c_void,
        keys: *mut c_void,
        nkeys: i32,
        snap: *mut c_void,
        router: *const c_void,
        stats: *mut c_void,
        star: *mut c_void,
        used_fallback: *mut bool,
    ) -> bool;
    fn sift_agg_unnest_two_level_multi(
        arms: *mut c_void,
        narms: i32,
        heap: *mut c_void,
        index: *mut c_void,
        keys: *mut c_void,
        nkeys: i32,
        snap: *mut c_void,
        router: *const c_void,
    ) -> bool;
    fn sift_two_stream_specs(specs: *const *const c_void, n: i32) -> bool;
}

#[repr(C)]
#[derive(Debug)]
pub struct F2JsonbOpsC {
    pub key_leaf: *const c_void,
    pub member_leaf: *const c_void,
    pub flags_a: [bool; 5],
    pub paths_fns: [*const c_void; 4],
    pub flags_b: [bool; 12],
    pub tail_fns: [*const c_void; 11],
}
unsafe impl Sync for F2JsonbOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_jsonb_ops: F2JsonbOpsC = F2JsonbOpsC {
    key_leaf: sift_pg_f2_storage::storage::store::jsonb::sift_rs_jsonb_key_leaf as *const c_void,
    member_leaf: sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_member_leaf
        as *const c_void,
    flags_a: [true, true, true, true, true],
    paths_fns: [
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_paths_plan_cheap as *const c_void,
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_paths_exact as *const c_void,
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_recordset_exact as *const c_void,
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_float8_paths_bounded
            as *const c_void,
    ],
    flags_b: [true; 12],
    tail_fns: [
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_path_declared as *const c_void,
        sift_agg_unnest_run as *const c_void,
        sift_agg_unnest_run_arms as *const c_void,
        sift_agg_unnest_two_level as *const c_void,
        sift_agg_unnest_two_level_multi as *const c_void,
        crate::two::core::comp::two_preagg_lookup_distinct_ok as *const c_void,
        crate::two::core::comp::two_preagg_gran_set_new as *const c_void,
        sift_pg_f2_scope::scope::exec::two_scope::exec_plan::sift_agg_two_scope_eligible
            as *const c_void,
        sift_two_stream_specs as *const c_void,
        sift_pg_f2_scope::scope::exec::two_scope::exec_plan::sift_agg_two_scope_level
            as *const c_void,
        (&raw const sift_f2_unnest_par_ops).cast(),
    ],
};

#[repr(C)]
#[derive(Debug)]
pub struct F2StoreOpsC {
    pub name: *const core::ffi::c_char,
    pub any_am: bool,
    pub fns: [*const c_void; 9],
    pub ops: [*const c_void; 11],
}
unsafe impl Sync for F2StoreOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_store_ops: F2StoreOpsC = F2StoreOpsC {
    name: c"f2".as_ptr(),
    any_am: false,
    fns: [
        crate::proj::qual_store::sift_r3_rs_f2_owns_rel as *const c_void,
        crate::proj::qual_store::sift_r3_rs_f2_schema as *const c_void,
        crate::proj::qual_store::sift_r3_rs_f2_stats as *const c_void,
        crate::proj::qual_store::sift_r3_rs_f2_open as *const c_void,
        crate::leaf::scan_callbacks::sift_f2_ops_leaf_holds as *const c_void,
        crate::leaf::trampolines::sift_r3_rs_f2_card_view as *const c_void,
        crate::proj::qual_store::sift_r3_rs_f2_cached_open as *const c_void,
        crate::proj::qual_ops::sift_f2_agg_range_prune as *const c_void,
        crate::proj::qual_store::sift_r3_rs_f2_card_leaf as *const c_void,
    ],
    ops: [
        (&raw const sift_f2_delta_ops).cast(),
        (&raw const sift_f2_order_ops).cast(),
        (&raw const sift_f2_preagg_ops).cast(),
        (&raw const sift_f2_scope_ops).cast(),
        (&raw const sift_f2_hybrid_ops).cast(),
        (&raw const sift_f2_gpu_ops).cast(),
        (&raw const sift_f2_zone_ops).cast(),
        (&raw const sift_f2_dict_ops).cast(),
        (&raw const sift_f2_par_ops).cast(),
        (&raw const sift_f2_jsonb_ops).cast(),
        ptr::null(), // conn
    ],
};
