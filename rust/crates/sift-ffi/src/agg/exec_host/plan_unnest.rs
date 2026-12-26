//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanUnnestHooks;

pub const PLAN_UNNEST: PlanUnnestHooks = PlanUnnestHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_two_dead_left_dim:
        crate::agg::plan::unnest::cells::two_dead::sift_agg_two_dead_left_dim,
    #[cfg(feature = "host-pg")]
    sift_unnest_any: crate::agg::plan::unnest::cursor::sift_unnest_any,
    #[cfg(feature = "host-pg")]
    sift_unnest_done: crate::agg::plan::unnest::cursor::sift_unnest_done,
    #[cfg(feature = "host-pg")]
    sift_unnest_expand: crate::agg::plan::unnest::cursor::sift_unnest_expand,
    #[cfg(feature = "host-pg")]
    sift_un_pairs_new: crate::agg::plan::unnest::pairs::sift_un_pairs_new,
    #[cfg(feature = "host-pg")]
    un_pairs_eidx: crate::agg::plan::unnest::pairs::un_pairs_eidx,
    #[cfg(feature = "host-pg")]
    un_pairs_emit: crate::agg::plan::unnest::pairs::un_pairs_emit,
    #[cfg(feature = "host-pg")]
    un_pairs_pidx: crate::agg::plan::unnest::pairs::un_pairs_pidx,
    #[cfg(feature = "host-pg")]
    sift_rs_un_bs_set_all: crate::agg::plan::unnest::pairs_api::sift_rs_un_bs_set_all,
    #[cfg(feature = "host-pg")]
    sift_rs_un_emit_row_numbers: crate::agg::plan::unnest::pairs_api::sift_rs_un_emit_row_numbers,
    #[cfg(feature = "host-pg")]
    sift_rs_un_gather_dict_strview:
        crate::agg::plan::unnest::pairs_api::sift_rs_un_gather_dict_strview,
};
