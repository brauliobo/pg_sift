//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-col` (`#![forbid(unsafe_code)]`).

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
