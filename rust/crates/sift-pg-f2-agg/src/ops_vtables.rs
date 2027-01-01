//! Format 2 aggregation, scope, order, preagg, and derived C-ABI vtable statics
//! moved from `src/host_pg/` into Rust so their callback implementations need
//! not be `#[unsafe(no_mangle)]`.

use core::ffi::c_void;
use core::ptr;

unsafe extern "C" {
    static sift_agg_scope_plan_methods: c_void;
    fn sift_f2_preagg_cohort_worth_stored(
        specs: *const *const sift_abi::handles::SiftAggSpec,
        nspecs: i32,
        star_sel: f64,
        dead_probe_cost: f64,
    ) -> bool;
    fn pdl_preagg_reloptions(opts: u64, validate: bool) -> *mut c_void;
    fn scope_options(opts: u64, validate: bool) -> *mut c_void;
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
    sorted_by: crate::leaf::scan_callbacks::sift_f2_ops_sorted_by as *const _,
    lead_att: sift_pg_f2_storage::storage::store::order_preagg::sift_rs_order_lead_att as *const _,
    scan_rows: crate::scan::fill::scan::morsel::sift_agg_scan_rows as *const _,
    rows_end: ptr::null(),
    rows_serves: 0x0f | 0x10, // SIFT_ROWS_ALL | SIFT_ROWS_MORSELS
    walk_rows: ptr::null(),
    topn_open: crate::scan::batch::topn::sift_f2_agg_topn_open as *const _,
};

use sift_pg_base::abi::pg_types::SiftPreaggOps;
#[unsafe(no_mangle)]
pub static sift_f2_preagg_ops: SiftPreaggOps = SiftPreaggOps {
    keeps_cubes: sift_pg_f2_storage::storage::store::order_preagg::sift_rs_preagg_keeps_cubes,
    answered: sift_pg_f2_storage::storage::store::order_preagg::sift_rs_preagg_answered,
    stored_share: sift_pg_f2_storage::storage::store::order_preagg::sift_rs_preagg_stored_share,
    stored_read_cost: Some(sift_pg_f2_storage::storage::store::order_preagg::sift_rs_preagg_stored_read_cost),
    cohort_worth_stored: Some(sift_f2_preagg_cohort_worth_stored),
};

#[repr(C)]
#[derive(Debug)]
pub struct F2ScopeOpsC([*const c_void; 27]);
unsafe impl Sync for F2ScopeOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_scope_ops: F2ScopeOpsC = F2ScopeOpsC([
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_readable as *const _,
    sift_pg_f2_scope::scope::store::cur_rt::pair_currency::sift_f2s_readiness as *const _,
    sift_pg_f2_scope::scope::store::storage_api::sift_f2s_derived_readiness as *const _,
    sift_pg_f2_scope::scope::store::open::sift_f2_nscopes as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_layout as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_derived_layout as *const _,
    sift_pg_f2_scope::scope::store::open::sift_f2_scope_excl_ok as *const _,
    sift_pg_f2_scope::scope::store::open::sift_f2_scope_ring_eligible as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_codes as *const _,
    (&raw const sift_agg_scope_plan_methods).cast(),
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_members as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_upper_paths as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_topk_paths as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_route_key as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_route_member as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_rows as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_topk_window_in_reach as *const _,
    sift_pg_f2_scope::scope::exec::run::core::sift_f2_scope_members_covered as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_key_summary_state as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_route_share_est as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_build_router as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_build_member_router as *const _,
    sift_pg_f2_storage::storage::cube::scope::sift_scope_router_nparts as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_router_counts as *const _,
    sift_pg_f2_storage::storage::cube::scope::sift_scope_router_equal as *const _,
    sift_pg_f2_storage::storage::cube::scope::sift_scope_router_intersect as *const _,
    sift_pg_f2_storage::storage::store::ops_scope::sift_rs_scope_probe_members as *const _,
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
    options: pdl_preagg_reloptions as *const _,
    ordered: false,
    include: true,
    parallel: true,
    fns: [
        sift_pg_f2_scope::preagg::pdl::preagg_spec::validate::sift_preagg_index_base_error as *const _,
        ptr::null(), // allow_parallel
        ptr::null(), // covers
        ptr::null(), // validate
        ptr::null(), // prepare_build
        ptr::null(), // prepare_concurrent_scan
        sift_pg_f2_scope::preagg::pdl::preagg_spec::validate::sift_preagg_index_prepare as *const _,
        sift_pg_f2_scope::preagg::api::build_idx::sift_preagg_index_part as *const _,
        sift_pg_f2_scope::preagg::api::am::sift_preagg_reuse_part as *const _,
        sift_pg_f2_scope::preagg::api::am::sift_preagg_index_source_current as *const _,
        sift_pg_f2_scope::preagg::api::merge_idx::sift_preagg_index_merge as *const _,
        sift_pg_f2_scope::preagg::range_finish_api::sift_preagg_index_finish as *const _,
        ptr::null(), // refresh_needed
        ptr::null(), // build
        sift_pg_f2_scope::preagg::pdl::preagg::sift_rs_pdl_preagg_hash as *const _,
        sift_pg_f2_scope::preagg::pdl::preagg::sift_rs_pdl_preagg_col_delta_bloom as *const _,
        sift_pg_f2_scope::preagg::derived_maint_api::tail::sift_derived_move_idle_tail as *const _,
    ],
};

#[unsafe(no_mangle)]
pub static sift_scope_derived_ops: F2DerivedOpsC = F2DerivedOpsC {
    kind: 7, // SIFT_AM_SCOPE
    options: scope_options as *const _,
    ordered: false,
    include: false,
    parallel: true,
    fns: [
        ptr::null(), // base_error
        ptr::null(), // allow_parallel
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_covers as *const _,
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_validate as *const _,
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_prepare as *const _,
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_prepare_concurrent as *const _,
        ptr::null(), // prepare
        ptr::null(), // build_part
        ptr::null(), // reuse_part
        ptr::null(), // check_source
        ptr::null(), // merge_part
        ptr::null(), // finish
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_f2b_am_refresh_needed as *const _,
        sift_pg_f2_scope::scope::store::am_rt::summary_maintenance::sift_rs_f2b_am_build as *const _,
        sift_pg_f2_scope::scope::store::am_rt::sift_rs_scope_hash_options as *const _,
        ptr::null(), // col_delta_bloom
        sift_pg_f2_scope::scope::store::storage_api::sift_scope_relocate_tail as *const _,
    ],
};

#[unsafe(no_mangle)]
pub static sift_proj_derived_ops: F2DerivedOpsC = F2DerivedOpsC {
    kind: 5, // SIFT_AM_PROJ
    options: st_proj_options as *const _,
    ordered: true,
    include: true,
    parallel: true,
    fns: [
        ptr::null(), // base_error
        ptr::null(), // allow_parallel
        ptr::null(), // covers
        sift_pg_f2_storage::storage::root::stor::proj::sift_rs_proj_validate as *const _,
        ptr::null(), // prepare_build
        ptr::null(), // prepare_concurrent_scan
        sift_pg_f2_storage::storage::root::stor::proj::sift_rs_proj_prepare as *const _,
        sift_pg_f2_storage::storage::root::stor::proj::sift_rs_proj_build_part_cb as *const _,
        sift_pg_f2_storage::storage::root::stor::proj::sift_rs_proj_reuse_part_cb as *const _,
        ptr::null(), // check_source
        sift_pg_f2_storage::storage::root::stor::proj::sift_rs_proj_merge_part_cb as *const _,
        ptr::null(), // finish
        ptr::null(), // refresh_needed
        ptr::null(), // build
        sift_pg_f2_storage::storage::root::stor::proj::sift_rs_proj_hash_options_cb as *const _,
        sift_pg_f2_storage::storage::root::stor::proj::sift_rs_proj_col_delta_bloom_cb as *const _,
        sift_pg_f2_scope::preagg::derived_maint_api::tail::sift_derived_move_idle_tail as *const _,
    ],
};

unsafe extern "C" {
    static sift_f2_delta_ops: c_void;
    static sift_f2_hybrid_ops: c_void;
    static sift_f2_zone_ops: c_void;
    static sift_f2_dict_ops: c_void;
    static sift_f2_par_ops: sift_pg_agg_exec::abi::win_topn::CSiftStoreParOps;
    fn sift_agg_unnest_two_level(
        outer_spec: *const sift_abi::handles::SiftAggSpec,
        outer_group: *mut sift_abi::handles::SiftAggGroup,
        plan: *const c_void,
        inner_spec: *const sift_abi::handles::SiftAggSpec,
        inner_group: *mut sift_abi::handles::SiftAggGroup,
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        keys: *mut sift_pg_sys::pg::ScanKeyData,
        nkeys: i32,
        snap: *mut sift_abi::HostSnap,
        router: *const sift_abi::handles::SiftScopeRouter,
        stats: *mut sift_abi::handles::SiftAggScanStats,
        star: *mut sift_abi::handles::SiftAggStarRun,
        used_fallback: *mut bool,
    ) -> bool;
    fn sift_agg_unnest_two_level_multi(
        arms: *mut c_void,
        narms: i32,
        heap: *mut sift_abi::HostRel,
        index: *mut sift_abi::HostRel,
        keys: *mut sift_pg_sys::pg::ScanKeyData,
        nkeys: i32,
        snap: *mut sift_abi::HostSnap,
        router: *const sift_abi::handles::SiftScopeRouter,
    ) -> bool;
    fn sift_two_stream_specs(specs: *const *const sift_abi::handles::SiftAggSpec, n: i32) -> bool;
}

#[repr(C)]
#[derive(Debug)]
pub struct F2JsonbOpsC {
    pub key_leaf: *const c_void,
    pub member_leaf: *const c_void,
    pub flags_a: [bool; 5],
    pub paths_fns: [*const c_void; 4],
    pub flags_b: [bool; 12],
    pub tail_fns_a: [*const c_void; 7],
    pub two_scope_eligible: Option<sift_pg_agg_exec::abi::win_topn::TwoScopeEligibleFn>,
    pub tail_fns_b: [*const c_void; 3],
}
unsafe impl Sync for F2JsonbOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_jsonb_ops: F2JsonbOpsC = F2JsonbOpsC {
    key_leaf: sift_pg_f2_storage::storage::store::jsonb::sift_rs_jsonb_key_leaf as *const _,
    member_leaf: sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_member_leaf as *const _,
    flags_a: [true, true, true, true, true],
    paths_fns: [
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_paths_plan_cheap as *const _,
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_paths_exact as *const _,
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_recordset_exact as *const _,
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_float8_paths_bounded as *const _,
    ],
    flags_b: [true; 12],
    tail_fns_a: [
        sift_pg_f2_storage::storage::store::jsonb::sift_f2_jsonb_path_declared as *const _,
        sift_pg_f2_scope::scope::unnest::run::sift_agg_unnest_run::<false> as *const _,
        sift_pg_f2_scope::scope::unnest::arms::sift_agg_unnest_run_arms::<false> as *const _,
        sift_agg_unnest_two_level as *const _,
        sift_agg_unnest_two_level_multi as *const _,
        crate::two::core::comp::two_preagg_lookup_distinct_ok as *const _,
        crate::two::core::comp::two_preagg_gran_set_new as *const _,
    ],
    two_scope_eligible: Some(sift_pg_f2_scope::scope::exec::two_scope::level::sift_agg_two_scope_eligible),
    tail_fns_b: [
        sift_two_stream_specs as *const _,
        sift_pg_f2_scope::scope::exec::two_scope::level::sift_agg_two_scope_level as *const _,
        (&raw const sift_pg_f2_scope::scope::unnest::run::participant::FORMAT2_PARTICIPANTS).cast(),
    ],
};

#[unsafe(no_mangle)]
pub static f1_jsonb_ops: F2JsonbOpsC = F2JsonbOpsC {
    key_leaf: sift_pg_f2_scope::scope::unnest::format1::sift_rs_f1_jb_key_leaf as *const _,
    member_leaf: sift_pg_f2_scope::scope::unnest::format1::sift_rs_f1_jb_member_leaf as *const _,
    flags_a: [true, true, false, false, true],
    paths_fns: [ptr::null(); 4],
    flags_b: [true, true, true, true, true, true, false, false, false, true, true, true],
    tail_fns_a: [
        sift_pg_f2_scope::scope::unnest::format1::sift_rs_f1_jb_path_declared as *const _,
        sift_pg_f2_scope::scope::unnest::run::sift_agg_unnest_run::<true> as *const _,
        sift_pg_f2_scope::scope::unnest::arms::sift_agg_unnest_run_arms::<true> as *const _,
        ptr::null(),
        ptr::null(),
        ptr::null(),
        ptr::null(),
    ],
    two_scope_eligible: None,
    tail_fns_b: [
        ptr::null(),
        ptr::null(),
        (&raw const sift_pg_f2_scope::scope::unnest::run::participant::FORMAT1_PARTICIPANTS).cast(),
    ],
};

#[repr(C)]
#[derive(Debug)]
pub struct F2StoreOpsC {
    pub name: *const core::ffi::c_char,
    pub any_am: bool,
    pub fns: [*const c_void; 9],
    pub ops: [*const c_void; 5],
    pub gpu: bool,
    pub more_ops: [*const c_void; 5],
}
unsafe impl Sync for F2StoreOpsC {}

#[unsafe(no_mangle)]
pub static sift_f2_store_ops: F2StoreOpsC = F2StoreOpsC {
    name: c"f2".as_ptr(),
    any_am: false,
    fns: [
        crate::proj::qual_store::sift_r3_rs_f2_owns_rel as *const _,
        crate::proj::qual_store::sift_r3_rs_f2_schema as *const _,
        crate::proj::qual_store::sift_r3_rs_f2_stats as *const _,
        crate::proj::qual_store::sift_r3_rs_f2_open as *const _,
        crate::leaf::scan_callbacks::sift_f2_ops_leaf_holds as *const _,
        crate::leaf::trampolines::sift_r3_rs_f2_card_view as *const _,
        crate::proj::qual_store::sift_r3_rs_f2_cached_open as *const _,
        crate::proj::qual::sift_f2_agg_range_prune as *const _,
        crate::proj::qual_store::sift_r3_rs_f2_card_leaf as *const _,
    ],
    ops: [
        (&raw const sift_f2_delta_ops),
        (&raw const sift_f2_order_ops).cast(),
        (&raw const sift_f2_preagg_ops).cast(),
        (&raw const sift_f2_scope_ops).cast(),
        (&raw const sift_f2_hybrid_ops),
    ],
    gpu: true,
    more_ops: [
        (&raw const sift_f2_zone_ops),
        (&raw const sift_f2_dict_ops),
        (&raw const sift_f2_par_ops).cast(),
        (&raw const sift_f2_jsonb_ops).cast(),
        ptr::null(), // conn
    ],
};
