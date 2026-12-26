/// # Safety
/// `sip` must point to a live SIP filter.
pub unsafe fn sift_sip_insert_hash(sip: *mut core::ffi::c_void, hash: u64) {
    // SAFETY: the caller supplies a live filter.
    unsafe { sift_pg_agg_exec::sip::sift_sip_insert_hash(sip.cast(), hash) }
}
pub use sift_pg_agg_exec::sip_pg::sift_agg_sip_add_key;
pub use sift_pg_agg_exec::sip_pg::sift_agg_sip_finish;
pub use sift_pg_agg_exec::sip_pg::sift_agg_sip_start;
pub use sift_pg_agg_exec::sip_pg::sift_rs_agg_sip_wrap;
pub use sift_pg_agg_exec::sip_pg::sift_rs_sip_dsm_layout;
pub use sift_pg_agg_exec::sip_pg::sift_rs_sip_flush_stats;
pub use sift_pg_agg_exec::sip_pg::sift_rs_sip_kept_share;
pub use sift_pg_agg_exec::sip_pg::sift_rs_sip_load_totals;
pub use sift_pg_agg_exec::sip_pg::sift_rs_sip_next_active_row;
pub use sift_pg_agg_exec::sip_pg::sift_rs_sip_par_div;
pub use sift_pg_agg_exec::sip_pg::sift_rs_sip_same_domain;
