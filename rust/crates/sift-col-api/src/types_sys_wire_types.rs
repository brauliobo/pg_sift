//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

#[derive(Default, Debug)]
pub struct SlotData {
    pub state: u8,
    pub tag: u8,
    pub val_i: i64,
    pub val_f: f64,
    pub str_off: u32,
    pub str_len: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiftNameKind {
    Column = 0,
    Table = 1,
    Index = 2,
    Schema = 3,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum LeafKind {
    RootCol = 0,
    Group = 1,
    ChildCol = 2,
    MapKey = 3,
    Present = 4,
}
