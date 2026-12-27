#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use sift_f2_part::{
    GranuleColDigest, GranuleState, GranuleStateSec, INVALID_BLOCK_NUMBER, PartWriteOpts,
    RdepBuilder, SIFT_AGGTOT_F_HAS_EXC, SIFT_GSTATE_DV_SETTLED, SIFT_GSTATE_EXACT_DIGEST,
    SIFT_GSTATE_HAS_DELTA, SIFT_GSTATE_HAS_DV, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
    SIFT_RDEP_DOMAIN_SCOPE_MEMBER, SIFT_RDEP_ENC_BITMAP, SIFT_RDEP_ENC_DELTA, SIFT_RDEP_ENC_RUNS,
    SIFT_RDEP_ENC_SINGLETON, SIFT_TID_HASH_VER_V2, SIFT_TID_HASH_VER_V3, SecInput, TidHashReader,
    encode_composite_key, open_part, point_hash_bytes, point_hash_combine, point_hash_i64,
    write_part,
};
use sift_f2_wire::tags::{
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED, SIFT_PARTHDR_VERSION_2_4, SiftSectionTag,
};
use sift_granule::{CompressTier, GDESC_ALL_FROZEN};
use sift_host::RelHandle;
use sift_shred::{DynConfig, DynValue};

use common::TrackingCompHost;
