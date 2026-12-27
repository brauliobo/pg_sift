//! End-to-end `ChunkTree` + `SDJ1` `DeltaJournal` + `ScopeBuilder::refresh_v3_with_overlay`
//! + `ScopeOverlay::from_chunk_tree_v3_dj` regression tests for Commit `fcd204eec3`.

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;

use sift_f2_cube::shape::USECS_PER_DAY;
use sift_f2_scope_store::SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
