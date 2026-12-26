//! Public module paths exported by the static library.

pub mod core_runtime {
    pub use crate::runtime::arena as arena_ffi;
    pub use crate::runtime::codec_bridge as codec_bridge_ffi;
    pub use crate::runtime::cpu_api;
    pub use crate::runtime::maint_pick;
    pub use crate::runtime::maint_pick_aux;
    pub use crate::runtime::maint_policy;
    pub use crate::runtime::maint_reap;
    pub use crate::runtime::maint_sched;
    pub use crate::runtime::pacer;
    pub use crate::runtime::qset;
    pub use crate::runtime::quarantine;
    pub use crate::runtime::shm_budget;
    pub use crate::runtime::shm_morsel;
    pub use crate::runtime::shm_par;
    pub use crate::runtime::spool as spool_ffi;
}

#[cfg(feature = "host-pg")]
pub mod r3_core_ffi {
    pub use crate::crt::catalog_callbacks as core_entry_pg_ops_ext;
    pub use crate::crt::col_names_orch as col_names_orch_ffi;
    pub use crate::crt::entry_pg_ops as core_entry_pg_ops;
    pub use crate::crt::expr_eval as expr_eval_ffi;
    pub use crate::crt::expr_num as expr_num_ffi;
    pub use crate::crt::expr_plan as expr_plan_ffi;
    pub use crate::crt::gen_sort as gen_sort_ffi;
    pub use crate::crt::host as crt;
    pub use crate::crt::osa_order as osa_order_ffi;
    pub use crate::crt::qual_contains as qual_contains_ffi;
    pub use crate::crt::qual_pipeline as qual_pipeline_ffi;
    pub use crate::crt::src_fold as src_fold_ffi;
    #[cfg(feature = "testing")]
    pub use crate::crt::test_pg as core_test;
    pub use crate::crt::vector_strings as vexpr_ext_ffi;
    pub use crate::crt::vis_dsm_ops as core_vis_dsm_ops;
    pub use crate::crt::*;
}

#[cfg(feature = "host-pg")]
pub mod r3_csys_ffi {
    pub use crate::csys::*;
}

#[cfg(feature = "host-pg")]
pub mod maint_pg_ffi {
    pub use crate::maint::*;
}

pub mod tbc_rest_ffi {
    #[cfg(feature = "host-pg")]
    pub use crate::shm::{agg_join as agg_join_ffi, *};
}

pub mod flip7_core_root {
    pub use crate::root::{
        SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, extent, filter, format_ux, range, span, tidbridge,
        tidbridge_probe,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::root::{
        cache::{limit as cachelimit, lru as cache_lru, slot as cache_slot},
        col::{
            abi as col_abi, cluster as col_cluster, dictcache_api as col_dictcache_api,
            jsonb as col_jsonb, shape as col_shape, source_fold as col_source_fold,
            suggest as col_suggest, types as col_types,
        },
        nan_fold, vis_snapkey, zoneoff,
    };
}
