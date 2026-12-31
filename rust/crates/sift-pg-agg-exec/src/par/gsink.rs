use crate::par::group_key::CSiftParGroupSpec;
const SIFT_AGG_GSINK_STR: u64 = 32;
pub fn sift_agg_gsink_record_bytes(gs: &CSiftParGroupSpec) -> u64 {
    let s = gs;
    8 * ((s.nk as u64) + (s.nsum as u64) + 1) + u64::from(s.strs.count_ones()) * SIFT_AGG_GSINK_STR
}
