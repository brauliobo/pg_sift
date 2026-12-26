use sift_pg_f2_storage::host::AmHost;
pub(super) const AM_HOST: AmHost = AmHost {
    sift_col_rel_private: crate::col::am::tramps_b::sift_col_rel_private,
    sift_col_plan_memo: crate::col::am::tramps_c::sift_col_plan_memo,
};
