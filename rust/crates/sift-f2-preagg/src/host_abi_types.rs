//! Pure-Rust C-ABI value structs for Format 2 pre-aggregate host metadata (`#![forbid(unsafe_code)]`).

pub use sift_f2_wire::epoch_wire::{SiftConnStamp, SiftDerivedEpoch, SiftDerivedResumeCursor, SiftDerivedWatermark};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStoreScopeDecl {
    pub _pad0: u64,
    pub member_leaf: i32,
    pub time_leaf: i32,
}

/// The granules of a source that a record is about, and where they are in its payload.
#[derive(Copy, Clone, Debug, Default)]
pub struct DerivedPayloadRange {
    pub payload_id: u64,
    pub logical_start: u32,
    pub physical_start: u32,
    pub len: u32,
}

impl DerivedPayloadRange {
    pub const fn end(&self) -> u32 {
        self.logical_start + self.len
    }

    pub const fn contains(&self, granule: u32) -> bool {
        granule >= self.logical_start && granule < self.end()
    }

    /// The place of a granule in the payload.
    pub const fn slot(&self, granule: u32) -> u32 {
        self.physical_start + (granule - self.logical_start)
    }
}

pub use sift_f2_wire::caps::{SiftDerivedLinkEntry, SiftDerivedLinkHeader};

/// C-ABI mirror of `SiftVmClearRange` in `src/table/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVmClearRange {
    pub lo: u32,
    pub hi: u32,
}

/// C-ABI mirror of `SiftDerivedGranDeps` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedGranDeps {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub n_fks: u32,
    pub n_maps: u32,
}

/// C-ABI mirror of `SiftPreaggSketchRef` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggSketchRef {
    pub off: u32,
    pub len: u32,
}

/// C-ABI mirror of `SiftPreaggGranNulls` in `src/col/f2/preagg/v2.h` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftPreaggGranNulls {
    pub n: u16,
    pub pat: [u16; 3],
}

/// C-ABI mirror of `SiftPreaggSecHdr` in `src/col/f2/preagg/v2.h` (32 bytes).
pub use crate::wire::PreaggSecHdr as SiftPreaggSecHdr;
