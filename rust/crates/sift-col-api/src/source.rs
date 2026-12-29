#![forbid(unsafe_code)]

//! Format-neutral column source traits & scan data structures (`src/col/api/source.h`).

use crate::format::ColFormatKind;

/// Source open flags (`SIFT_COLO_*` in `src/col/api/source.h`).
pub const SIFT_COLO_NOWBUF: u32 = 0x0001;
pub const SIFT_COLO_POINTS: u32 = 0x0010;
pub const SIFT_COLO_POINT_TIDS: u32 = 0x0020;
pub const SIFT_COLO_POINT_LAZY: u32 = 0x0080;

/// Typed wrapper for `SIFT_COLO_*` scan open flags.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ScanOpenFlags(pub u32);

impl ScanOpenFlags {
    pub const EMPTY: Self = Self(0);

    #[inline]
    pub const fn contains(self, flag: u32) -> bool {
        (self.0 & flag) != 0
    }

    #[inline]
    pub const fn with(self, flag: u32) -> Self {
        Self(self.0 | flag)
    }

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }
}

/// Format-agnostic batch scan source implemented by F1, F2, and future F3+ readers.
pub trait ColumnSource {
    type Batch;
    type Error;

    fn format_kind(&self) -> ColFormatKind;
    fn next_batch(&mut self) -> Result<Option<Self::Batch>, Self::Error>;
    fn reset(&mut self) -> Result<(), Self::Error>;
}
