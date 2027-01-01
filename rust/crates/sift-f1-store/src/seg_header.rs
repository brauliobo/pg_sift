#![forbid(unsafe_code)]

//! The header page of a segment: fixed fields, then the extents that hold its data.

use crate::wire::{SIFT_EXTENT_SIZE, SIFT_MAX_EXTENTS, SIFT_SEG_HEADER_BASE_SIZE};
use sift_abi::bytes::{try_u32_at, u32_at};

const NEXTENTS_OFF: usize = SIFT_SEG_HEADER_BASE_SIZE - size_of::<u32>();

/// A run of blocks.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Extent {
    pub start: u32,
    pub nblocks: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct SegHeaderPage<'a> {
    payload: &'a [u8],
}

impl<'a> SegHeaderPage<'a> {
    /// `payload` is the bytes in use; `None` when they do not hold the extents the header counts.
    pub fn parse(payload: &'a [u8]) -> Option<Self> {
        let n = try_u32_at(payload, NEXTENTS_OFF)? as usize;
        let sound = n <= SIFT_MAX_EXTENTS && payload.len() >= SIFT_SEG_HEADER_BASE_SIZE + n * SIFT_EXTENT_SIZE;
        sound.then_some(Self { payload })
    }

    pub fn bytes(&self) -> &'a [u8] {
        self.payload
    }

    pub fn extents(&self) -> impl Iterator<Item = Extent> + use<'a> {
        let n = u32_at(self.payload, NEXTENTS_OFF) as usize;
        let raw = self.payload[SIFT_SEG_HEADER_BASE_SIZE..].chunks_exact(SIFT_EXTENT_SIZE);
        raw.take(n).map(|e| Extent { start: u32_at(e, 0), nblocks: u32_at(e, 4) })
    }
}
