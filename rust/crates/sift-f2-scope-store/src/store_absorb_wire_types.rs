//! Pure-Rust C-ABI wire types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::mem::size_of;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeAbsorbedCell {
    pub granule: u32,
    pub row: u16,
    pub attnum: i16,
    pub flags: u8,
    pub pad: [u8; 7],
    pub val: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeRowHit {
    pub member: i64,
    pub granule: u32,
    pub pad: u32,
}

const _: () = assert!(size_of::<CSiftScopeAbsorbedCell>() == 24);

const _: () = assert!(size_of::<CSiftScopeRowHit>() == 16);
