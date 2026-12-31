//! Parallel DSM execution protocol and worker state machines (`par/`).
//!
//! Covers all 4 strategies (`TwoStage`, `RadixGrouped`, `RadixUngroupedDist`, `Rows`),
//! zero-pointer `#[repr(C)]` DSM layout, partitioned radix exchange, parallel star-lookup
//! publishing, and parallel window partitioning.

pub mod chunk_pool;
pub mod derive;
pub mod dsm;
pub mod exec;
pub mod kept_rows;
pub mod radix_buf;
pub mod threads_pack;
pub mod win_slots;
