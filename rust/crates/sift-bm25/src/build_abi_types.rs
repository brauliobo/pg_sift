//! Pure-Rust C-ABI value structs for BM25 index build descriptors (`#![forbid(unsafe_code)]`).

use core::ffi::c_int;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aSharedInfo {
    pub nparticipants: c_int,
    pub budget: usize,
    pub scan_budget: usize,
    pub resident_budget: usize,
    pub unique_partitions: c_int,
    pub f21: bool,
    pub nworkers_launched: c_int,
    pub reltuples: f64,
    pub indexed: f64,
    pub peak_kb: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aRangesInfo {
    pub seg_gen: c_int,
    pub closed: bool,
    pub nruns: c_int,
    pub nsegs: c_int,
    pub nranges: c_int,
    pub writers: c_int,
    pub stream: bool,
    pub external_fst: bool,
    pub writer_mem: usize,
    pub fst_estimate: u64,
    pub is_worker: bool,
    pub worker_num: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aCScanPlanInfo {
    pub indexoid: u32,
    pub heapoid: u32,
    pub mode: c_int,
    pub k: i64,
    pub late_rows: i64,
    pub gate: f64,
    pub gate_to: f64,
    pub ties: bool,
    pub group_id: c_int,
    pub secure: bool,
    pub nqueries: c_int,
    pub nattrs: c_int,
    pub nsemi: c_int,
    pub nkeys: c_int,
    pub ncols: c_int,
    pub ngcols: c_int,
    pub has_quals: bool,
    pub has_cuts: bool,
    pub has_bitmap: bool,
    pub has_param_attrs: bool,
    pub explain_only: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aColDesc {
    pub kind: c_int,
    pub attno: c_int,
    pub gidx: c_int,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct Bm25aScanStats {
    pub has_plan: bool,
    pub searches: i64,
    pub sb_scanned: i64,
    pub blocks_scored: i64,
    pub blocks_skipped: i64,
    pub candidates: i64,
    pub verified: i64,
    pub heap_checks: i64,
    pub heap_pages: i64,
    pub has_filter: bool,
    pub filter_sbs: i64,
    pub filter_exact: i64,
    pub filter_lossy: i64,
}
