//! Pure-Rust data records and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

pub const GORD_AUTO_ROWS: f64 = 100_000.0;

pub const GORD_AUTO_DISTINCT: f64 = 1000.0;

pub const GORD_AUTO_CORR: f64 = 0.99;

pub const POINT_AUTO_UNIQUE: f64 = 0.5;

pub const GORD_KEYORDER_ENTITIES: f64 = 10.0;

pub const SCOPE_KEY_DISTINCT: f64 = 4096.0;

pub const SCOPE_KEY_DEPTH: f64 = 100.0;

pub const SCOPE_KEY_RATIO: f64 = 8.0;

pub const GORD_AUTO_MAX: usize = 2;

pub const SIFT_CGORD_ENDS_LEAVES: usize = 8;

pub const GORD_TEXT_SPEEDUP: f64 = 300.0;

pub const GORD_TEXT_WRITE_C: f64 = 62.0;

pub const GORD_TEXT_WRITE_LOC: f64 = 420.0;

pub const GORD_TIES_OFFSET: f64 = 10_000.0;

pub const GORD_TIES_SPEEDUP: f64 = 0.37;

pub const GORD_TIES_BYTES: f64 = 3.0;

pub const GORD_TIES_WRITE: f64 = 11.0;

pub const GORD_TEXT_WIDTH: i32 = 64;

pub const GORD_ROW_OVERHEAD: f64 = 1.3;

pub const GORD_GROUP_DISTINCT: f64 = 100.0;

pub const GORD_GROUP_DEPTH: f64 = 3.0;

pub const GORD_GROUP_BYTES: f64 = 5.6;

pub const GORD_GROUP_SPEEDUP: f64 = 3.5;

pub const GORD_ENDS_BYTES: f64 = 2.4;

pub const GORD_GROUP_WRITE: f64 = 6.0;

pub const CDICT_CODES_PCT: f64 = 75.0;

pub const POINT_AUTO_FIXED: f64 = 170_000.0;

pub const POINT_AUTO_ROW: f64 = 5.0;

pub const POINT_AUTO_LOOKUP: f64 = 200_000.0;

pub const POINT_AUTO_MIN_SAVED: f64 = 100_000.0;

pub const POINT_AUTO_BUILD_PCT: f64 = 21.0;

pub const POINT_AUTO_ORDER_SPEEDUP: f64 = 1.7;

pub const POINT_AUTO_BTREE_FILL: f64 = 0.9;

pub const POINT_AUTO_UNIT_ROWS: f64 = 47_000.0;

pub const POINT_AUTO_ORDER_ROW: f64 = 13.0;

pub const POINT_AUTO_MIN_SAVED_ORDERED: f64 = 500_000.0;

#[derive(Debug, Copy, Clone, Default)]
pub struct GordCand {
    pub leaf: usize,
    pub time: bool,
    pub text: bool,
    pub ties: bool,
    pub nofit: bool,
    pub grouped: bool,
    pub point: bool,
    pub corr: f64,
    pub bytes: f64,
    pub write: f64,
    pub benefit: f64,
    pub nullfrac: f64,
}
