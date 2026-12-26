use super::*;

#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::SiftDsmInitFn;

/// Exact C-ABI mirror of `SiftApiSpace` in `src/core/sql/api.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CApiSpace {
    pub relation_blocks: i64,
    pub high_water: i64,
    pub used_blocks: i64,
    pub free_blocks: i64,
    pub reusable_blocks: i64,
    pub tail_blocks: i64,
    pub pending_blocks: i64,
    pub struct_pending_blocks: i64,
    pub free_extents: i64,
    pub largest_free_extent: i64,
    pub has_largest: bool,
    pub parts: i32,
    pub rows: i64,
    pub dead_rows: i64,
    pub bytes: i64,
    pub has_buffered: bool,
    pub buffered_rows: i64,
    pub busy_known: bool,
    pub busy: bool,
    pub last_shrink: i64,
    pub shrink_blocked_by: *const c_char,
    pub has_vblocks: bool,
    pub vblocks_left: i64,
    pub has_dir_summary: bool,
    pub l0_open: i32,
    pub l0_sealed: i32,
    pub l1_parts: i32,
    pub granules: i64,
    pub maint_failures: u32,
    pub last_maint_at: i64,
}
