//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-table` (`#![forbid(unsafe_code)]`).

#[derive(Debug, Default)]
pub struct ParseBool {
    pub valid: u64,
    pub value: u64,
}

#[derive(Debug, Default)]
pub struct ParseFloat {
    pub valid: u64,
    pub bits: u64,
}

#[derive(Debug, Default)]
pub struct Locator {
    pub tablespace: u64,
    pub database: u64,
    pub number: u64,
}

#[derive(Debug, Default)]
pub struct DeleteItemMeta {
    pub tid: u64,
    pub known: bool,
    pub freespace: i32,
}

#[derive(Debug, Default)]
pub struct MarkDeleted {
    pub newer: u64,
    pub known: u64,
}

#[derive(Debug, Default)]
pub struct TableCache {
    pub is_f1: u64,
    pub id: u64,
    pub number: u64,
    pub cached: u64,
}
