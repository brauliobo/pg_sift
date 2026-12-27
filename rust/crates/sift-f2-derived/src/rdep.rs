//! Format 2.4 shared reverse dependency postings directory (`RDEP` v1).

pub use sift_abi::align::align8;
pub use sift_abi::varint::put_varint as varint_put;
pub use sift_f2_wire::meas_mask::get_varint_u64_checked as varint_get;
pub use sift_f2_wire::rdep::{
    RdepBuilder, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
    SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};

pub(crate) fn svarint_put(dst: &mut Vec<u8>, v: i64) {
    varint_put(dst, sift_abi::varint::zigzag(v));
}

pub fn svarint_get(data: &[u8], pos: &mut usize) -> Option<i64> {
    varint_get(data, pos).map(sift_abi::varint::unzigzag)
}
