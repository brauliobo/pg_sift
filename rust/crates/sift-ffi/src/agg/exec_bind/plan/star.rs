#[cfg(feature = "host-pg")]
use crate::agg::plan::star::{host, host::key_filters, probe, run_exports, run_par};
use sift_pg_agg_exec::host::PlanStarHooks;
pub const PLAN_STAR: PlanStarHooks = {
    #[cfg(not(feature = "host-pg"))]
    {
        PlanStarHooks {}
    }
    #[cfg(feature = "host-pg")]
    unsafe {
        PlanStarHooks {
            sift_agg_star_map: |r, src| host::sift_agg_star_map(&mut *r.as_ptr().cast(), src),
            sift_agg_star_passes: |r| {
                let r = &*r.as_ptr().cast();
                (host::sift_agg_star_passes(r), key_filters::sift_agg_star_shared(r))
            },
            sift_agg_star_metrics: |r| {
                let r = &*r.as_ptr().cast();
                let (mut hits, mut built) = (0, 0);
                let cache = key_filters::sift_agg_star_cache(r, &mut hits, &mut built).then_some((hits, built));
                (key_filters::sift_agg_star_key_filters(r), key_filters::sift_agg_star_leaf_reads(r), cache)
            },
            sift_star_gather_bits: |d, p, rows, out, valid, datum| {
                let gather = if datum { probe::sift_star_gather_datum } else { probe::sift_star_gather_bits };
                gather(d, p, rows, out, valid)
            },
            sift_star_gather_str: probe::sift_star_gather_str,
            sift_agg_star_close: |r| run_exports::sift_agg_star_close(&mut *r.as_ptr().cast()),
            sift_agg_star_found_stats: |r| {
                sift_pg_base::pg::borrow::PgRef::from_raw(
                    core::ptr::from_ref(run_exports::sift_agg_star_found_stats(&*r.as_ptr().cast())).cast(),
                )
            },
            sift_agg_star_immutable: |r| run_exports::sift_agg_star_immutable(&*r.as_ptr().cast()),
            sift_agg_star_next_raw: |r| {
                run_exports::sift_agg_star_next_raw(
                    r.as_ptr().cast::<crate::agg::plan::star::run::CSiftAggStarRun>().as_mut(),
                )
            },
            sift_agg_star_one_pass: |r| run_exports::sift_agg_star_one_pass(r.as_ptr().cast()),
            sift_agg_star_open: |r, pass, scans| run_exports::sift_agg_star_open(r.as_ptr().cast(), pass, scans),
            sift_agg_star_open_deferred: |r, scans, d| {
                run_exports::sift_agg_star_open_deferred(&mut *r.as_ptr().cast(), scans, d)
            },
            sift_agg_star_open_raw: |r| {
                run_exports::sift_agg_star_open_raw(
                    r.as_ptr().cast::<crate::agg::plan::star::run::CSiftAggStarRun>().as_mut(),
                )
            },
            sift_agg_star_reusable: |r| run_exports::sift_agg_star_reusable(&*r.as_ptr().cast()),
            sift_agg_star_flat_bytes: |r| run_par::sift_agg_star_flat_bytes(&*r.as_ptr().cast()),
            sift_agg_star_flat_write: |r, dst| run_par::sift_agg_star_flat_write(&*r.as_ptr().cast(), dst),
        }
    }
};
