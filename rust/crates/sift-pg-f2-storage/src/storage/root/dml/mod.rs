//! Format 2 root DML, tracking, validation heap probe, and bulk delete/vacuum
//! (replaces `src/host_pg/f2_root_pg_{heap_probe,track,write}.c`).

mod bulkdel;
pub mod heap_probe;
mod prims;
pub mod track;
pub mod track_host;
pub(crate) mod track_prims;
pub mod write;
mod write_host;
