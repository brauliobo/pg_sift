//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;
use core::mem::{size_of, offset_of};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlDerivedOptions {
    pub maint: [u8; 16],
    pub delay: c_int,
    pub threshold: c_int,
    pub scale: f64,
    pub base: c_int,
    pub populate: c_int,
    pub refresh: c_int,
    pub _pad: u32,
}

const _: () = assert!(size_of::<CPdlDerivedOptions>() == 48);

const _: () = assert!(offset_of!(CPdlDerivedOptions, base) == 32);

const _: () = assert!(offset_of!(CPdlDerivedOptions, refresh) == 40);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlPreaggIndexOptions {
    pub common: CPdlDerivedOptions,
    pub measures: c_int,
    pub sketches: c_int,
    pub unnest: c_int,
    pub dims: c_int,
    pub list_lookup: c_int,
    pub element_enum: c_int,
    pub grouping_sets: c_int,
    pub granularity: c_int,
}

const _: () = assert!(size_of::<CPdlPreaggIndexOptions>() == 80);

const _: () = assert!(offset_of!(CPdlPreaggIndexOptions, list_lookup) == 64);

const _: () = assert!(offset_of!(CPdlPreaggIndexOptions, granularity) == 76);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlRefreshPolicy {
    pub dirty: u64,
    pub trigger: f64,
    pub delay_ms: c_int,
    pub _pad0: u32,
    pub flags: u8,
    pub _pad1: [u8; 7],
}

const _: () = assert!(size_of::<CPdlRefreshPolicy>() == 32);

const _: () = assert!(offset_of!(CPdlRefreshPolicy, flags) == 24);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlMetaPeek {
    pub status: c_int,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub magic: u32,
    pub used: u32,
}

const _: () = assert!(size_of::<CPdlMetaPeek>() == 20);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlJournalIdentity {
    pub status: c_int,
    pub _pad0: u32,
    pub unique_oid: u32,
    pub bound_attnum: i16,
    pub _pad1: u16,
}

const _: () = assert!(size_of::<CPdlJournalIdentity>() == 16);

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPdlDependEdge {
    pub rel: u32,
    pub rel_subid: i32,
    pub subid: i32,
    pub deptype: u8,
    pub _pad: [u8; 3],
}

const _: () = assert!(size_of::<CPdlDependEdge>() == 16);
