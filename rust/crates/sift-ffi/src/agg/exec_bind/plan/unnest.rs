use sift_pg_agg_exec::host::PlanUnnestHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_UNNEST: PlanUnnestHooks = PlanUnnestHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_two_dead_left_dim: crate::agg::plan::unnest::cells::two_dead::sift_agg_two_dead_left_dim,
    #[cfg(feature = "host-pg")]
    sift_unnest_any: crate::agg::plan::unnest::cursor::sift_unnest_any,
    #[cfg(feature = "host-pg")]
    sift_unnest_done: crate::agg::plan::unnest::cursor::sift_unnest_done,
    #[cfg(feature = "host-pg")]
    sift_unnest_expand: crate::agg::plan::unnest::cursor::sift_unnest_expand,
    #[cfg(feature = "host-pg")]
    sift_un_pairs_new: crate::agg::plan::unnest::pairs::sift_un_pairs_new,
    #[cfg(feature = "host-pg")]
    un_pairs_eidx: |a0| unsafe { crate::agg::plan::unnest::pairs::un_pairs_eidx(PgRef::from_raw(a0.cast())) },
    #[cfg(feature = "host-pg")]
    un_pairs_emit: |a0, a1, a2, a3| unsafe {
        crate::agg::plan::unnest::pairs::un_pairs_emit(PgRef::from_raw(a0.cast()), a1, a2, a3)
    },
    #[cfg(feature = "host-pg")]
    un_pairs_pidx: |a0| unsafe { crate::agg::plan::unnest::pairs::un_pairs_pidx(PgRef::from_raw(a0.cast())) },
    #[cfg(feature = "host-pg")]
    sift_rs_un_bs_set_all: crate::agg::plan::unnest::pairs_api::sift_rs_un_bs_set_all,
    #[cfg(feature = "host-pg")]
    sift_rs_un_emit_row_numbers: |a0, a1, a2, a3, a4| unsafe {
        crate::agg::plan::unnest::pairs_api::sift_rs_un_emit_row_numbers(a0, PgRef::from_raw(a1.cast()), a2, a3, a4)
    },
    #[cfg(feature = "host-pg")]
    sift_rs_un_gather_dict_strview: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::agg::plan::unnest::pairs_api::sift_rs_un_gather_dict_strview(
            a0,
            a1,
            PgRef::from_raw(a2.cast()),
            a3,
            a4,
            a5,
        )
    },
};
