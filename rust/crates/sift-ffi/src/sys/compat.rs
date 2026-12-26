//! Transitional module aliases preserving legacy Wave-1 module paths
//! (`core_runtime`, `r3_core_ffi`, `r3_csys_ffi`, `maint_pg_ffi`, `tbc_rest_ffi`).

/// Transitional alias module preserving `crate::core_runtime::*` paths.
#[allow(unused_imports)]
pub mod core_runtime {
    pub use crate::sys::runtime::arena as arena_ffi;
    pub use crate::sys::runtime::codec_bridge as codec_bridge_ffi;
    pub use crate::sys::runtime::codec_bridge_worker as codec_bridge_worker_ffi;
    pub use crate::sys::runtime::cpu_api;
    pub use crate::sys::runtime::maint_pick;
    pub use crate::sys::runtime::maint_pick_aux;
    pub use crate::sys::runtime::maint_policy;
    pub use crate::sys::runtime::maint_reap;
    pub use crate::sys::runtime::maint_sched;
    pub use crate::sys::runtime::pacer;
    pub use crate::sys::runtime::qset;
    pub use crate::sys::runtime::quarantine;
    pub use crate::sys::runtime::shm_budget;
    pub use crate::sys::runtime::shm_morsel;
    pub use crate::sys::runtime::shm_par;
    pub use crate::sys::runtime::spool as spool_ffi;
    pub use crate::sys::runtime::stream as stream_ffi;
}

/// Transitional alias module preserving `crate::r3_core_ffi::*` paths.
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub mod r3_core_ffi {
    pub use crate::sys::crt::col_names_orch as col_names_orch_ffi;
    pub use crate::sys::crt::entry_pg_ops as core_entry_pg_ops;
    pub use crate::sys::crt::entry_pg_ops_ext as core_entry_pg_ops_ext;
    pub use crate::sys::crt::expr_eval as expr_eval_ffi;
    pub use crate::sys::crt::expr_num as expr_num_ffi;
    pub use crate::sys::crt::expr_plan as expr_plan_ffi;
    pub use crate::sys::crt::gen_sort as gen_sort_ffi;
    pub use crate::sys::crt::host as crt;
    pub use crate::sys::crt::memtrack_telemetry as memtrack_telemetry_ffi;
    pub use crate::sys::crt::morsel_test as morsel_test_ffi;
    pub use crate::sys::crt::osa_order as osa_order_ffi;
    pub use crate::sys::crt::qual_contains as qual_contains_ffi;
    pub use crate::sys::crt::qual_pipeline as qual_pipeline_ffi;
    pub use crate::sys::crt::src_fold as src_fold_ffi;
    pub use crate::sys::crt::test_harnesses as test_harnesses_ffi;
    #[cfg(feature = "testing")]
    pub use crate::sys::crt::test_pg as core_test;
    pub use crate::sys::crt::vexpr_ext as vexpr_ext_ffi;
    pub use crate::sys::crt::vis_dsm_ops as core_vis_dsm_ops;
    pub use crate::sys::crt::*;
}

/// Transitional alias module preserving `crate::r3_csys_ffi::*` paths.
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub mod r3_csys_ffi {
    pub use crate::sys::csys::*;
}

/// Transitional alias module preserving `crate::maint_pg_ffi::*` paths.
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub mod maint_pg_ffi {
    pub use crate::sys::maint::*;
}

/// Transitional alias module preserving `crate::tbc_rest_ffi::*` paths.
#[allow(unused_imports)]
pub mod tbc_rest_ffi {
    #[cfg(feature = "host-pg")]
    pub use crate::sys::shm::agg_join as agg_join_ffi;
    pub use crate::sys::shm::*;
}

/// Transitional alias module preserving `crate::flip7_core_root::*` paths.
#[allow(unused_imports)]
pub mod flip7_core_root {
    pub use crate::sys::root::{
        SIFT_BLK_PAGES, SIFT_BLK_SHIFT, SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES,
        SIFT_SB_SHIFT, extent, filter, format_ux, range, span, tidbridge, tidbridge_probe,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::sys::root::{
        cache::{limit as cachelimit, lru as cache_lru, slot as cache_slot},
        col::{
            abi as col_abi, cluster as col_cluster, dictcache as col_dictcache,
            dictcache_api as col_dictcache_api, jsonb as col_jsonb, names as col_names,
            names_text as col_names_text, shape as col_shape, source_fold as col_source_fold,
            suggest as col_suggest, types as col_types,
        },
        nan_fold, vis_snapkey, zoneoff,
    };
    pub(crate) use crate::sys::root::{host_alloc_in, host_free_ptr, host_grow_copy};
}
