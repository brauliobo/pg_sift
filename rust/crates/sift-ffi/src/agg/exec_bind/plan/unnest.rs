#[cfg(feature = "host-pg")]
use crate::agg::plan::unnest::cursor;
use sift_pg_agg_exec::host::PlanUnnestHooks;
pub const PLAN_UNNEST: PlanUnnestHooks = PlanUnnestHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_two_dead_left_dim: crate::agg::plan::unnest::cells::two_dead::sift_agg_two_dead_left_dim,
    #[cfg(feature = "host-pg")]
    sift_unnest_any: cursor::sift_unnest_any,
    #[cfg(feature = "host-pg")]
    sift_unnest_done: cursor::sift_unnest_done,
    #[cfg(feature = "host-pg")]
    sift_unnest_expand: cursor::sift_unnest_expand,
    #[cfg(feature = "host-pg")]
    sift_un_pairs_new: crate::agg::plan::unnest::pairs::sift_un_pairs_new,
    #[cfg(feature = "host-pg")]
    un_pairs_emit: |pairs, fact, elems, parents, elements| unsafe {
        crate::agg::plan::unnest::pairs::un_pairs_emit(
            &mut *core::ptr::from_mut(pairs).cast(),
            fact,
            elems,
            parents,
            elements,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_un_bs_set_all: crate::agg::plan::unnest::pairs_api::sift_rs_un_bs_set_all,
    #[cfg(feature = "host-pg")]
    sift_rs_un_emit_row_numbers: crate::agg::plan::unnest::pairs_api::sift_rs_un_emit_row_numbers,
    #[cfg(feature = "host-pg")]
    sift_rs_un_gather_dict_strview: crate::agg::plan::unnest::pairs_api::sift_rs_un_gather_dict_strview,
    #[cfg(feature = "host-pg")]
    agg_lookup_skip_unsafe: crate::agg::plan::fuse::exec_safety::agg_lookup_skip_unsafe,
};
