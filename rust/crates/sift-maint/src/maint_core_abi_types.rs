//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-runtime` (`#![forbid(unsafe_code)]`).

/// Exact-layout mirror of `SiftMetaStamp` (`src/core/f1/page.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMetaStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

/// Exact-layout mirror of `SiftMetaPageData` (`src/core/f1/page.h`, size 704).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMetaPageHead {
    pub magic: u32,
    pub format_major: u16,
    pub format_minor: u16,
    pub k1: f32,
    pub b: f32,
    pub analyzer_hash: u32,
    pub flags: u32,
    pub next_gen: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub freelist_head: u32,
    pub high_water: u32,
    pub maint_requested_at: i64,
    pub maint_failed_at: i64,
    pub maint_errcode: u32,
    pub maint_errmsg: [u8; 192],
    pub analyzer_config: [u8; 128],
    pub _pad0: u32,
    pub scope_floor: [CMetaStamp; 12],
    pub _tail: [u8; 700 - 592],
    pub inserted: u32,
}

const _: () = assert!(core::mem::size_of::<CMetaPageHead>() == 704);

const _: () = assert!(core::mem::offset_of!(CMetaPageHead, next_gen) == 24);

const _: () = assert!(core::mem::offset_of!(CMetaPageHead, scope_floor) == 400);

const _: () = assert!(core::mem::offset_of!(CMetaStamp, xmin) == 8);
