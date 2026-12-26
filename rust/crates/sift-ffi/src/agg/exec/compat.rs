//! Transitional module aliases preserving pre-`agg::exec` paths for untouched sibling modules.

#![allow(unused_imports)]

#[cfg(feature = "host-pg")]
pub mod agg1_exec_ffi {
    pub use crate::agg::exec::abi::agg as abi;
    pub use crate::agg::exec::abi::agg::{
        CAggAcc, CSiftAggBudget, CSiftDistinctStats, CSiftHugeBytes, CSiftKeyDict,
    };
    pub use crate::agg::exec::batch::source as batch_source;
    pub use crate::agg::exec::common::*;
    pub use crate::agg::exec::consts::*;
    pub use crate::agg::exec::distinct::exact as distinct_exact;
    pub use crate::agg::exec::distinct::exports as distinct_exact_ffi;
    pub use crate::agg::exec::distinct::fused_spill as distinct_fused_spill;
    pub use crate::agg::exec::gpu::dict as gpu_dict;
    pub use crate::agg::exec::group::compact as group_compact;
    pub use crate::agg::exec::group::compact_emit as group_compact_emit;
    pub use crate::agg::exec::group::dist_dict as group_dist_dict;
    pub use crate::agg::exec::group::ext as group_ext;
    pub use crate::agg::exec::group::fast as group_fast;
    pub use crate::agg::exec::group::filter_derive as group_filter_derive;
    pub use crate::agg::exec::group::gid_compact as group_gid_compact;
    pub use crate::agg::exec::group::gid_fold as group_gid_fold;
    pub use crate::agg::exec::group::out as group_out;
    pub use crate::agg::exec::group::rec as group_rec;
    pub use crate::agg::exec::group::sets as group_sets;
    pub use crate::agg::exec::group::summary as group_summary;
    pub use crate::agg::exec::par::derive as par_derive;
    pub use crate::agg::exec::par::distinct as par_distinct;
    pub use crate::agg::exec::par::distinct_emit as par_distinct_emit;
    pub use crate::agg::exec::par::dsm as par_dsm;
    pub use crate::agg::exec::par::group as par_group;
    pub use crate::agg::exec::par::group_dict as par_group_dict;
    pub use crate::agg::exec::par::group_p2 as par_group_p2;
    pub use crate::agg::exec::par::gsink as par_gsink;
    pub use crate::agg::exec::par::rows as par_rows;
    pub use crate::agg::exec::par::winpart as par_winpart;
    pub use crate::agg::exec::par::wordsink as par_wordsink;
    pub use crate::agg::exec::spill::set as spill_set;
    pub use crate::agg::exec::sweep::exec as sweep_exec;
    pub use crate::agg::exec::sweep::state as sweep;
    pub use crate::agg::exec::two::cohort as two_cohort_ffi;
    pub use crate::agg::exec::two::plan_exports as two_plan_ffi;
    pub use crate::agg::exec::unnest::join as unnest_join_ffi;
    pub use crate::agg::exec::unnest::path as unnest_path_ffi;
    pub use crate::agg::exec::win::carry as win_carry;
    pub use crate::agg::exec::win::datebin as win_datebin;
    pub use crate::agg::exec::win::dict as win_dict;
    pub use crate::agg::exec::win::winx as win_winx;
    pub use crate::agg::exec::win::winx_exports as win_winx_ffi;
}

#[cfg(feature = "host-pg")]
pub mod agg_core_b_ffi {
    pub use crate::agg::exec::abi::core_args::*;
    pub(crate) use crate::agg::exec::abi::state as state_abi;
    pub use crate::agg::exec::common::*;
    pub(crate) use crate::agg::exec::pipe::callbacks as direct;
    pub(crate) use crate::agg::exec::pipe::direct as pipe_direct;
    pub use crate::agg::exec::pipe::exec as pipe_exec;
    pub use crate::agg::exec::pipe::pg_exec;
    pub use crate::agg::exec::pipe::sql as sql_exec;
    pub use crate::agg::exec::pipe::stream_exec;
    pub use crate::agg::exec::pipe::stream_plan;
    pub use crate::agg::exec::scan::col as col_scan;
    pub(crate) use crate::agg::exec::scan::direct as scan_direct;
    pub use crate::agg::exec::scan::exec as scan_exec;
    pub use crate::agg::exec::scan::prune as prune_exec;
    pub use crate::agg::exec::topn::tourn as pg_tourn;
    pub use crate::agg::exec::two::cohorts as two_cohorts;
    pub use crate::agg::exec::vexpr::dkey as shells_vexpr;
    pub use crate::agg::exec::vexpr::host as shells;
    pub use crate::agg::exec::vexpr::host_ext as shells_ext;
    pub(crate) use crate::pg::externs::sift_rs_owned_drop;
}

#[cfg(feature = "host-pg")]
pub mod agg_pwt_ffi {
    pub use crate::agg::exec::abi::direct_calls as r3_direct;
    pub use crate::agg::exec::abi::inline as inline_helpers;
    pub use crate::agg::exec::abi::par as abi_par;
    pub use crate::agg::exec::abi::pg_leaves;
    pub use crate::agg::exec::abi::pg_sys;
    pub use crate::agg::exec::abi::win_topn as abi_wt;
    pub use crate::agg::exec::par::dist as par_dist;
    pub use crate::agg::exec::par::exec as par_exec;
    pub use crate::agg::exec::par::exec_strat as par_exec_strat;
    pub use crate::agg::exec::par::fold as par_fold;
    pub use crate::agg::exec::par::fold_merge as par_fold_merge;
    pub use crate::agg::exec::par::node as par_node;
    pub use crate::agg::exec::par::node_exec as par_node_exec;
    pub use crate::agg::exec::par::path as par_path;
    pub use crate::agg::exec::par::path_add as par_path_add;
    pub use crate::agg::exec::par::pin as par_pin;
    pub use crate::agg::exec::par::pin_run as par_pin_run;
    pub use crate::agg::exec::par::radix as par_radix;
    pub use crate::agg::exec::par::radix_io as par_radix_io;
    pub use crate::agg::exec::par::scope as par_scope;
    pub use crate::agg::exec::par::threads_run as par_threads_run;
    pub use crate::agg::exec::par::units as par_units;
    pub use crate::agg::exec::par::win_run as par_win_run;
    pub mod sift_externs {
        pub use crate::agg::exec::abi::externs::*;
        pub(crate) use crate::agg::exec::abi::host_shims::sift_agg_scaled_numeric;
        pub(crate) use crate::agg::exec::abi::{
            entry::sift_window_step, handles::sift_agg_par_admit,
        };
    }
    pub use crate::agg::exec::common::*;
    pub use crate::agg::exec::topn::batch as topn_batch;
    pub use crate::agg::exec::topn::node as topn_node;
    pub use crate::agg::exec::topn::node_exec as topn_node_exec;
    pub use crate::agg::exec::topn::plan as topn_plan;
    pub use crate::agg::exec::topn::plan_cost as topn_plan_cost;
    pub use crate::agg::exec::topn::row_batch as topn_row_batch;
    pub use crate::agg::exec::two::labels as two_labels;
    pub use crate::agg::exec::two::stored_cost as two_cost;
    pub use crate::agg::exec::win::func as win_func;
    pub use crate::agg::exec::win::node as win_node;
    pub use crate::agg::exec::win::plan as win_plan;
    pub use crate::agg::exec::win::plan_node as win_plan_node;
    pub use crate::agg::exec::win::regroup_run as win_regroup_run;
    pub use crate::agg::exec::win::spill_run as win_spill_run;
    pub use crate::agg::exec::win::winx_glue;
    pub mod abi {
        pub use crate::agg::exec::abi::par::*;
        pub use crate::agg::exec::abi::win_topn::*;
    }
}

#[cfg(feature = "host-pg")]
pub mod r3_aex_ffi {
    pub use crate::agg::exec::abi::bridges as c_bridges;
    pub use crate::agg::exec::abi::entry as c_api;
    pub use crate::agg::exec::abi::handles;
    pub use crate::agg::exec::abi::host_shims;
    pub use crate::agg::exec::abi::spec as agg_abi;
    pub use crate::agg::exec::common::*;
    pub use crate::agg::exec::first::exec as first_exec;
    pub use crate::agg::exec::gpu::conn as gpu_conn_api;
    pub use crate::agg::exec::gpu::local as gpu_local;
    pub use crate::agg::exec::gpu::query_api as gpu_query_api;
    pub use crate::agg::exec::gpu::query_compile as gpu_query_compile;
    pub use crate::agg::exec::gpu::scan as gpu_scan;
    pub use crate::agg::exec::gpu::scan_api as gpu_scan_api;
    pub use crate::agg::exec::gpu::slot as gpu_slot;
    pub use crate::agg::exec::gpu::wire as gpu_wire;
    pub use crate::agg::exec::gpu::worker as gpu_worker;
    pub use crate::agg::exec::gpu::worker_api as gpu_worker_api;
    pub use crate::agg::exec::group::abi as group_abi;
    pub use crate::agg::exec::group::argext as argext_ffi;
    pub use crate::agg::exec::group::cells as group_cells;
    pub use crate::agg::exec::group::dist as group_dist;
    pub use crate::agg::exec::group::dist_fused as group_dist_fused;
    pub use crate::agg::exec::group::dist_ops as group_dist_ops;
    pub use crate::agg::exec::group::dist_tiered as group_dist_tiered;
    pub use crate::agg::exec::group::pct;
    pub use crate::agg::exec::group::topk as group_topk;
    pub(crate) use crate::agg::exec::leaf;
    pub use crate::agg::exec::par::exec_bridges as par_exec_bridges;
    pub use crate::agg::exec::par::kinds as par_kinds_ffi;
    pub use crate::agg::exec::par::pin_workers as par_pin_ffi;
    pub use crate::agg::exec::par::run as par_run_ffi;
    pub use crate::agg::exec::par::run_fill as par_run_fill_ffi;
    pub use crate::agg::exec::par::threads as par_threads;
    pub use crate::agg::exec::par::win_slots as par_win_slots;
    pub use crate::agg::exec::pipe::gate as pipe_gate;
    pub use crate::agg::exec::pipe::payload as pipe_payload;
    pub use crate::agg::exec::pipe::stream_step as stream_exec;
    pub use crate::agg::exec::scan::open as open_scan_ffi;
    pub use crate::agg::exec::scan::star_index as star_lazy_index_ffi;
    pub use crate::agg::exec::scan::stats as explain_stats;
    pub use crate::agg::exec::scan::vet;
    pub use crate::agg::exec::spill::group as group_spill;
    pub use crate::agg::exec::spill::group_abi as group_spill_abi;
    pub use crate::agg::exec::spill::group_ops as group_spill_ops;
    pub use crate::agg::exec::spill::rows as group_rows;
    pub use crate::agg::exec::spill::rows_abi as group_rows_abi;
    pub use crate::agg::exec::spill::rows_replay as group_rows_replay;
    pub use crate::agg::exec::topn::rows as topn_rows;
    pub use crate::agg::exec::topn::rows_filter as topn_rows_filter;
    pub use crate::agg::exec::topn::scan as topn_scan;
    pub use crate::agg::exec::topn::topk_run as topn_topk_run;
    pub use crate::agg::exec::two::abi as two_abi;
    pub use crate::agg::exec::two::compile as two_compile_api;
    pub use crate::agg::exec::two::direct as two_direct;
    pub use crate::agg::exec::two::disjoint as two_disjoint_api;
    pub use crate::agg::exec::two::exec as two_exec_api;
    pub use crate::agg::exec::two::fold as two_fold;
    pub use crate::agg::exec::two::hash as two_hash;
    pub use crate::agg::exec::two::hash_spill as two_hash_spill;
    pub use crate::agg::exec::two::join as two_join;
    pub use crate::agg::exec::two::join_plan as two_join_api;
    pub use crate::agg::exec::two::ops as two_ops;
    pub(crate) use crate::agg::exec::two::ops_exec as two_ops_exec;
    pub use crate::agg::exec::two::plan as two_plan_api;
    pub use crate::agg::exec::two::plan_bridges as two_plan_ffi;
    pub use crate::agg::exec::two::preagg as two_preagg_api;
    pub use crate::agg::exec::two::spine as two_spine_api;
    pub use crate::agg::exec::unnest::cells as unnest_cells;
    pub use crate::agg::exec::unnest::emit as unnest_emit;
    pub use crate::agg::exec::unnest::leaf as unnest_leaf_ffi;
    pub use crate::agg::exec::unnest::plan as unnest_plan_ffi;
    pub use crate::agg::exec::unnest::tail as agg_tail_ffi;
    pub use crate::agg::exec::unnest::test as unnest_test;
    pub use crate::agg::exec::win::frame as win_frame;
    pub use crate::agg::exec::win::frame_eval as win_frame_eval;
    pub use crate::agg::exec::win::partsort as win_partsort;
    pub use crate::agg::exec::win::partsort_exec as win_partsort_exec;
    pub use crate::agg::exec::win::plan_exports as win_plan_ffi;
    pub use crate::agg::exec::win::regroup as win_regroup;
    pub use crate::agg::exec::win::rolling as window_rolling;
    pub use crate::agg::exec::win::spill as win_spill;
    pub use crate::agg::exec::win::stream as window_exec;
    pub use crate::agg::exec::win::stream_abi as window_abi;
    pub use crate::agg::exec::win::stream_step as window_step;
}

pub mod core {
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::abi::misc;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::abi::safety;
    pub use crate::agg::exec::abi::vec as abi;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::distinct::dict_seen as dictseen;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::distinct::key as distinct_key;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::f2::bridge_stream as f2_bridge_stream;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::f2::prefetch as f2_prefetch;
    pub use crate::agg::exec::f2::proj as f2_proj;
    pub use crate::agg::exec::f2::proj_pred as f2_proj_pred;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::filter::eval as filter_eval;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::filter::inset;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::filter::periodic;
    pub use crate::agg::exec::filter::pivot as filter_pivot;
    pub use crate::agg::exec::filter::sip;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::filter::sip_pg;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::generic::agg as gen_agg;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::generic::eval as gen_eval;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::generic::eval as s1_gen;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::generic::exports as gen_exports;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::generic::exports as s1_gen_exports;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::gpu::emit as gpu_emit;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::gpu::unwrap as gpu_unwrap;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::gpu::vk;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::group::cmp as group_cmp;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::group::cube_approx;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::group::gj_bits;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::group::keys_src;
    pub use crate::agg::exec::group::lock as group_lock;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::group::spec_pack;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::group::str_keys as group_str;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::hash::dist as ht_dist;
    pub use crate::agg::exec::hash::fused as ht_fused;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::hash::rec as ht_rec;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::hash::table as ht;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::hash::twolevel as ht_twolevel;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::par::distinct_p2 as par_distinct_p2;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::par::group_key as par_group_key;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::par::keytab as par_keytab;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::par::plan as par_plan;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::par::tseries as par_tseries;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::scan::bounds;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::scan::gather;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::agg::exec::test::pg_host as test_pg_host;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::agg::exec::test::radix as test_radix;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::agg::exec::test::store_bridge as test_store_bridge;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::agg::exec::test::suites as test_suites;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::agg::exec::test::suites_topn as test_suites_topn;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::agg::exec::test::vexpr as test_vexpr;
    #[cfg(all(feature = "host-pg", feature = "testing"))]
    pub use crate::agg::exec::test::win as test_win;
    pub use crate::agg::exec::two::bridge as two_bridge;
    pub use crate::agg::exec::vexpr::agg_kern as kern;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::vexpr::compile as vexpr_compile;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::vexpr::eval as vexpr_eval;
    pub use crate::agg::exec::vexpr::expr_str;
    pub use crate::agg::exec::vexpr::kern as vexpr_kern;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::vexpr::ops as vexpr_ops;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::vexpr::text;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::vexpr::types as vexpr_types;
    pub use crate::agg::exec::win::tseries as tseries_win;
    #[cfg(feature = "host-pg")]
    pub use crate::agg::exec::win::whole as win_whole;
}
