#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! `SCT2` v4..v6 CoW chunk tree wire parity, byte-plane transposition,
//! entity-month chunk lookup, `ScopeCowDir` repack thresholds, tail relocation,
//! corruption rejection, and deterministic crash-at-LSN recovery on `ShadowDisk`.

mod common;

use core::mem::{offset_of, size_of};

use sift_f2_cube::shape::USECS_PER_DAY;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::{RelHandle, ShadowDisk};

use sift_f2_scope_store::{
    LineageLogHdr, SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT, ScopeEmSpan,
    ScopePlaneSpan, chunk_planes,
};
