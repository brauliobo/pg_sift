//! Pure-Rust Format 2 pre-aggregate maintenance constants (`#![forbid(unsafe_code)]`).

pub use sift_f2_wire::abi_consts::derived_cube::{
    SIFT_DREBUILD_COL_DELTA, SIFT_DREBUILD_DICT_OR_META, SIFT_DREBUILD_DV, SIFT_DREBUILD_LINEAGE,
    SIFT_DREBUILD_UNSETTLED_DV,
};

pub const DERIVED_LOOKUP_HEAP_PAGES: u32 = 1024;
pub const GUARD_ARMED_OFF: usize = 1392;
pub const SIFT_CLNG_GRANULE_MAP: u32 = 1u32 << 1;
pub const SIFT_DDEFER_BUDGET: u16 = 1u16 << 0;
pub const SIFT_DDEFER_LOCK_WAITER: u16 = 2;
pub const SIFT_DERIVED_CONTRIB_GEN_BASE: u64 = 1u64 << 62;
pub const SIFT_DERIVED_DETACHED: u8 = 3;
pub const SIFT_DERIVED_DIAG_HAS_DIRTY: u16 = 1u16 << 0;
pub const SIFT_DERIVED_LIST_REFS: u16 = 2;
pub const SIFT_DERIVED_LOOKUP_REFS: u32 = 128;
pub const SIFT_DERIVED_PART_ID: u32 = 1;
pub const SIFT_F21_PREAGG_GRANULE_DIR: u64 = 131_072;
pub const SIFT_F21_PREAGG_GRANULE_RANGES: u64 = 1_048_576;
pub const SIFT_F23_DERIVED_DIR_V3: u64 = 1_073_741_824;
pub const SIFT_F24_DERIVED_PAYLOAD_SLICES: u64 = 137_438_953_472;
pub const SIFT_F25_DERIVED_EPOCH_TREE: u64 = 576_460_752_303_423_488;
pub const SIFT_FSM_QUEUE_CAP: usize = 505;
pub const SIFT_LDEP_HDR_HAS_RDEP: u16 = 1u16 << 2;
pub const SIFT_PAG_COND_VERSION: u16 = 1;
pub const SIFT_PAG_HAS_PACKED_DIST: u32 = 1u32 << 3;
pub const SIFT_PCOND_EQ: u8 = 1;
pub const SIFT_PCOND_ISNULL: u8 = 7;
pub const SIFT_PCOND_NOTNULL: u8 = 8;
pub const SIFT_PCOND_VAL_I64: u8 = 1;
pub const STR_POOL_BYTES: usize = 16 << 20;
pub const UNCOMMITTED_GUARD_BYTES: usize = 1400;
