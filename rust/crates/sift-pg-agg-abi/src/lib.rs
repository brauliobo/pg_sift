//! `sift-pg-agg-abi`: `#[repr(C)]` data shared by the `sift-pg-agg-*` crates and `sift-ffi`.

pub use sift_pg_base::{abi, c_host, ffi_catch_or, ffi_guard, guard, pg, try_status};

#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::agg as acc;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::group::fast as acc_group_fast;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::par::derive as acc_par_derive;
#[cfg(feature = "host-pg")]
pub mod acc_par_wordsink;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::misc as core_misc;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::spec as agg;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::filter::eval as core_filter_eval;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::filter::inset as core_inset;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::filter::periodic as core_periodic;
pub use sift_pg_agg_exec::filter::sip as core_sip;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::filter::sip_pg as core_sip_pg;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::first::exec as exec_first_exec;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::group::cmp as core_group_cmp;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::group::cube_approx as core_cube_approx;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::group::topk as exec_group_topk;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::par::tseries as core_par_tseries;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::sweep::state as acc_sweep;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::unnest::leaf as exec_unnest_leaf;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::unnest::plan as exec_unnest_plan;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::unnest::test as exec_unnest_test;
pub use sift_pg_agg_exec::vexpr::expr_str as core_expr_str;
pub use sift_pg_agg_exec::vexpr::kern as core_vexpr_kern;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::vexpr::types as core_vexpr;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::win::carry as acc_win_carry;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::win::stream_abi as exec_window;
pub use sift_pg_agg_exec::win::tseries as core_tseries_win;
#[cfg(feature = "host-pg")]
pub mod externs;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::f1_abi_src;
#[cfg(feature = "host-pg")]
pub mod f1_abi_ws;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::f2_preagg_core as f2_agg_preagg_core;
pub use sift_pg_col::host::types as f1_core_wide;
#[cfg(feature = "host-pg")]
pub mod f2_agg_scan_batch_bridge;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::group::abi as f2_scope_exec_run;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::group::abi as group;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::f2_two_core as f2_agg_two_core;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types as f2_agg_source_pred;
#[cfg(feature = "host-pg")]
pub mod input;
#[cfg(feature = "host-pg")]
pub mod pg_host;
pub use sift_pg_agg_exec::shared::plan_consts;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::plan_expr_coalesce;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::plan_fuse_scope;
#[cfg(feature = "host-pg")]
pub mod plan_hybrid_sel;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::par as pwt_abi_par;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::pg_leaves as pwt_pg_leaves;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::state as stream_state;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::abi::win_topn as pwt_abi_wt;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::pipe::stream_exec;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::plan_abi_star as plan_star;
#[cfg(feature = "host-pg")]
pub use sift_pg_col::host::types as sys_crt_cachebudget;
#[cfg(feature = "host-pg")]
pub use sift_pg_core::sys::common as sys_common;
#[cfg(feature = "host-pg")]
pub mod sys_crt_dispatch;
#[cfg(feature = "host-pg")]
pub mod sys_crt_entry_pg_ops;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::sys_crt_expr_eval;
#[cfg(feature = "host-pg")]
pub mod sys_crt_host_hybrid_driver;
#[cfg(feature = "host-pg")]
pub mod sys_root_cache_lru;
#[cfg(feature = "host-pg")]
pub mod sys_root_cache_slot;
#[cfg(feature = "host-pg")]
pub mod sys_root_nan_fold;
#[cfg(feature = "host-pg")]
pub mod sys_shm_agg_join;
#[cfg(feature = "host-pg")]
pub mod sys_shm_maint;
#[cfg(feature = "host-pg")]
pub mod sys_shm_quar_qset;
pub use sift_pg_agg_exec::abi::vec as vector;
pub use sift_pg_col::host::types as table_col_api;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types as sys_shm_shm_dhash;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggScanArm {
    pub spec: *const sift_pg_agg_exec::abi::spec::CSiftAggSpec,
    pub group: *mut core::ffi::c_void,
    pub stats: *mut sift_pg_agg_exec::abi::spec::CSiftAggScanStats,
    pub gate: *const core::ffi::c_void,
    pub star: *mut core::ffi::c_void,
}

#[cfg(feature = "host-pg")]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    use sift_pg_agg_exec::{
        distinct::dict_seen, group::dist, shared::exec_vexpr_expr_str, win::partsort,
    };
    use sift_pg_col::host::types;

    macro_rules! check_view {
        ($view:ty, $layout:ty, [$($field:ident),+]) => {
            assert!(size_of::<$view>() == size_of::<$layout>());
            assert!(align_of::<$view>() == align_of::<$layout>());
            $(assert!(offset_of!($view, $field) == offset_of!($layout, $field));)+
        };
    }

    check_view!(
        acc::ScopeKey,
        exec_vexpr_expr_str::CSiftAggCol,
        [
            attno, typid, scale, jleaf, jmember, jtype, jsonb_cast, jint, src, dim, slot, derive,
            collid
        ]
    );
    check_view!(
        acc::CSiftAggCall,
        agg::CSiftAggCall,
        [arg, arg2, xcol, fclause, sep]
    );
    check_view!(
        acc::CSiftAggSpec,
        agg::CSiftAggSpec,
        [key, agg, set_mask, derive, topk]
    );
    check_view!(
        acc_par_derive::ParColView,
        sift_pg_table::types::CColView,
        [i, f, s, slen, isnull, tag, dcode, dict]
    );
    check_view!(
        core_sip_pg::SipBatch,
        partsort::CSiftAggBatch,
        [n, col, mask, tag]
    );
    check_view!(
        core_sip_pg::CSiftAggSource,
        partsort::CSiftAggSource,
        [next, skip, fetch, close]
    );
    check_view!(
        sift_pg_agg_exec::gpu::dict::PaddedDictView,
        sift_pg_col::f2::gpu_plan::CSiftGpuDictView,
        [n, off, bytes]
    );
    check_view!(dist::GroupDictSrc, dict_seen::CSiftDictSrc, [n, off, bytes]);
    assert!(offset_of!(dist::GroupDictSrc, r#gen) == offset_of!(dict_seen::CSiftDictSrc, gen_id));
    check_view!(
        types::SiftVec,
        types::agg::CSiftVec,
        [
            data, valid, sel, len, all_valid, dense, scale, dict, nan, typid, typlen, typbyval
        ]
    );
    assert!(offset_of!(types::SiftVec, vtype) == offset_of!(types::agg::CSiftVec, r#type));
};
