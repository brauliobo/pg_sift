//! Format 2.4 shared reverse dependency postings directory (`RDEP` v1).

pub use sift_abi::align::align8;
pub use sift_abi::varint::put_varint as varint_put;
pub use sift_f2_wire::meas_mask::get_varint_u64_checked as varint_get;
pub use sift_f2_wire::rdep::{
    RdepBuilder, SIFT_RDEP_DOMAIN_CANDIDATE_ONLY, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP,
};

pub(crate) use sift_abi::varint::put_svarint as svarint_put;
pub use sift_abi::varint::read_svarint as svarint_get;
