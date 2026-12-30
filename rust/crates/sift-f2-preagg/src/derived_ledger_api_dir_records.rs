//! Pure-Rust data records and constants extracted from `sift-pg-f2-scope-maint` (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

pub const BRANCH_CAP: usize = 2022;

pub const KEYED_BRANCH_CAP: usize = 2018;

pub const CERT_BRANCH_CAP: usize = 2010;

pub const CERT_ROOT_LEAF_CAP: c_int = 20;

pub const DERIVED_ROOT_V3_SIZE: usize = 96;

pub const SIFT_F24_SCOPE_ABSORBED: u64 = 18_014_398_509_481_984;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct LeafFence {
    pub ordinal: c_int,
    pub _pad0: u32,
    pub first: u64,
    pub start: u32,
    pub _pad1: u32,
    pub pgen: u64,
    pub end: u64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct CDerivedMetaInfo {
    pub derived_link_blk: u32,
    pub derived_links: u32,
    pub derived_link_gen: u64,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub has_dir: bool,
    pub is_scope: bool,
    pub is_preagg: bool,
    pub _pad0: [u8; 5],
}
