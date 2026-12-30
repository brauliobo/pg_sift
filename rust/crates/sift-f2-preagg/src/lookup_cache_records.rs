//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

pub const LOOKUP_CACHE_MAX_ENTRIES: usize = 262_144;

pub const OFF_VALIDATION: usize = 0;

pub const OFF_ENTRY_CX: usize = 8;

pub const OFF_RS_CACHE: usize = 40;

pub const OFF_STR_CX: usize = 48;

pub const OFF_LOOKUP_CX: usize = 56;

pub const OFF_SCAN_CX: usize = 64;

pub const OFF_SCRATCH_CX: usize = 72;

pub const OFF_RESOLVED: usize = 80;

pub const OFF_HDR_N_OUT: usize = 184 + 110;

pub const OFF_ENTRY_SNAP: usize = 368;

pub const OFF_ENTITY_WIDE_CX: usize = 392;

pub const OFF_ENTITY_IDX: usize = 400;

pub const OFF_ENTITY_SCAN: usize = 424;

pub const OFF_ENTITY_SCAN_INIT: usize = 504;

pub const OFF_ENTITY_FULL: usize = 512;

pub const OFF_LAST_FK: usize = 520;

pub const OFF_LAST_ATTR: usize = 528;

pub const OFF_LAST_FK_VALID: usize = 536;

pub const OFF_BTREE: usize = 544;

pub const OFF_LOOKUP_SCAN: usize = 1144;

pub const OFF_ESTATE: usize = 1152;

pub const COLIN_OFF_I: usize = 8;

pub const COLIN_OFF_ISNULL: usize = 40;

pub const COLIN_OFF_TAG: usize = 48;
