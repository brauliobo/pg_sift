#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::make_tids;
use sift_granule::{
    ColIn, ColOp, ColPred, ColStore, GranuleDesc, GranuleIn, GranuleView, SKIP_DECL_BLOOM,
    SKIP_DECL_TRIGRAM, SKIP_MAGIC, SkipIndexReader, SkipKind, encode_granule, skip_decl_take,
    skip_hash_bytes, skip_hash_i64, skip_hash_trigram, skip_trigram,
};
use sift_host::MemHost;
