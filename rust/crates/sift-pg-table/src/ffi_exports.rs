pub use crate as table_core;

pub mod am_table {
    pub use crate::col::api as col_api;
    pub use crate::col::dict as f1_dict;
    pub use crate::col::dict_order as f1_dict_order;
    pub use crate::col::gorder::meta as f1_gorder_meta;
    pub use crate::col::gquant as f1_gquant;
    pub use crate::col::live as f1_live;
    pub use crate::col::point as f1_point;
    pub use crate::col::runs as f1_runs;
    pub use crate::col::setsum as f1_setsum;
    pub use crate::col::setsum_query as f1_setsum_query;
    #[cfg(feature = "host-pg")]
    pub use crate::row::{cost_opts as table_cost_opts, state as table_row_state};
}

#[cfg(feature = "host-pg")]
pub mod f2 {
    pub use crate::am::col_opts as col_am_opts;
    pub use crate::am::utility as tbl_utility;
    pub use crate::am::vac;
    pub use crate::am::vm_clear_orphan;
    pub use crate::am::vm_recycle;
    pub use crate::am::wal as tbl_wal;
    pub use crate::cd::{
        dir_cov as cd_dir_cov, epq as cd_epq, fold_idx as cd_fold_idx, foreign as cd_foreign,
        watch as cd_watch,
    };
    pub use crate::common::{CSiftHoldOutside, CSiftMxMembers, CSiftTouched, CSiftXidAsk};
    pub use crate::lock::{
        mxid as lock_mxid, spec as lock_spec, spill as lock_spill, touched as lock_touched,
    };
}
