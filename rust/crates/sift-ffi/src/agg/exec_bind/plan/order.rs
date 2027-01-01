#[cfg(feature = "host-pg")]
use crate::agg::plan::order::bsort::{bsort_begin_raw_impl, bsort_mut};
use sift_pg_agg_exec::host::PlanOrderHooks;
#[cfg(feature = "host-pg")]
use sift_pg_base::{
    guard::run_ffi,
    pg::{McxtOps, McxtRef, borrow::PgRef, frame::global as pg_global},
};
pub const PLAN_ORDER: PlanOrderHooks = {
    #[cfg(not(feature = "host-pg"))]
    {
        PlanOrderHooks {}
    }
    #[cfg(feature = "host-pg")]
    unsafe {
        PlanOrderHooks {
            sift_bsort_bytes_cmp: crate::agg::plan::order::bsort::sift_bsort_bytes_cmp,
            sift_bsort_end: crate::agg::plan::order::bsort::sift_bsort_end,
            sift_bsort_set_bound: |s, bound| {
                pg_global::result(|| {
                    bsort_mut(PgRef::from_raw(s.cast()))?.set_bound(bound);
                    Ok(())
                })
            },
            sift_bsort_spilled_bytes: crate::agg::plan::order::bsort::sift_bsort_spilled_bytes,
            sift_rs_bsort_begin_raw: |parent, budget, bound, random_access, parallel_safe, cmp, cmp_arg, out, err| {
                sift_pg_base::guard::status_out(
                    bsort_begin_raw_impl(
                        McxtRef::from_raw(parent.cast()),
                        budget,
                        bound,
                        random_access,
                        parallel_safe,
                        cmp,
                        PgRef::from_raw(cmp_arg.cast()),
                    )
                    .map(|s| s.handle().as_ptr().cast()),
                    out,
                    err,
                )
            },
            sift_rs_bsort_finish: |s, err| run_ffi(err, || bsort_mut(PgRef::from_raw(s.cast()))?.finish()),
            sift_rs_bsort_put_bytes: |s, data, len, err| {
                run_ffi(err, || {
                    bsort_mut(PgRef::from_raw(s.cast()))?
                        .put_bytes(crate::agg::plan::common::c_slice(data, len as usize))
                })
            },
            sift_rs_bsort_put_raw: |s, key, data, len, err| {
                run_ffi(err, || {
                    bsort_mut(PgRef::from_raw(s.cast()))?
                        .put_raw(key, crate::agg::plan::common::c_slice(data, len as usize))
                })
            },
            sift_bsort_begin_raw: crate::agg::plan::order::bsort_cursor::sift_bsort_begin_raw,
            sift_bsort_begin_tuple: crate::agg::plan::order::bsort_cursor::sift_bsort_begin_tuple,
            sift_bsort_finish: crate::agg::plan::order::bsort_cursor::sift_bsort_finish,
            sift_bsort_get_slot: crate::agg::plan::order::bsort_cursor::sift_bsort_get_slot,
            sift_bsort_next_raw: crate::agg::plan::order::bsort_cursor::sift_bsort_next_raw,
            sift_bsort_put_raw: crate::agg::plan::order::bsort_cursor::sift_bsort_put_raw,
            sift_bsort_put_slot: crate::agg::plan::order::bsort_cursor::sift_bsort_put_slot,
            sift_bsort_rescan: crate::agg::plan::order::bsort_cursor::sift_bsort_rescan,
            sift_bsort_skip: crate::agg::plan::order::bsort_cursor::sift_bsort_skip,
            sift_rs_bsort_next_raw: |s, out, len, has, err| {
                run_ffi(err, || {
                    let row = bsort_mut(PgRef::from_raw(s.cast()))?.next_raw()?;
                    *has = row.is_some();
                    if let Some(r) = row {
                        *out = r.as_ptr();
                        *len = r.len() as u32;
                    }
                    Ok(())
                })
            },
            sift_rs_tourn_create: crate::agg::plan::order::tournament_abi::sift_rs_tourn_create,
            sift_rs_tourn_drop: crate::agg::plan::order::tournament_abi::sift_rs_tourn_drop,
            sift_rs_tourn_expand_end: crate::agg::plan::order::tournament_abi::sift_rs_tourn_expand_end,
            sift_rs_tourn_finish: crate::agg::plan::order::tournament_abi::sift_rs_tourn_finish,
            #[cfg(all(feature = "host-pg", feature = "testing"))]
            sift_rs_tourn_merge: crate::agg::plan::order::tournament_abi::sift_rs_tourn_merge,
            sift_rs_tourn_next: crate::agg::plan::order::tournament_abi::sift_rs_tourn_next,
            sift_rs_tourn_offer: crate::agg::plan::order::tournament_abi::sift_rs_tourn_offer,
            sift_rs_tourn_page_frontier: crate::agg::plan::order::tournament_abi::sift_rs_tourn_page_frontier,
            sift_rs_tourn_pop_step: crate::agg::plan::order::tournament_abi::sift_rs_tourn_pop_step,
            sift_rs_tourn_progress: crate::agg::plan::order::tournament_abi::sift_rs_tourn_progress,
            sift_rs_tourn_push: crate::agg::plan::order::tournament_abi::sift_rs_tourn_push,
            sift_rs_tourn_rewind: crate::agg::plan::order::tournament_abi::sift_rs_tourn_rewind,
            sift_rs_tourn_theta: crate::agg::plan::order::tournament_abi::sift_rs_tourn_theta,
            sift_tourn_fits: crate::agg::plan::order::tournament_abi::sift_tourn_fits,
        }
    }
};
