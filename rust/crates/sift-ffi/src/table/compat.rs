//! Transitional module aliases preserving legacy `am_table_ffi`, `flip4_table_f2`,
//! `table_core`, and `r3_tbl2_ffi` paths for active sibling branches and integration tests.

#![allow(unused_imports)]

pub mod am_table {
    pub use crate::table::col::{
        api as col_api, dict as f1_dict, dict_order as f1_dict_order, dict_parse as f1_dict_parse,
        dict_ser as f1_dict_ser, gorder as f1_gorder, gorder_chunks as f1_gorder_chunks,
        gorder_dec as f1_gorder_dec, gorder_meta as f1_gorder_meta, gorder_read as f1_gorder_read,
        gorder_seek as f1_gorder_seek, gquant as f1_gquant, ktab as f1_ktab, live as f1_live,
        point as f1_point, runs as f1_runs, setsum as f1_setsum, setsum_query as f1_setsum_query,
    };
    pub(crate) use crate::table::common::load_atomic_fn_ptr;
    pub use crate::table::host_helpers;
    #[cfg(feature = "host-pg")]
    pub use crate::table::row::{
        cost_opts as table_cost_opts, pack as table_row_pack, pack_read as table_row_pack_read,
        state as table_row_state,
    };
}

#[cfg(feature = "host-pg")]
pub mod f2 {
    pub use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_rs_col_delta_batch_add;
    pub use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_col_delta_stage_part_bytes;
    pub(crate) use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_rs_col_delta_stage_by_part;
    pub use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_rs_col_delta_stage_release;
    pub use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_gran_map;
    pub use crate::r3_f2_fm_ffi::col_delta_overlay::map::sift_rs_col_delta_part_map_take;
    pub use crate::table::am::{
        col_opts as col_am_opts, utility as tbl_utility, vac_helpers, vm_clear_orphan, vm_recycle,
        wal as tbl_wal,
    };
    pub use crate::table::cd::{
        bridge as cd_bridge, dir_cov as cd_dir_cov, disk as cd_disk_ffi, epq as cd_epq,
        exec as cd_exec_ffi, fold_engine as cd_fold_engine_ffi, fold_idx as cd_fold_idx,
        fold_store as cd_fold_store, foreign as cd_foreign, maint as cd_maint_ffi,
        trail as cd_trail_ffi, watch as cd_watch,
    };
    pub use crate::table::common::{
        CMultiXactMember, CSiftHoldOutside, CSiftMxMembers, CSiftRowLockPeek, CSiftTouched,
        CSiftXidAsk, SIFT_ASK_MAX, SIFT_ASK_ROUNDS, host_call, host_err, loc_eq,
    };
    pub(crate) use crate::table::common::{
        finish_page_check, init_page_recs, sift_col_delta_check_link, sift_col_delta_page_check,
    };
    pub use crate::table::lock::{
        api as lock_api, mxid as lock_mxid, spec as lock_spec, spill as lock_spill,
        touched as lock_touched,
    };
}

pub mod table_core {
    #[cfg(feature = "host-pg")]
    pub use crate::table::am;
    #[cfg(feature = "host-pg")]
    pub use crate::table::cd;
    pub use crate::table::col;
    pub use crate::table::common;
    pub use crate::table::host_helpers;
    #[cfg(feature = "host-pg")]
    pub use crate::table::lock;
    #[cfg(feature = "host-pg")]
    pub use crate::table::row;
}

#[cfg(feature = "host-pg")]
pub mod r3_tbl2 {
    pub use crate::table::am::{
        am_entry as tbl_am, am_leaf as tbl_am_leaf, ops_upgrade as tbl_ops_upgrade,
        opts_leaf as tbl_opts_leaf, opts_orch as tbl_opts_orch, router as table_am_router,
        util_leaf as tbl_util_leaf, utility_ddl as table_utility_ddl, utility_pg as table_utility,
    };
    pub use crate::table::cd::{
        api as cd_api, api_ext as cd_api_ext, api_io as cd_api_io, compact as cd_compact,
        dir_cov_pg as cd_dir_cov, dir_io as cd_dir_io, flush as cd_flush, fold as cd_fold,
        fold_orch as cd_fold_orch, gc_orch as cd_gc_orch, io as cd_io, maint_orch as cd_maint_orch,
        mapcache as cd_mapcache, mapcache_ops as cd_mapcache_ops, orch as cd_orch,
        point as cd_point, scan as cd_scan, xlog as cd_xlog,
    };
    pub use crate::table::col_am::{
        conn as col_am_conn, lock as col_am_lock, options as col_am_options, preds as col_am_preds,
        preds_core as col_am_preds_core, rel as col_am_rel, relopts as col_am_relopts,
        router as col_am_router,
    };
    pub use crate::table::common::*;
    pub use crate::table::f2::{
        api_aux as tbl_f2_api_aux, api_cache as tbl_f2_api_cache,
        api_dml_scan as tbl_f2_api_dml_scan, api_slot_vac as tbl_f2_api_slot_vac, blob as tbl_blob,
        cache_util as tbl_cache_util, chain_cache as tbl_chain_cache, ddl as tbl_ddl,
        defaults_paths as tbl_defaults_paths, dml as tbl_dml, engines as tbl_f2_engines,
        gcache as tbl_gcache, gcache_fb as tbl_gcache_fb, leaf as tbl_leaf,
        leaf_ext as tbl_leaf_ext, leaf_fast as tbl_leaf_fast, mvcc as tbl_mvcc,
        page_sample as tbl_page_sample, scan as tbl_scan, scan_prune as tbl_scan_prune,
        slot_fetch as tbl_slot_fetch, vac_dml_scan as tbl_vac_dml_scan, vacuum as tbl_vacuum,
        vm as tbl_vm,
    };
    pub use crate::table::lock::{
        esc as lock_esc, esc_ops as lock_esc_ops, ovf as lock_ovf, ovf_hash as lock_ovf_hash,
        row as lock_row, tier1 as lock_tier1, tier1_settle as lock_tier1_settle,
        tier1_xact as lock_tier1_xact,
    };
    pub use crate::table::pg_leaf;
    pub use crate::table::row::{leaf as tbl_row_leaf, orch as tbl_row_orch};
}
