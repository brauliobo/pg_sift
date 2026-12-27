#![forbid(unsafe_code)]

//! Column format minor constants (`3..=55`), column limits, and metapage flags
//! (`src/col/api/format.h`, `src/col/api/meta.h`).

/// Maximum leaves in a Format 1 `sift_col` index.
pub const SIFT_COL_MAX_COLS: usize = 128;
/// Maximum leaves in a Format 2 `sift_col` index (10-bit column IDs in granules).
pub const SIFT_F2_MAX_COLS: usize = 1024;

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
