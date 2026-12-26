//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanStarHooks;

pub const PLAN_STAR: PlanStarHooks = PlanStarHooks {
    #[cfg(feature = "host-pg")]
    sift_agg_star_map: crate::agg::plan::star::host::sift_agg_star_map,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_passes: |a0| unsafe { crate::agg::plan::star::host::sift_agg_star_passes(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_cache: |a0, a1, a2| unsafe { crate::agg::plan::star::host::key_filters::sift_agg_star_cache(a0.cast(), a1, a2) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_key_filters: |a0| unsafe { crate::agg::plan::star::host::key_filters::sift_agg_star_key_filters(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_leaf_reads: |a0| unsafe { crate::agg::plan::star::host::key_filters::sift_agg_star_leaf_reads(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_shared: |a0| unsafe { crate::agg::plan::star::host::key_filters::sift_agg_star_shared(a0.cast()) },
    #[cfg(feature = "host-pg")]
    sift_star_gather_bits: crate::agg::plan::star::probe::sift_star_gather_bits,
    #[cfg(feature = "host-pg")]
    sift_star_gather_datum: crate::agg::plan::star::probe::sift_star_gather_datum,
    #[cfg(feature = "host-pg")]
    sift_star_gather_str: crate::agg::plan::star::probe::sift_star_gather_str,
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_close: |a0| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_close(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_found_stats: |a0| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_found_stats(a0.cast()).cast() },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_immutable: |a0| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_immutable(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_next_raw: |a0| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_next_raw(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_one_pass: |a0| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_one_pass(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_open: |a0, a1, a2| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_open(a0.cast(), a1, a2) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_open_deferred: |a0, a1, a2| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_open_deferred(a0.cast(), a1, a2) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_open_raw: |a0| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_open_raw(a0.cast()) },
    #[cfg(feature = "host-pg")]
        // SAFETY: the caller upholds the target's contract; only the pointee type is erased.
    sift_agg_star_reusable: |a0| unsafe { crate::agg::plan::star::run_exports::sift_agg_star_reusable(a0.cast()) },
    #[cfg(feature = "host-pg")]
    sift_agg_star_flat_bytes: crate::agg::plan::star::run_par::sift_agg_star_flat_bytes,
    #[cfg(feature = "host-pg")]
    sift_agg_star_flat_write: crate::agg::plan::star::run_par::sift_agg_star_flat_write,
};
