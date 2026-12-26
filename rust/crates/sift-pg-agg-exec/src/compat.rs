#[cfg(feature = "host-pg")]
pub mod agg1_exec_ffi {
    pub use crate::common::{agg_class_of_oid, set_err, vec_int_at};
    pub use crate::consts::SIFT_AGG_MAX_KEYS;
    pub use crate::group::compact as group_compact;
    pub use crate::group::compact_emit as group_compact_emit;
    pub use crate::group::ext as group_ext;
    pub use crate::group::fast as group_fast;
    pub use crate::group::filter_derive as group_filter_derive;
    pub use crate::group::out as group_out;
    pub use crate::group::rec as group_rec;
    pub use crate::group::sets as group_sets;
    pub use crate::group::summary as group_summary;
    pub use crate::par::dsm as par_dsm;
    pub use crate::par::group_p2 as par_group_p2;
    pub use crate::shared::exec::CSiftAggBudget;
    pub use crate::spill::set as spill_set;
    pub use crate::sweep::state as sweep;
    pub use crate::unnest::join as unnest_join_ffi;
    pub use crate::unnest::path as unnest_path_ffi;
    pub use crate::win::datebin as win_datebin;
}

#[cfg(feature = "host-pg")]
pub mod agg_core_b_ffi {
    pub use crate::pipe::exec as pipe_exec;
    pub use crate::pipe::pg_exec;
    pub use crate::pipe::sql as sql_exec;
    pub use crate::pipe::stream_plan;
    pub use crate::scan::col as col_scan;
    pub use crate::scan::exec as scan_exec;
    pub use crate::scan::prune as prune_exec;
    pub use crate::topn::tourn as pg_tourn;
    pub use crate::vexpr::dkey as shells_vexpr;
    pub use crate::vexpr::host as shells;
    pub use crate::vexpr::host_ext as shells_ext;
}

#[cfg(feature = "host-pg")]
pub mod agg_pwt_ffi {
    pub use crate::abi::externs as sift_externs;
    pub use crate::abi::inline as inline_helpers;
    pub use crate::abi::par as abi_par;
    pub use crate::abi::pg_leaves;
    pub use crate::abi::pg_sys;
    pub use crate::abi::win_topn as abi_wt;
    pub use crate::par::exec as par_exec;
    pub use crate::par::fold_merge as par_fold_merge;
    pub use crate::par::node as par_node;
    pub use crate::par::node_exec as par_node_exec;
    pub use crate::par::path as par_path;
    pub use crate::par::path_add as par_path_add;
    pub use crate::par::pin as par_pin;
    pub use crate::par::pin_run as par_pin_run;
    pub use crate::par::radix as par_radix;
    pub use crate::par::scope as par_scope;
    pub use crate::par::threads_run as par_threads_run;
    pub use crate::topn::plan as topn_plan;
}

#[cfg(feature = "host-pg")]
pub mod r3_aex_ffi {
    pub use crate::abi::bridges as c_bridges;
    pub use crate::abi::entry as c_api;
    pub use crate::abi::handles;
    pub use crate::abi::host_shims;
    pub use crate::abi::spec as agg_abi;
    pub use crate::common::{
        aggk, make_strview, sift_cache_delete_context, sift_dir_free, sift_host_mcxt_register_cb,
        sift_r3_mcxt_delete, sift_r3_mcxt_reset, sift_r3_mcxt_switch,
    };
    pub use crate::first::exec as first_exec;
    pub use crate::gpu::query_api as gpu_query_api;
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
    pub use crate::par::pin_workers as par_pin_ffi;
    pub use crate::pipe::gate as pipe_gate;
    pub use crate::pipe::payload as pipe_payload;
    pub use crate::scan::open as open_scan_ffi;
    pub use crate::scan::star_index as star_lazy_index_ffi;
    pub use crate::scan::stats as explain_stats;
    pub use crate::scan::vet;
    pub use crate::spill::group_abi as group_spill_abi;
    pub use crate::spill::group_ops as group_spill_ops;
    pub use crate::spill::rows as group_rows;
    pub use crate::spill::rows_replay as group_rows_replay;
    pub use crate::topn::rows as topn_rows;
    pub use crate::topn::topk_run as topn_topk_run;
    pub use crate::two::direct as two_direct;
    pub use crate::two::fold as two_fold;
    pub use crate::two::hash as two_hash;
    pub use crate::two::plan_bridges as two_plan_ffi;
    pub use crate::unnest::cells as unnest_cells;
    pub use crate::unnest::emit as unnest_emit;
    pub use crate::unnest::leaf as unnest_leaf_ffi;
    pub use crate::unnest::plan as unnest_plan_ffi;
    pub use crate::unnest::tail as agg_tail_ffi;
    pub use crate::unnest::test as unnest_test;
    pub use crate::win::partsort as win_partsort;
    pub use crate::win::plan_exports as win_plan_ffi;
}
