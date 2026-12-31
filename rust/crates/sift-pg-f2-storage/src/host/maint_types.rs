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
