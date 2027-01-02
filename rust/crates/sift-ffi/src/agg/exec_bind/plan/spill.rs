#[cfg(feature = "host-pg")]
use crate::agg::plan::spill::{ht, set::RsGroupSpill};
use sift_pg_agg_exec::host::PlanSpillHooks;
pub const PLAN_SPILL: PlanSpillHooks = PlanSpillHooks {
    #[cfg(feature = "host-pg")]
    sift_genkey_free: |a0| unsafe { ht::RsGenKey::free(core::ptr::NonNull::new(a0.cast())) },
    #[cfg(feature = "host-pg")]
    sift_genkey_intern: |a0, a1| unsafe { ht::sift_genkey_intern(&mut *a0.cast(), a1) },
    #[cfg(feature = "host-pg")]
    sift_genkey_new: |a0, a1, a2| unsafe {
        sift_pg_base::pg::borrow::PgRefOpt::as_ptr(ht::sift_genkey_new(
            sift_pg_base::pg::borrow::PgRef::from_raw(a0),
            a1,
            a2,
        ))
        .cast()
    },
    #[cfg(feature = "host-pg")]
    sift_genkey_supported: crate::agg::plan::spill::ht::sift_genkey_supported,
    #[cfg(feature = "host-pg")]
    sift_gspill_flush: |sp| unsafe { ht::sift_gspill_flush(&mut *core::ptr::from_mut(sp).cast()) },
    #[cfg(feature = "host-pg")]
    sift_gspill_iter_begin: crate::agg::plan::spill::ht::sift_gspill_iter_begin,
    #[cfg(feature = "host-pg")]
    sift_gspill_iter_end: crate::agg::plan::spill::ht::sift_gspill_iter_end,
    #[cfg(feature = "host-pg")]
    sift_gspill_iter_next: crate::agg::plan::spill::ht::sift_gspill_iter_next,
    #[cfg(feature = "host-pg")]
    sift_gspill_new: crate::agg::plan::spill::ht::sift_gspill_new,
    #[cfg(feature = "host-pg")]
    sift_gspill_put_bucket_ht: |sp, bucket, table| unsafe {
        ht::sift_gspill_put_bucket_ht(&mut *core::ptr::from_mut(sp).cast(), bucket, table)
    },
    #[cfg(feature = "host-pg")]
    sift_gspill_put_ht: crate::agg::plan::spill::ht::sift_gspill_put_ht,
    #[cfg(feature = "host-pg")]
    sift_gspill_buffer_bytes: crate::agg::plan::spill::set::sift_gspill_buffer_bytes,
    #[cfg(feature = "host-pg")]
    sift_gspill_bytes: |sp| unsafe { (*core::ptr::from_ref(sp).cast::<RsGroupSpill<'_>>()).bytes },
    #[cfg(feature = "host-pg")]
    sift_gspill_nparts: crate::agg::plan::spill::set::sift_gspill_nparts,
    #[cfg(feature = "host-pg")]
    sift_gspill_puts: |sp| unsafe { (*core::ptr::from_ref(sp).cast::<RsGroupSpill<'_>>()).puts },
};
