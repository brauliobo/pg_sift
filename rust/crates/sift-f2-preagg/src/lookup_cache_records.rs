//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

pub const LOOKUP_CACHE_MAX_ENTRIES: usize = 262_144;

pub const OFF_ENTITY_SCAN: usize = 424;

pub const OFF_ENTITY_SCAN_INIT: usize = 504;

pub const OFF_ENTITY_FULL: usize = 512;

pub const OFF_LAST_FK: usize = 520;

pub const OFF_LAST_ATTR: usize = 528;

pub const OFF_LAST_FK_VALID: usize = 536;

pub const OFF_BTREE: usize = 544;

pub const OFF_LOOKUP_SCAN: usize = 1144;

pub const OFF_ESTATE: usize = 1152;
