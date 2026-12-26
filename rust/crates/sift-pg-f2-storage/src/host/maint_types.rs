use super::*;

/// Prefix of PG `IndexBulkDeleteResult` (`access/genam.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIndexBulkDeleteResult {
    pub num_pages: u32,
    pub estimated_count: bool,
    pub _pad: [u8; 3],
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
    pub pages_newly_deleted: u32,
    pub pages_deleted: u32,
    pub pages_free: u32,
}

/// Prefix of PG `IndexVacuumInfo` (`access/genam.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CIndexVacuumInfo {
    pub index: *mut c_void,
    pub heaprel: *mut c_void,
    pub analyze_only: bool,
    pub report_progress: bool,
    pub estimated_count: bool,
    pub _pad: u8,
    pub message_level: c_int,
    pub _tail: [u8; 16],
}
