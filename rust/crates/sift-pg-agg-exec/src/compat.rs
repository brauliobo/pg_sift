//! Transitional module aliases preserving pre-`agg::exec` paths for untouched sibling modules.

#![allow(unused_imports)]

#[cfg(feature = "host-pg")]
pub mod agg1_exec_ffi {
    pub use crate::abi::agg as abi;
    pub use crate::abi::agg::{CAggAcc, CSiftDistinctStats, CSiftHugeBytes, CSiftKeyDict};
    pub use crate::batch::source as batch_source;
    pub use crate::common::*;
    pub use crate::consts::*;
    pub use crate::distinct::exact as distinct_exact;
    pub use crate::distinct::exports as distinct_exact_ffi;
    pub use crate::distinct::fused_spill as distinct_fused_spill;
    pub use crate::gpu::dict as gpu_dict;
    pub use crate::group::compact as group_compact;
    pub use crate::group::compact_emit as group_compact_emit;
    pub use crate::group::dist_dict as group_dist_dict;
    pub use crate::group::ext as group_ext;
    pub use crate::group::fast as group_fast;
    pub use crate::group::filter_derive as group_filter_derive;
    pub use crate::group::gid_compact as group_gid_compact;
    pub use crate::group::gid_fold as group_gid_fold;
    pub use crate::group::out as group_out;
    pub use crate::group::rec as group_rec;
    pub use crate::group::sets as group_sets;
    pub use crate::group::summary as group_summary;
    pub use crate::par::derive as par_derive;
    pub use crate::par::distinct as par_distinct;
    pub use crate::par::distinct_emit as par_distinct_emit;
    pub use crate::par::dsm as par_dsm;
    pub use crate::par::group as par_group;
    pub use crate::par::group_dict as par_group_dict;
    pub use crate::par::group_p2 as par_group_p2;
    pub use crate::par::gsink as par_gsink;
    pub use crate::par::rows as par_rows;
    pub use crate::par::winpart as par_winpart;
    pub use crate::par::wordsink as par_wordsink;
    pub use crate::shared::exec::CSiftAggBudget;
    pub use crate::spill::set as spill_set;
    pub use crate::sweep::exec as sweep_exec;
    pub use crate::sweep::state as sweep;
    pub use crate::two::cohort as two_cohort_ffi;
    pub use crate::two::plan_exports as two_plan_ffi;
    pub use crate::unnest::join as unnest_join_ffi;
    pub use crate::unnest::path as unnest_path_ffi;
    pub use crate::win::carry as win_carry;
    pub use crate::win::datebin as win_datebin;
    pub use crate::win::dict as win_dict;
    pub use crate::win::winx as win_winx;
    pub use crate::win::winx_exports as win_winx_ffi;
}

#[cfg(feature = "host-pg")]
pub mod agg_core_b_ffi {
    pub use crate::abi::core_args::*;
    pub use crate::abi::state as state_abi;
    pub use crate::common::*;
    pub use crate::pg::externs::sift_rs_owned_drop;
    pub use crate::pipe::callbacks as direct;
    pub use crate::pipe::direct as pipe_direct;
    pub use crate::pipe::exec as pipe_exec;
    pub use crate::pipe::pg_exec;
    pub use crate::pipe::sql as sql_exec;
    pub use crate::pipe::stream_exec;
    pub use crate::pipe::stream_plan;
    pub use crate::scan::col as col_scan;
    pub use crate::scan::direct as scan_direct;
    pub use crate::scan::exec as scan_exec;
    pub use crate::scan::prune as prune_exec;
    pub use crate::topn::tourn as pg_tourn;
    pub use crate::two::cohorts as two_cohorts;
    pub use crate::vexpr::dkey as shells_vexpr;
    pub use crate::vexpr::host as shells;
    pub use crate::vexpr::host_ext as shells_ext;
}

#[cfg(feature = "host-pg")]
pub mod agg_pwt_ffi {
    pub use crate::abi::direct_calls as r3_direct;
    pub use crate::abi::inline as inline_helpers;
    pub use crate::abi::par as abi_par;
    pub use crate::abi::pg_leaves;
    pub use crate::abi::pg_sys;
    pub use crate::abi::win_topn as abi_wt;
    pub use crate::par::dist as par_dist;
    pub use crate::par::exec as par_exec;
    pub use crate::par::exec_strat as par_exec_strat;
    pub use crate::par::fold as par_fold;
    pub use crate::par::fold_merge as par_fold_merge;
    pub use crate::par::node as par_node;
    pub use crate::par::node_exec as par_node_exec;
    pub use crate::par::path as par_path;
    pub use crate::par::path_add as par_path_add;
    pub use crate::par::pin as par_pin;
    pub use crate::par::pin_run as par_pin_run;
    pub use crate::par::radix as par_radix;
    pub use crate::par::radix_io as par_radix_io;
    pub use crate::par::scope as par_scope;
    pub use crate::par::threads_run as par_threads_run;
    pub use crate::par::units as par_units;
    pub use crate::par::win_run as par_win_run;
    pub mod sift_externs {
        pub use crate::abi::entry::sift_window_step;
        pub use crate::abi::externs::*;
        pub use crate::abi::handles::sift_agg_par_admit;
        pub use crate::abi::host_shims::sift_agg_scaled_numeric;
    }
    pub use crate::common::*;
    pub use crate::topn::batch as topn_batch;
    pub use crate::topn::node as topn_node;
    pub use crate::topn::node_exec as topn_node_exec;
    pub use crate::topn::plan as topn_plan;
    pub use crate::topn::plan_cost as topn_plan_cost;
    pub use crate::topn::row_batch as topn_row_batch;
    pub use crate::two::labels as two_labels;
    pub use crate::two::stored_cost as two_cost;
    pub use crate::win::func as win_func;
    pub use crate::win::node as win_node;
    pub use crate::win::plan as win_plan;
    pub use crate::win::plan_node as win_plan_node;
    pub use crate::win::regroup_run as win_regroup_run;
    pub use crate::win::spill_run as win_spill_run;
    pub use crate::win::winx_glue;
    pub mod abi {
        pub use crate::abi::par::*;
        pub use crate::abi::win_topn::*;
    }
}

#[cfg(feature = "host-pg")]
pub mod r3_aex_ffi {
    pub use crate::abi::bridges as c_bridges;
    pub use crate::abi::entry as c_api;
    pub use crate::abi::handles;
    pub use crate::abi::host_shims;
    pub use crate::abi::spec as agg_abi;
    pub use crate::common::*;
    pub use crate::first::exec as first_exec;
    pub use crate::gpu::conn as gpu_conn_api;
    pub use crate::gpu::local as gpu_local;
    pub use crate::gpu::query_api as gpu_query_api;
    pub use crate::gpu::query_compile as gpu_query_compile;
    pub use crate::gpu::scan as gpu_scan;
    pub use crate::gpu::scan_api as gpu_scan_api;
    pub use crate::gpu::slot as gpu_slot;
    pub use crate::gpu::wire as gpu_wire;
    pub use crate::gpu::worker as gpu_worker;
    pub use crate::gpu::worker_api as gpu_worker_api;
    pub use crate::group::abi as group_abi;
    pub use crate::group::argext as argext_ffi;
    pub use crate::group::cells as group_cells;
    pub use crate::group::dist as group_dist;
    pub use crate::group::dist_fused as group_dist_fused;
    pub use crate::group::dist_ops as group_dist_ops;
    pub use crate::group::dist_tiered as group_dist_tiered;
    pub use crate::group::pct;
    pub use crate::group::topk as group_topk;
    pub use crate::leaf;
    pub use crate::par::exec_bridges as par_exec_bridges;
    pub use crate::par::kinds as par_kinds_ffi;
    pub use crate::par::pin_workers as par_pin_ffi;
    pub use crate::par::run as par_run_ffi;
    pub use crate::par::run_fill as par_run_fill_ffi;
    pub use crate::par::threads as par_threads;
    pub use crate::par::win_slots as par_win_slots;
    pub use crate::pipe::gate as pipe_gate;
    pub use crate::pipe::payload as pipe_payload;
    pub use crate::pipe::stream_step as stream_exec;
    pub use crate::scan::open as open_scan_ffi;
    pub use crate::scan::star_index as star_lazy_index_ffi;
    pub use crate::scan::stats as explain_stats;
    pub use crate::scan::vet;
    pub use crate::spill::group as group_spill;
    pub use crate::spill::group_abi as group_spill_abi;
    pub use crate::spill::group_ops as group_spill_ops;
    pub use crate::spill::rows as group_rows;
    pub use crate::spill::rows_abi as group_rows_abi;
    pub use crate::spill::rows_replay as group_rows_replay;
    pub use crate::topn::rows as topn_rows;
    pub use crate::topn::rows_filter as topn_rows_filter;
    pub use crate::topn::scan as topn_scan;
    pub use crate::topn::topk_run as topn_topk_run;
    pub use crate::two::abi as two_abi;
    pub use crate::two::compile as two_compile_api;
    pub use crate::two::direct as two_direct;
    pub use crate::two::disjoint as two_disjoint_api;
    pub use crate::two::exec as two_exec_api;
    pub use crate::two::fold as two_fold;
    pub use crate::two::hash as two_hash;
    pub use crate::two::hash_spill as two_hash_spill;
    pub use crate::two::join as two_join;
    pub use crate::two::join_plan as two_join_api;
    pub use crate::two::ops as two_ops;
    pub use crate::two::ops_exec as two_ops_exec;
    pub use crate::two::plan as two_plan_api;
    pub use crate::two::plan_bridges as two_plan_ffi;
    pub use crate::two::preagg as two_preagg_api;
    pub use crate::two::spine as two_spine_api;
    pub use crate::unnest::cells as unnest_cells;
    pub use crate::unnest::emit as unnest_emit;
    pub use crate::unnest::leaf as unnest_leaf_ffi;
    pub use crate::unnest::plan as unnest_plan_ffi;
    pub use crate::unnest::tail as agg_tail_ffi;
    pub use crate::unnest::test as unnest_test;
    pub use crate::win::frame as win_frame;
    pub use crate::win::frame_eval as win_frame_eval;
    pub use crate::win::partsort as win_partsort;
    pub use crate::win::partsort_exec as win_partsort_exec;
    pub use crate::win::plan_exports as win_plan_ffi;
    pub use crate::win::regroup as win_regroup;
    pub use crate::win::rolling as window_rolling;
    pub use crate::win::spill as win_spill;
    pub use crate::win::stream as window_exec;
    pub use crate::win::stream_abi as window_abi;
    pub use crate::win::stream_step as window_step;
}

pub mod core {
    #[cfg(feature = "host-pg")]
    pub use crate::abi::misc;
    #[cfg(feature = "host-pg")]
    pub use crate::abi::safety;
    pub use crate::abi::vec as abi;
    #[cfg(feature = "host-pg")]
    pub use crate::distinct::dict_seen as dictseen;
    #[cfg(feature = "host-pg")]
    pub use crate::distinct::key as distinct_key;
    #[cfg(feature = "host-pg")]
    pub use crate::f2::bridge_stream as f2_bridge_stream;
    #[cfg(feature = "host-pg")]
    pub use crate::f2::prefetch as f2_prefetch;
    pub use crate::f2::proj as f2_proj;
    pub use crate::f2::proj_pred as f2_proj_pred;
    #[cfg(feature = "host-pg")]
    pub use crate::filter::eval as filter_eval;
    #[cfg(feature = "host-pg")]
    pub use crate::filter::inset;
    #[cfg(feature = "host-pg")]
    pub use crate::filter::periodic;
    pub use crate::filter::pivot as filter_pivot;
    pub use crate::filter::sip;
    #[cfg(feature = "host-pg")]
    pub use crate::filter::sip_pg;
    #[cfg(feature = "host-pg")]
    pub use crate::generic::agg as gen_agg;
    #[cfg(feature = "host-pg")]
    pub use crate::generic::eval as gen_eval;
    #[cfg(feature = "host-pg")]
    pub use crate::generic::eval as s1_gen;
    #[cfg(feature = "host-pg")]
    pub use crate::generic::exports as gen_exports;
    #[cfg(feature = "host-pg")]
    pub use crate::generic::exports as s1_gen_exports;
    #[cfg(feature = "host-pg")]
    pub use crate::gpu::emit as gpu_emit;
    #[cfg(feature = "host-pg")]
    pub use crate::gpu::unwrap as gpu_unwrap;
    #[cfg(feature = "host-pg")]
    pub use crate::gpu::vk;
    #[cfg(feature = "host-pg")]
    pub use crate::group::cmp as group_cmp;
    #[cfg(feature = "host-pg")]
    pub use crate::group::cube_approx;
    #[cfg(feature = "host-pg")]
    pub use crate::group::gj_bits;
    #[cfg(feature = "host-pg")]
    pub use crate::group::keys_src;
    pub use crate::group::lock as group_lock;
    #[cfg(feature = "host-pg")]
    pub use crate::group::spec_pack;
    #[cfg(feature = "host-pg")]
    pub use crate::group::str_keys as group_str;
    #[cfg(feature = "host-pg")]
    pub use crate::hash::dist as ht_dist;
    pub use crate::hash::fused as ht_fused;
    #[cfg(feature = "host-pg")]
    pub use crate::hash::rec as ht_rec;
    #[cfg(feature = "host-pg")]
    pub use crate::hash::table as ht;
    #[cfg(feature = "host-pg")]
    pub use crate::hash::twolevel as ht_twolevel;
    #[cfg(feature = "host-pg")]
    pub use crate::par::distinct_p2 as par_distinct_p2;
    #[cfg(feature = "host-pg")]
    pub use crate::par::group_key as par_group_key;
    #[cfg(feature = "host-pg")]
    pub use crate::par::keytab as par_keytab;
    #[cfg(feature = "host-pg")]
    pub use crate::par::plan as par_plan;
    #[cfg(feature = "host-pg")]
    pub use crate::par::tseries as par_tseries;
    #[cfg(feature = "host-pg")]
    pub use crate::scan::bounds;
    #[cfg(feature = "host-pg")]
    pub use crate::scan::gather;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::test::pg_host as test_pg_host;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::test::radix as test_radix;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::test::store_bridge as test_store_bridge;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::test::suites as test_suites;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::test::suites_topn as test_suites_topn;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::test::vexpr as test_vexpr;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::test::win as test_win;
    pub use crate::two::bridge as two_bridge;
    pub use crate::vexpr::agg_kern as kern;
    #[cfg(feature = "host-pg")]
    pub use crate::vexpr::compile as vexpr_compile;
    #[cfg(feature = "host-pg")]
    pub use crate::vexpr::eval as vexpr_eval;
    pub use crate::vexpr::expr_str;
    pub use crate::vexpr::kern as vexpr_kern;
    #[cfg(feature = "host-pg")]
    pub use crate::vexpr::ops as vexpr_ops;
    #[cfg(feature = "host-pg")]
    pub use crate::vexpr::text;
    #[cfg(feature = "host-pg")]
    pub use crate::vexpr::types as vexpr_types;
    pub use crate::win::tseries as tseries_win;
    #[cfg(feature = "host-pg")]
    pub use crate::win::whole as win_whole;
}
