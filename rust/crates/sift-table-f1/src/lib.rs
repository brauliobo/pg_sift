#![forbid(unsafe_code)]

//! Format 1 `sift_table` Table Access Method (`sift-table-f1`).
//!
//! 100% Format 1 on-disk wire parity with strict compile-time format isolation and
//! `#![forbid(unsafe_code)]`:
//! - [`am`]: Per-relation state (`F1TableRel`), lazy init, DML (`insert`,
//!   `speculative_insert`, `multi_insert`, `delete`, `update`, `lock_tuple`).
//! - [`wbuf`]: `DLTA` (`0x444C5441`) write buffers, `SiftTblPageHdr`, `SiftTblRec`,
//!   inline vs `OVFDATA`/`TAIL` wide rows (minor `WIDE_ROWS = 11`, up to 1 GiB).
//! - [`mvcc`]: Full PG snapshot visibility, HOT chain skip (`hops` cache),
//!   unfrozen column-group version summaries (`F1TblVers` / `COLV`).
//! - [`scan`]: Sequential, parallel, TID-range, bitmap, `TABLESAMPLE`, index fetch,
//!   lazy `F1TupleSlot`, `ANALYZE` reservoir sampling, index build range scan.
//! - [`gscan`]: Column group layout, forward/backward `F1GroupScan`, per-vblock
//!   fetch cache, `SiftAgg` feed, and `SIFT_SEG_NET` net pre-aggregates.
//! - [`load`]: Direct-to-group bulk load (`COPY`/`CTAS`/`REFRESH MV`) &
//!   `VACUUM FULL`/`CLUSTER` rewrite.
//! - [`maint`]: `VACUUM`, inline/async promote, group freeze & merge, auto-defrag
//!   policy, and `verify_f1_table` (`sift.check`).
//! - [`reader`]: `F1TableReader` (`SiftF1ReaderOps` + `ColSource`) feeding
//!   `sift-f1-col::engine`.
//! - [`options`]: All 17 per-table F1 options, `key_order` drift check, planner
//!   cost model, and diagnostic inspection views.

pub mod am;
mod am_dml;
pub mod core_gscan_engine;
pub mod gcache_engine;
pub mod gscan;
mod inspect;
pub mod load;
pub mod maint;
mod maint_verify;
pub mod mvcc;
pub mod options;
pub mod promote_gscan_engine;
pub mod reader;
pub mod relcache;
pub mod scan;
pub mod scan_engine;
pub mod vac_engine;
pub mod wbuf;

pub use am::{F1TableRel, LockWaitPolicy, TmFailureData, TmResult, TuUpdateIndexes};
pub use gscan::{F1GroupFetchCache, F1GroupRowRef, F1GroupScan};
pub use load::{BulkTableFlags, F1BulkLoader, F1BulkRewrite, check_bulk_refusal};
pub use maint::{
    AutoDefragDecision, F1TableVerifyReport, F1VacuumReport, auto_defrag_decide, freeze_groups,
    merge_step, promote_sealed, settle, vacuum_table, verify_f1_table,
};
pub use mvcc::{
    DelState, F1DelInfo, F1RowVer, F1Snapshot, F1TblVers, F1XidOracle, F1XidState, HotHopsCache,
    TxLogOracle, VerState, VerSum,
};
pub use options::{
    F1CostCol, F1CostModel, F1KeyState, F1LayoutInfo, F1OptId, F1SegmentInfo, F1SpaceInfo,
    F1TableOptions, check_key_order, compute_key_state, inspect_layouts, inspect_segments,
    inspect_space,
};
pub use reader::{F1TableReader, SiftF1ReaderOps};
pub use scan::{
    BitmapBlockEntry, F1AnalyzeResult, F1BitmapScan, F1FetchOutcome, F1IndexFetch,
    F1ParallelScanState, F1TableScan, F1TupleSlot, SampleMethod, ScanDirection, analyze_sample,
    index_build_range_scan, sample_scan,
};
