//! Two-level preagg shared cohort scan coordinator, payload/sel/comp/dim/dist caches,
//! hybrid-month coverage tracking, and solo/multi pull loops (`two_preagg_shared*.c`).

pub(crate) mod cache;
pub(crate) mod cache_gran;
pub(crate) mod run;
pub(crate) mod run_multi;

pub use run::{
    sift_rs_agg_unnest_two_level, sift_rs_two_shared_try_whole_cb, sift_rs_two_solo_probe_cb,
};
pub use run_multi::{
    sift_rs_agg_unnest_two_level_multi, sift_rs_two_shared_flush_all_cb,
    sift_rs_two_shared_probe_cb, sift_rs_two_shared_try_gran_cb,
};
