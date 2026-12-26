pub use crate as table_core;
#[cfg(feature = "host-pg")]
pub use crate::pg_leaf as r3_tbl2;

pub mod am_table {
    pub use crate::col::{
        api as col_api, dict as f1_dict, dict_order as f1_dict_order,
        gorder_meta as f1_gorder_meta, gquant as f1_gquant, live as f1_live, point as f1_point,
        runs as f1_runs, setsum as f1_setsum, setsum_query as f1_setsum_query,
    };
    #[cfg(feature = "host-pg")]
    pub use crate::row::{cost_opts as table_cost_opts, state as table_row_state};
}

#[cfg(feature = "host-pg")]
pub mod f2 {
    pub use crate::am::{
        col_opts as col_am_opts, utility as tbl_utility, vac_helpers, vm_clear_orphan, vm_recycle,
        wal as tbl_wal,
    };
    pub use crate::cd::{
        dir_cov as cd_dir_cov, epq as cd_epq, fold_idx as cd_fold_idx, foreign as cd_foreign,
        watch as cd_watch,
    };
    pub use crate::common::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
    pub use crate::lock::{
        mxid as lock_mxid, spec as lock_spec, spill as lock_spill, touched as lock_touched,
    };
}
