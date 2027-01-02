//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

pub use sift_f2_wire::tags::SiftPartHeaderData as PartHeaderData;

#[derive(Debug)]
#[repr(C)]
pub struct BuildRange {
    pub lo: [u8; 40],
    pub id: u64,
}
