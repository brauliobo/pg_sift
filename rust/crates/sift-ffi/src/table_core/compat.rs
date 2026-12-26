//! Transitional module aliases preserving legacy `am_table_ffi` and `flip4_table_f2`
//! paths for active sibling branches and integration tests.

#![allow(unused_imports)]

pub mod am_table {
    pub use crate::table_core::col::{
        api as col_api, dict as f1_dict, dict_order as f1_dict_order, dict_parse as f1_dict_parse,
        dict_ser as f1_dict_ser, gorder as f1_gorder, gorder_chunks as f1_gorder_chunks,
        gorder_dec as f1_gorder_dec, gorder_meta as f1_gorder_meta, gorder_read as f1_gorder_read,
        gorder_seek as f1_gorder_seek, gquant as f1_gquant, ktab as f1_ktab, live as f1_live,
        point as f1_point, runs as f1_runs, setsum as f1_setsum, setsum_query as f1_setsum_query,
    };
    pub(crate) use crate::table_core::common::load_atomic_fn_ptr;
    pub use crate::table_core::host_helpers;
    #[cfg(feature = "host-pg")]
    pub use crate::table_core::row::{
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
    pub use crate::table_core::am::{
        col_opts as col_am_opts, utility as tbl_utility, vac_helpers, vm_clear_orphan, vm_recycle,
        wal as tbl_wal,
    };
    pub use crate::table_core::cd::{
        bridge as cd_bridge, dir_cov as cd_dir_cov, disk as cd_disk_ffi, epq as cd_epq,
        exec as cd_exec_ffi, fold_engine as cd_fold_engine_ffi, fold_idx as cd_fold_idx,
        fold_store as cd_fold_store, foreign as cd_foreign, maint as cd_maint_ffi,
        trail as cd_trail_ffi, watch as cd_watch,
    };
    pub use crate::table_core::common::{
        CMultiXactMember, CSiftHoldOutside, CSiftMxMembers, CSiftRowLockPeek, CSiftTouched,
        CSiftXidAsk, SIFT_ASK_MAX, SIFT_ASK_ROUNDS, host_call, host_err, loc_eq,
    };
    pub(crate) use crate::table_core::common::{
        finish_page_check, init_page_recs, sift_col_delta_check_link, sift_col_delta_page_check,
    };
    pub use crate::table_core::lock::{
        api as lock_api, mxid as lock_mxid, spec as lock_spec, spill as lock_spill,
        touched as lock_touched,
    };
}
