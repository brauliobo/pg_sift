//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPackedSlot {
    pub part_gen: u64,
    pub part_id: u32,
    pub off: u16,
    pub len: u16,
}

/// C-ABI mirror of `SiftVisStats` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CVisStats {
    pub parts_clean: u32,
    pub parts_settled_dv: u32,
    pub granules_settled: u32,
    pub granules_per_row: u32,
    pub rows_checked: u64,
}

/// C-ABI mirror of `SiftBlockedSecStats` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CBlockedSecStats {
    pub blocks_decoded: u64,
    pub bytes_decoded: u64,
    pub comp_bytes_read: u64,
    pub dir_opens: u64,
    pub cache_hits: u64,
}

const _: () = assert!(core::mem::size_of::<CPackedSlot>() == 16);

const _: () = assert!(core::mem::size_of::<CVisStats>() == 24);

const _: () = assert!(core::mem::size_of::<CBlockedSecStats>() == 40);
