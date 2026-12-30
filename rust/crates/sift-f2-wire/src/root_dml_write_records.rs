//! Pure-Rust data records and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

#[derive(Copy, Clone, Default, Debug)]
pub struct VacStatsAccum {
    pub parts_clean_skipped: u64,
    pub parts_sparse_probed: u64,
    pub parts_tid_scanned: u64,
    pub granules_clean_skipped: u64,
    pub granules_tid_scanned: u64,
    pub sparse_hash_probes: u64,
    pub slab_rows_offered: u64,
}

#[derive(Debug)]
pub struct WriteGlobals {
    pub vac: VacStatsAccum,
    pub cic_scope_validating: bool,
    pub cic_scope_deferred_slabs: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CVacStatsOut {
    pub parts_clean_skipped: i64,
    pub parts_sparse_probed: i64,
    pub parts_tid_scanned: i64,
    pub granules_clean_skipped: i64,
    pub granules_tid_scanned: i64,
    pub sparse_hash_probes: i64,
    pub slab_rows_offered: i64,
}
