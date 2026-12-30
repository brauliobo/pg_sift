//! Pure-Rust data records and constants extracted from `sift-pg-agg-plan` (`#![forbid(unsafe_code)]`).

pub const F_DATE_TRUNC_TS: u64 = 2020;

pub const F_DATE_TRUNC_TSTZ: u64 = 1217;

pub const F_DATE_TRUNC_TSTZ_TZ: u64 = 1284;

pub const F_EXTRACT_TS: u64 = 6202;

pub const F_EXTRACT_TSTZ: u64 = 6203;

pub const F_EXTRACT_DATE: u64 = 6199;

pub const F_DATE_PART_TS: u64 = 2021;

pub const F_DATE_PART_TSTZ: u64 = 1171;

pub const F_DATE_PART_DATE: u64 = 1384;

pub const F_DATE_TS: u64 = 2029;

pub const F_DATE_TSTZ: u64 = 1178;

pub const F_DATE_BIN_TS: u64 = 6177;

pub const F_DATE_BIN_TSTZ: u64 = 6178;

pub const F_TIMEZONE_TEXT_TSTZ: u64 = 1159;

#[derive(Debug, Copy, Clone, Default)]
pub struct StepUnit {
    pub us: i64,
    pub len: f64,
    pub cycle: i32,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum StepClock {
    Any,
    Session,
    Instant,
}
