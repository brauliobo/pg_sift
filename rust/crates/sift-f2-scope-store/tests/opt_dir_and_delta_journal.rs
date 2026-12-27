#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! `SEC_SCOPE_OPT_DIR` 8 KiB LZ4-9 blocks + 64 KiB ZSTD opt sub-chunks,
//! `SDJ1` delta journal append/absorb/replay, `SEC_SCOPE_ABSORBED` (`SABS`/`SABD`),
//! and full recomputation parity of `ScopeOverlay`.

mod common;

use std::collections::BTreeMap;

use sift_f2_cube::shape::USECS_PER_DAY;
use sift_f2_wire::synopses::SiftScopeStampImage;

use sift_f2_scope_store::{
    SIFT_SCOPE_BULK_LEVEL, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, SIFT_SCOPE_DELTA_MAGIC,
};
