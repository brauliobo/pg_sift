//! Transitional module aliases preserving the pre-`agg::plan` paths that sibling
//! domains still import. Delete each block once its last importer moves over.

#![allow(unused_imports)]

pub(crate) mod agg_core_consts {
    pub(crate) use crate::agg::plan::consts::END_TIMESTAMP;
    pub(crate) use crate::agg::plan::consts::F_JSONB_TYPEOF;
    pub(crate) use crate::agg::plan::consts::FIRST_LOW_INVALID_HEAP_ATT;
    pub(crate) use crate::agg::plan::consts::PVC_RECURSE_PLACEHOLDERS;
    pub(crate) use crate::agg::plan::consts::SAGG_J_INNER_EQUI;
    pub(crate) use crate::agg::plan::consts::SAGG_J_LEFT_EQUI;
    pub(crate) use crate::agg::plan::consts::SAGG_J_SEMI_EQUI;
    pub(crate) use crate::agg::plan::consts::SAGG_SRC_ATTR;
    pub(crate) use crate::agg::plan::consts::SAGG_SRC_DIM;
    pub(crate) use crate::agg::plan::consts::SAGG_SRC_ELEM;
    pub(crate) use crate::agg::plan::consts::SDB_OK;
    pub(crate) use crate::agg::plan::consts::SEEK_SET;
    pub(crate) use crate::agg::plan::consts::SIFT_AGG_BQ_RELID;
    pub(crate) use crate::agg::plan::consts::SIFT_AGG_SCORE_ATTNO;
    pub(crate) use crate::agg::plan::consts::SIFT_CLAUSE_MAX_PREDS;
    pub(crate) use crate::agg::plan::consts::SIFT_KEY_COLS_MAX;
    pub(crate) use crate::agg::plan::consts::SIFT_VEC_ALIGN;
    pub(crate) use crate::agg::plan::consts::SIFT_VEC_PAD;
    pub(crate) use crate::agg::plan::consts::SSC_INT;
    pub(crate) use crate::agg::plan::consts::SSC_STR;
    pub(crate) use crate::agg::plan::consts::SSP_EXACT;
    pub(crate) use crate::agg::plan::consts::SVD_PG_EXPR;
    pub(crate) use crate::agg::plan::consts::TAG_AGGREF;
    pub(crate) use crate::agg::plan::consts::TAG_PARAM;
    pub(crate) use crate::agg::plan::consts::TAG_PHV;
    pub(crate) use crate::agg::plan::consts::TAG_VAR;
    pub(crate) use crate::agg::plan::consts::TAG_WINDOWFUNC;
    pub(crate) use crate::agg::plan::consts::UUID_LEN;
}

#[cfg(feature = "host-pg")]
pub(crate) mod agg_core_plan {
    pub(crate) use crate::agg::plan::abi::join as join_abi;
    pub(crate) use crate::agg::plan::abi::star as star_abi;
    pub(crate) use crate::agg::plan::bridge::pg_common::CSiftArrayLayout;
    pub(crate) use crate::agg::plan::bridge::pg_common::SiftPmLeafArgs;
    pub(crate) use crate::agg::plan::bridge::pg_common::err_limit;
    pub(crate) use crate::agg::plan::bridge::pg_common::err_sqlstate;
    pub(crate) use crate::agg::plan::bridge::pg_common::sift_agg_class;
    pub(crate) use crate::agg::plan::bridge::pg_common::sift_f4_datum_wide;
    pub(crate) use crate::agg::plan::bridge::pg_common::sift_hash_budget;
    pub(crate) use crate::agg::plan::consts;
    pub(crate) use crate::agg::plan::fuse::scope as plan_fuse_scope;
    pub(crate) use crate::agg::plan::hybrid::sel as hybrid_sel_ffi;
    pub(crate) use crate::agg::plan::hybrid::state as hybrid_state;
    pub(crate) use crate::agg::plan::join::asof_exec as join_asof_exec_ffi;
    pub(crate) use crate::agg::plan::join::batch_agg as join_batch_agg_ffi;
    pub(crate) use crate::agg::plan::join::plan as join_plan_ffi;
    pub(crate) use crate::agg::plan::join::push as join_push_ffi;
    pub(crate) use crate::agg::plan::join::series as join_series;
    pub(crate) use crate::agg::plan::order::bsort;
    pub(crate) use crate::agg::plan::order::bsort_cursor;
    pub(crate) use crate::agg::plan::pb;
    pub(crate) use crate::agg::plan::qual::exports as qual_exports;
    pub(crate) use crate::agg::plan::qual::jsonb as qual_jsonb;
    pub(crate) use crate::agg::plan::qual::scan_keys as agg2_qual;
    pub(crate) use crate::agg::plan::scope::col_keys as col_scope_keys;
    pub(crate) use crate::agg::plan::scope::keymap as agg2_scope_keymap;
    pub(crate) use crate::agg::plan::scope::scan_shell as agg2_scope;
    pub(crate) use crate::agg::plan::spill::host as host_spill;
    pub(crate) use crate::agg::plan::star::dense as star_dense;
    pub(crate) use crate::agg::plan::star::intersect as star_intersect;
    pub(crate) use crate::agg::plan::star::probe as star_probe;
    pub(crate) use crate::agg::plan::star::probe_batch as star_probe_batch;
    pub(crate) use crate::agg::plan::star::push as star_push;
    pub(crate) use crate::agg::plan::star::run_exports as star_run_exports;
    pub(crate) use crate::agg::plan::unnest::cursor as unnest_core;
    pub(crate) mod star_lazy_ffi {
        pub(crate) use crate::agg::plan::star::lazy::exec::sift_star_lazy_same;
        pub(crate) use crate::agg::plan::star::lazy::exec::sift_star_lazy_same_pay;
    }
}

pub(crate) mod agg_plan_ffi {
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::abi::scope as scope_abi;
    pub(crate) use crate::agg::plan::cost::model as cost;
    pub(crate) use crate::agg::plan::expr::acc_wide;
    pub(crate) use crate::agg::plan::expr::calendar as cal;
    pub(crate) use crate::agg::plan::group::distinct_tiered;
    pub(crate) use crate::agg::plan::group::distinct_u64;
    pub(crate) use crate::agg::plan::group::du64_grouped as distinct_du64g;
    pub(crate) use crate::agg::plan::group::rawkey;
    pub(crate) use crate::agg::plan::ir::shape_refuse;
    pub(crate) use crate::agg::plan::order::tournament as tourn;
    pub(crate) use crate::agg::plan::order::tournament_abi as tourn_ffi;
    pub(crate) use crate::agg::plan::qual::adaptive as filter_adapt;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::keys_cube as scope_keys_cube;
    pub(crate) use crate::agg::plan::scope::options as scope;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::plan_driver as scope_plan_driver;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::plan_path as scope_plan_path_rt;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::route_plan as scope_route_host_rt;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::scan as scope_scan_rt;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::scan_weights as scope_scan;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::topk_route as scope_topk_route_ffi;
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::scope::union_probe as scope_union_probe;
}

#[cfg(feature = "host-pg")]
pub(crate) mod agg_plan_pl_rest_ffi {
    pub(crate) use crate::agg::plan::abi::rewrite as abi;
    pub(crate) use crate::agg::plan::bridge::ast_helpers;
    pub(crate) use crate::agg::plan::bridge::rewrite_host as host;
    pub(crate) use crate::agg::plan::rewrites::path_build;
    pub(crate) use crate::agg::plan::rewrites::plan_core;
    pub(crate) use crate::agg::plan::tail::topk_hooks as pg_hooks_tail;
}

pub(crate) mod planner_ir_ffi {
    #[cfg(feature = "host-pg")]
    pub(crate) use crate::agg::plan::cte::leaf as pl_cte_leaf;
}

#[cfg(feature = "host-pg")]
pub(crate) mod r3_ajsp_ffi {
    pub(crate) use crate::agg::plan::join::lookup_found as join_lookup_found;
    pub(crate) use crate::agg::plan::join::pg_leaf as join_pg_leaf;
    pub(crate) use crate::agg::plan::maint::col_am as col_am_orch;
    pub(crate) use crate::agg::plan::maint::entry as maint_quar_entry_ffi;
    pub(crate) use crate::agg::plan::maint::inspect as maint_inspect;
    pub(crate) use crate::agg::plan::maint::orch as maint_orch;
    pub(crate) use crate::agg::plan::maint::scheduler as maint_orch_ext;
    pub(crate) use crate::agg::plan::maint::step as maint_step;
    pub(crate) use crate::agg::plan::quarantine::orch as quar_orch;
    pub(crate) use crate::agg::plan::quarantine::pg_entry as quar_pg_entry;
    pub(crate) use crate::agg::plan::quarantine::pg_ops as quar_pg_ops;
    pub(crate) use crate::agg::plan::scope::journal_guard as col_scope_guard;
    pub(crate) use crate::agg::plan::scope::route_cache as scope_route;
    pub(crate) use crate::agg::plan::star::run_par as star_run_par;
    pub(crate) use crate::agg::plan::unnest::pairs_api as unnest_pairs;
    pub(crate) mod s1_star_host {
        pub(crate) use crate::agg::plan::star::host::key_filters::sift_agg_star_add_key_filters;
        pub(crate) use crate::agg::plan::star::host::key_filters::sift_agg_star_shared;
        pub(crate) use crate::agg::plan::star::host::sift_agg_star_passes;
    }
}

#[cfg(feature = "host-pg")]
pub(crate) mod r3_apv_ffi {
    pub(crate) use crate::agg::plan::bridge::ast as ast_bridge;
    pub(crate) use crate::agg::plan::dim::lateral_memo as lateral_memo_ffi;
    pub(crate) use crate::agg::plan::expr::coalesce as expr_coal_cache;
    pub(crate) use crate::agg::plan::expr::compile as s1_expr;
    pub(crate) use crate::agg::plan::expr::jsonb_check as jsonb_check_ffi;
    pub(crate) use crate::agg::plan::expr::lower as vexpr_plan_ffi;
    pub(crate) use crate::agg::plan::expr::numeric as expr_num;
    pub(crate) use crate::agg::plan::expr::vector_ops as vexpr_ext;
    pub(crate) use crate::agg::plan::expr::vector_runtime as vexpr_ext_exec;
    pub(crate) use crate::agg::plan::group::driver as group_ffi;
    pub(crate) use crate::agg::plan::group::generic_keys as ht_generic;
    pub(crate) use crate::agg::plan::group::order as group_order_api;
    pub(crate) use crate::agg::plan::group::root as agg_root_ffi;
    pub(crate) use crate::agg::plan::node::col_scan as col_scan_ffi;
    pub(crate) use crate::agg::plan::node::explain_parallel as explain_ffi;
    pub(crate) use crate::agg::plan::node::gpu as gpu_ffi;
    pub(crate) use crate::agg::plan::node::stream as stream_ffi;
    pub(crate) use crate::agg::plan::par::compute as par_compute;
    pub(crate) use crate::agg::plan::par::coord as par_coord;
    pub(crate) use crate::agg::plan::par::path_cost as par_path_cost;
    pub(crate) use crate::agg::plan::par::radix as par_radix;
    pub(crate) use crate::agg::plan::par::window as par_win;
    pub(crate) use crate::agg::plan::s1::exports as s1_exports;
    pub(crate) use crate::agg::plan::s1::host as s1_host;
    pub(crate) use crate::agg::plan::spill::set as ht_spill;
    pub(crate) mod core_a {
        pub(crate) use crate::agg::plan::group::genkeys;
        pub(crate) use crate::agg::plan::group::node as group_node;
        pub(crate) use crate::agg::plan::node::CoreAArgs;
        pub(crate) use crate::agg::plan::node::DEFAULT_COLLATION_OID;
        pub(crate) use crate::agg::plan::node::ca_call;
        pub(crate) use crate::agg::plan::node::ca_op;
        pub(crate) use crate::agg::plan::node::callbacks as node_cb;
        pub(crate) use crate::agg::plan::node::datum;
        pub(crate) use crate::agg::plan::node::explain;
        pub(crate) use crate::agg::plan::node::explain_stats;
        pub(crate) use crate::agg::plan::node::misc;
        pub(crate) use crate::agg::plan::spill::ht_pg;
    }
    pub(crate) mod pipe_ffi {
        pub(crate) use crate::agg::plan::node::pipe::CPipePgArgs;
        pub(crate) use crate::agg::plan::node::pipe::PipeBridge;
        pub(crate) use crate::agg::plan::node::pipe::exports;
        pub(crate) use crate::agg::plan::node::pipe::exports::sift_rs_pipe_run_pure;
    }
}

#[cfg(feature = "host-pg")]
pub(crate) mod unnest_pg {
    pub(crate) use crate::agg::plan::abi::unnest as abi;
    pub(crate) use crate::agg::plan::unnest::cells;
    pub(crate) use crate::agg::plan::unnest::cells::two_dead as cells_two_dead;
    pub(crate) use crate::agg::plan::unnest::cells::vqual as cells_vqual;
    pub(crate) use crate::agg::plan::unnest::elements as unnest_a;
    pub(crate) use crate::agg::plan::unnest::pairs;
    pub(crate) use crate::agg::plan::unnest::pairs_emit;
    pub(crate) use crate::agg::plan::unnest::path_filter;
    pub(crate) use crate::agg::plan::unnest::plan_cost;
    pub(crate) use crate::agg::plan::unnest::test_eval;
}
