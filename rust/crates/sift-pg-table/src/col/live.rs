use crate::types::SIFT_BLKS_PER_SB;
use sift_pg_base::abi::{consts::SIFT_SEG_SCOPE, consts_shared::SIFT_SEG_TOMB};
pub use sift_pg_col::host::types::SiftSegEntryC;
pub const SIFT_LIVE2_BOUND_ENTRY_SIZE: usize = (16 + SIFT_BLKS_PER_SB + 7) & !7;
pub fn dir_clear_order_rs(segs: &[SiftSegEntryC]) -> impl Iterator<Item = i32> + '_ {
    [true, false].into_iter().flat_map(move |scope| {
        segs.iter().enumerate().filter_map(move |(i, seg)| {
            (seg.kind != SIFT_SEG_TOMB && (seg.flags & SIFT_SEG_SCOPE != 0) == scope).then_some(i as i32)
        })
    })
}
