//! plan targets of the aggregate executor's host table.

use sift_pg_agg_exec::host::PlanSpillHooks;

pub const PLAN_SPILL: PlanSpillHooks = PlanSpillHooks {
    #[cfg(feature = "host-pg")]
    sift_genkey_free: crate::agg::plan::spill::ht_pg::sift_genkey_free,
    #[cfg(feature = "host-pg")]
    sift_genkey_intern: crate::agg::plan::spill::ht_pg::sift_genkey_intern,
    #[cfg(feature = "host-pg")]
    sift_genkey_new: crate::agg::plan::spill::ht_pg::sift_genkey_new,
    #[cfg(feature = "host-pg")]
    sift_genkey_supported: crate::agg::plan::spill::ht_pg::sift_genkey_supported,
    #[cfg(feature = "host-pg")]
    sift_gspill_flush: crate::agg::plan::spill::ht_pg::sift_gspill_flush,
    #[cfg(feature = "host-pg")]
    sift_gspill_iter_begin: crate::agg::plan::spill::ht_pg::sift_gspill_iter_begin,
    #[cfg(feature = "host-pg")]
    sift_gspill_iter_end: crate::agg::plan::spill::ht_pg::sift_gspill_iter_end,
    #[cfg(feature = "host-pg")]
    sift_gspill_iter_next: crate::agg::plan::spill::ht_pg::sift_gspill_iter_next,
    #[cfg(feature = "host-pg")]
    sift_gspill_new: crate::agg::plan::spill::ht_pg::sift_gspill_new,
    #[cfg(feature = "host-pg")]
    sift_gspill_put_bucket_ht: crate::agg::plan::spill::ht_pg::sift_gspill_put_bucket_ht,
    #[cfg(feature = "host-pg")]
    sift_gspill_put_ht: crate::agg::plan::spill::ht_pg::sift_gspill_put_ht,
    #[cfg(feature = "host-pg")]
    sift_gspill_buffer_bytes: crate::agg::plan::spill::set::sift_gspill_buffer_bytes,
    #[cfg(feature = "host-pg")]
    sift_gspill_bytes: crate::agg::plan::spill::set::sift_gspill_bytes,
    #[cfg(feature = "host-pg")]
    sift_gspill_nparts: crate::agg::plan::spill::set::sift_gspill_nparts,
    #[cfg(feature = "host-pg")]
    sift_gspill_puts: crate::agg::plan::spill::set::sift_gspill_puts,
};
