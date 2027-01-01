//! Rows of a build that wait for their part: sorted slices of them, packed in chunks, which lie in memory or in
//! temporary files until a merge reads them back in order.
//!
//! A slice is a head and its chunks; each chunk is a head and its rows by column. The head of a slice counts the
//! chunks, or none when a last chunk without rows ends them.

mod decode;
mod encode;
mod merge;
mod plan;

use sift_abi::bytes::{put_u32_at, u32_at};
use sift_host::SiftError;

pub use decode::{Cursor, SliceStore};
pub use encode::{Encoder, Take, slice_head};
pub use merge::{Merge, Order};
pub use plan::{
    Claims, FANIN_CAP, MAX_BUCKETS, Reducer, SliceSize, claim_order, cursor_bytes, merge_fanin, own_files, reduce,
};

/// Most rows of a chunk.
pub const STAGE_CHUNK_ROWS: usize = 8192;
/// The bytes of a chunk before compression, unless its only row takes more.
pub const STAGE_CHUNK_BYTES: usize = 262_144;

const SLICE_MAGIC: u32 = 0x5354_4732;
const SLICE_HEAD: usize = 16;
const STAGE_CHUNK_HEAD: usize = 20;
const DEL_BYTES: usize = 12;

const ALL_FROZEN: u8 = 1;

mod col {
    pub const NO_VALUES: u8 = 1;
    pub const ALL_NULL: u8 = 2;
    pub const NO_NULL: u8 = 4;
    pub const TAGS: u8 = 8;
    pub const PAYLOADS: u8 = 16;
    pub const NO_ELEMS: u8 = 32;
}

/// The widths of packed numbers, by their code; code 0 is one number for all.
const WIDTHS: [usize; 5] = [0, 1, 2, 4, 8];
/// The code of numbers as they are, which no least number precedes.
const WIDE: usize = 4;

/// A row of a slice which a transaction deleted: its place, and who did.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct RowDel {
    pub row: u32,
    pub xmax: u32,
    pub cmax: u32,
}

#[derive(Copy, Clone, Debug, Default)]
struct SliceHead {
    chunks: u32,
    rows: u32,
    dels: u32,
}

impl SliceHead {
    fn bytes(self) -> [u8; SLICE_HEAD] {
        let mut to = [0; SLICE_HEAD];
        for (at, value) in [SLICE_MAGIC, self.chunks, self.rows, self.dels].into_iter().enumerate() {
            put_u32_at(&mut to, at * 4, value);
        }
        to
    }

    fn read(from: &[u8; SLICE_HEAD]) -> Result<Self, SiftError> {
        if u32_at(from, 0) != SLICE_MAGIC {
            return Err(SiftError::corrupt_index("sift: staged build slice header corrupt"));
        }
        Ok(Self { chunks: u32_at(from, 4), rows: u32_at(from, 8), dels: u32_at(from, 12) })
    }
}

#[derive(Copy, Clone, Debug, Default)]
struct ChunkHead {
    packed: u32,
    raw: u32,
    rows: u32,
    dels: u32,
    alg: u8,
}

impl ChunkHead {
    fn bytes(self) -> [u8; STAGE_CHUNK_HEAD] {
        let mut to = [0; STAGE_CHUNK_HEAD];
        for (at, value) in [self.packed, self.raw, self.rows, self.dels].into_iter().enumerate() {
            put_u32_at(&mut to, at * 4, value);
        }
        to[16] = self.alg;
        to
    }

    fn read(from: &[u8; STAGE_CHUNK_HEAD]) -> Self {
        let at = |at: usize| u32_at(from, at * 4);
        Self { packed: at(0), raw: at(1), rows: at(2), dels: at(3), alg: from[16] }
    }
}
