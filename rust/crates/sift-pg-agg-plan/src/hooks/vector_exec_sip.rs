pub unsafe fn sift_sip_insert_hash(sip: NodeOpt<'_>, hash: u64) {
    unsafe { sift_pg_agg_exec::sip::sift_sip_insert_hash(sip.as_ptr().cast(), hash) }
}
use crate::pg::NodeOpt;
pub use sift_pg_agg_exec::sip_pg::{
    sift_agg_sip_add_key, sift_agg_sip_finish, sift_agg_sip_start, sift_rs_agg_sip_wrap, sift_rs_sip_dsm_layout,
    sift_rs_sip_flush_stats, sift_rs_sip_kept_share, sift_rs_sip_load_totals, sift_rs_sip_next_active_row,
    sift_rs_sip_par_div, sift_rs_sip_same_domain,
};
use sift_pg_base::pg::borrow::PgRefOpt;
