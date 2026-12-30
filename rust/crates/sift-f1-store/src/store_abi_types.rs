//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f1` (`#![forbid(unsafe_code)]`).

use core::mem::{offset_of, size_of};

/// C-ABI `SiftMetaStamp` matching `include/core/f1/page.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1MetaStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

const _: () = assert!(size_of::<CSiftF1MetaStamp>() == 16);

/// C-ABI `SiftMetaReads` matching `include/core/f1/page.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1MetaReads {
    pub seg_gen: u64,
    pub paid: u64,
}

const _: () = assert!(size_of::<CSiftF1MetaReads>() == 16);

/// C-ABI `SiftMetaPageData` matching `include/core/f1/page.h` (704 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF1MetaPage {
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
    pub _pad_scope: u32,
    pub scope_floor: [CSiftF1MetaStamp; 12],
    pub scope_paid: [u64; 4],
    pub reads: [CSiftF1MetaReads; 3],
    pub maint_ok_at: i64,
    pub last_shrink: i64,
    pub failures_total: u32,
    pub maint_ok_ms: u32,
    pub maint_ok_job: u16,
    pub shrink_blocked: u16,
    pub inserted: u32,
}

const _: () = assert!(size_of::<CSiftF1MetaPage>() == 704);

const _: () = assert!(offset_of!(CSiftF1MetaPage, format_minor) == 6);

const _: () = assert!(offset_of!(CSiftF1MetaPage, analyzer_hash) == 16);

const _: () = assert!(offset_of!(CSiftF1MetaPage, flags) == 20);

const _: () = assert!(offset_of!(CSiftF1MetaPage, scope_paid) == 592);

const _: () = assert!(offset_of!(CSiftF1MetaPage, last_shrink) == 680);

const _: () = assert!(offset_of!(CSiftF1MetaPage, shrink_blocked) == 698);

const _: () = assert!(offset_of!(CSiftF1MetaPage, inserted) == 700);
