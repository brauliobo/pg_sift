#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use sift_f2_part::{
    PartHost, PartWriteOpts, SecInput, SiftExtent, is_part_consolidated, is_part_small, open_part,
    write_part,
};
use sift_f2_wire::page::{BLCKSZ, payload_page};
use sift_f2_wire::tags::{
    SIFT_PART_F21_SEC_COMP, SIFT_PART_F21_WIDE, SIFT_PART_F24_BLOCKED_SEC, SIFT_PART_FLAG_BUILT,
    SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PARTHDR_VERSION_2_0,
    SIFT_PARTHDR_VERSION_2_1, SIFT_PARTHDR_VERSION_2_3, SIFT_PARTHDR_VERSION_2_4,
    SIFT_SEC_BLOCK_SIZE, SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_REQUIRED,
    SiftSectionTag,
};
use sift_granule::GranuleView;
use sift_host::{BlockNo, BlockOwnerKind, Host, RelHandle, XlogImageMode};

use common::{TrackingCompHost, build_int_granules};
