#![forbid(unsafe_code)]

//! Column format minor constants (`3..=55`), column limits, and metapage flags
//! (`src/col/api/format.h`, `src/col/api/meta.h`).

/// Maximum leaves in a Format 1 `sift_col` index.
pub const SIFT_COL_MAX_COLS: usize = 128;

/// Maximum string value bytes (PostgreSQL 1 GiB varlena ceiling).
pub const SIFT_COL_MAX_VALUE: usize = 0x3FFF_FFFF;
/// Maximum byte length of a segment dictionary entry.
pub const SIFT_COL_DICT_MAX_ENTRY: usize = 255;
/// Maximum byte size of a single segment dictionary (64 MiB).
pub const SIFT_COL_DICT_MAX_BYTES: usize = 64 << 20;
/// Superblock page count (`1 << 8`).
pub(crate) const SIFT_SB_PAGES: usize = 256;
/// `MaxHeapTuplesPerPage` for 8 KiB blocks.
pub(crate) const SIFT_MAX_HEAP_TUPLES_PER_PAGE: usize = 291;
/// Maximum rows in a single Format 1 column unit (`256 * 291`).
pub const SIFT_COL_UNIT_MAX_ROWS: usize = SIFT_SB_PAGES * SIFT_MAX_HEAP_TUPLES_PER_PAGE;

/// Numeric precision/scale held in a single `INT` leaf (`<= 18`).
pub const SIFT_COL_MAX_SCALE: u8 = 18;
/// Maximum consecutive lanes of a wide leaf (`interval` / `arrlen` / `shape`).
pub const SIFT_COL_MAX_LANES: u8 = 3;
/// Maximum connections per index (`SIFT_CONN_MAX_CONNECTIONS`).
pub const SIFT_CONN_MAX_CONNECTIONS: usize = 8;
/// Maximum scopes per index (`SIFT_SCOPE_MAX`).
pub const SIFT_SCOPE_MAX: usize = 4;
/// Maximum journals a scope depends on (`SIFT_SCOPE_JOURNALS`).
pub const SIFT_SCOPE_JOURNALS: usize = 3;
/// Number of sampled units for planner zone estimation (`SIFT_COL_ZONE_SAMPLE`).
pub const SIFT_COL_ZONE_SAMPLE: usize = 2048;

/// Format major family identifier, extensible to F3+ without retiring F1.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum ColFormatKind {
    F1,
    F2,
    Future(u8),
}

impl ColFormatKind {
    #[inline]
    pub const fn from_major(major: u8) -> Option<Self> {
        match major {
            0 => None,
            1 => Some(Self::F1),
            2 => Some(Self::F2),
            other => Some(Self::Future(other)),
        }
    }

    #[inline]
    pub const fn major(self) -> u8 {
        match self {
            Self::F1 => 1,
            Self::F2 => 2,
            Self::Future(v) => v,
        }
    }

    #[inline]
    pub const fn is_f1(self) -> bool {
        matches!(self, Self::F1)
    }

    #[inline]
    pub const fn is_f2(self) -> bool {
        matches!(self, Self::F2)
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::F1 => "f1",
            Self::F2 => "f2",
            Self::Future(_) => "custom",
        }
    }
}

/// Static capability descriptor for a columnar storage format.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FormatCapabilities {
    pub max_cols: usize,
    pub max_unit_rows: usize,
    pub supports_scopes: bool,
    pub supports_delta_drain: bool,
    pub supports_column_projections: bool,
}

pub const F1_CAPABILITIES: FormatCapabilities = FormatCapabilities {
    max_cols: SIFT_COL_MAX_COLS,
    max_unit_rows: SIFT_COL_UNIT_MAX_ROWS,
    supports_scopes: true,
    supports_delta_drain: true,
    supports_column_projections: true,
};

pub const F2_CAPABILITIES: FormatCapabilities = FormatCapabilities {
    max_cols: SIFT_COL_MAX_COLS,
    max_unit_rows: SIFT_COL_UNIT_MAX_ROWS,
    supports_scopes: true,
    supports_delta_drain: true,
    supports_column_projections: true,
};

/// Format-agnostic metadata contract implemented by F1, F2, and future F3+ storage engines.
pub trait ColumnFormat {
    const KIND: ColFormatKind;
    const CAPABILITIES: FormatCapabilities;

    #[inline]
    fn format_kind(&self) -> ColFormatKind {
        Self::KIND
    }

    #[inline]
    fn capabilities(&self) -> FormatCapabilities {
        Self::CAPABILITIES
    }
}
