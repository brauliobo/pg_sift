#[cfg(feature = "host-pg")]
use crate::agg::plan::{
    common::{c_slice, c_slice_mut},
    unnest::cursor,
};
use sift_pg_agg_exec::host::PlanUnnestHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::borrow::PgRef;
pub const PLAN_UNNEST: PlanUnnestHooks = PlanUnnestHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_two_dead_left_dim: crate::agg::plan::unnest::cells::two_dead::sift_agg_two_dead_left_dim,
    #[cfg(feature = "host-pg")]
    sift_unnest_any: |lay, hits, parents, valid, truth, known| unsafe {
        let lay = &*lay;
        let words = lay.n_parents.div_ceil(64) as usize;
        cursor::sift_unnest_any(
            lay,
            (!hits.is_null()).then(|| c_slice(hits, lay.n_elems.div_ceil(64) as usize)),
            (!parents.is_null()).then(|| c_slice(parents, words)),
            (!valid.is_null()).then(|| c_slice(valid, words)),
            c_slice_mut(truth, words),
            c_slice_mut(known, words),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_unnest_done: |input, cur| unsafe { cursor::sift_unnest_done(&*input, &*cur) },
    #[cfg(feature = "host-pg")]
    sift_unnest_expand: |input, cur, parents, elems, cap, fb| unsafe {
        let words = (*(*input).lay).n_parents.div_ceil(64) as usize;
        cursor::sift_unnest_expand(
            &*input,
            &mut *cur,
            c_slice_mut(parents, cap as usize),
            c_slice_mut(elems, cap as usize),
            (!fb.is_null()).then(|| c_slice_mut(fb, words)),
        )
    },
    #[cfg(feature = "host-pg")]
    sift_un_pairs_new: crate::agg::plan::unnest::pairs::sift_un_pairs_new,
    #[cfg(feature = "host-pg")]
    un_pairs_emit: |pairs, fact, elems, parents, elements| unsafe {
        crate::agg::plan::unnest::pairs::un_pairs_emit(&mut *pairs.cast(), fact, elems, parents, elements)
    },
    #[cfg(feature = "host-pg")]
    sift_rs_un_bs_set_all: |b, m| unsafe { crate::agg::plan::unnest::pairs_api::sift_rs_un_bs_set_all(&mut *b, m) },
    #[cfg(feature = "host-pg")]
    sift_rs_un_emit_row_numbers: |a0, a1, a2, a3, a4| unsafe {
        crate::agg::plan::unnest::pairs_api::sift_rs_un_emit_row_numbers(
            c_slice(a0, a4 as usize),
            PgRef::from_raw(a1.cast()),
            c_slice_mut(a2, sift_abi::agg::SIFT_VEC_WORDS),
            &mut *a3,
        )
    },
    #[cfg(feature = "host-pg")]
    sift_rs_un_gather_dict_strview: |a0, a1, a2, a3, a4, a5| unsafe {
        crate::agg::plan::unnest::pairs_api::sift_rs_un_gather_dict_strview(
            &mut *a0,
            c_slice_mut(a1, sift_abi::agg::SIFT_VEC_WORDS),
            PgRef::from_raw(a2.cast()),
            &*a3,
            c_slice(a4, a5 as usize),
        )
    },
};
