//! Granule zone-map verdict (`ZoneVerdict`), `SiftZone` wire codec, and
//! `PullPrune` predicate-pushdown engine combining `MinMaxZone`/`SiftZone`,
//! `SEC_TIME_DAYMASK`, `SEC_KEY_MARKS` ver 1/2 (granule + 256-row subgranule
//! frame pruning), and `SKP2` skip indexes matching
//! `src/col/f2/{zone_verdict.c,prune.c,pull_prune.{h,c}}`.

pub use sift_abi::format::{
    SIFT_ZONE_ALL_INT_EXACT, SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT,
    SIFT_ZONE_KEY_EXACT, SIFT_ZONE_NONE, SIFT_ZONE_PROMO, SIFT_ZONE_PROMO_EXC,
};

/// 16-byte exception summary entry (`SEC_VARIANT_EXC`, `SiftVariantExcSummary`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftVariantExcSummary {
    pub granule: u32,
    pub col: u16,
    pub class_flags: u16,
    pub n_entries: u32,
    pub pad2: u32,
}

const _: () = assert!(core::mem::size_of::<SiftVariantExcSummary>() == 16);

impl SiftVariantExcSummary {
    pub const WIRE_SIZE: usize = 16;
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftVariantExcSummary, SiftVariantExcSummary::WIRE_SIZE, {
    granule,
    col,
    class_flags,
    n_entries,
    pad2,
});

/// 24-byte per-(column, granule) zone map entry (`SEC_ZONES`, `SiftZone`).
///
/// The raw 64-bit `min_raw`/`max_raw` fields hold either little-endian `i64`
/// (integer columns) or IEEE-754 `f64` bits (when `SIFT_ZONE_FLOAT` is set).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftZone {
    pub min_raw: i64,
    pub max_raw: i64,
    pub nnull: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<SiftZone>() == 24);

impl SiftZone {
    pub const WIRE_SIZE: usize = 24;

    #[inline]
    pub const fn min_i64(&self) -> i64 {
        self.min_raw
    }

    #[inline]
    pub const fn max_i64(&self) -> i64 {
        self.max_raw
    }

    #[inline]
    pub const fn min_f64(&self) -> f64 {
        f64::from_bits(self.min_raw as u64)
    }

    #[inline]
    pub const fn max_f64(&self) -> f64 {
        f64::from_bits(self.max_raw as u64)
    }
}

sift_f2_wire::impl_seq_wire_codec!(infallible_encode SiftZone, SiftZone::WIRE_SIZE, {
    min_raw,
    max_raw,
    nnull,
    flags,
});

/// Three-valued granule pruning verdict (`ZoneVerdict`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ZoneVerdict {
    /// Every row in the granule satisfies the predicate (skip chunk evaluation).
    AllMatch,
    /// Zero rows in the granule can satisfy the predicate (skip granule I/O).
    AllSkip,
    /// Some rows may satisfy the predicate (must evaluate granule).
    Partial,
}
