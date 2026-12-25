//! Portable & PG BM25 engine C-ABI cutover (`sift-bm25` / `sift-ffi`).
//!
//! Compiles under both `host-pg` (PostgreSQL) and `host-embed` (SQLite / MariaDB).
//! Any PostgreSQL-only submodules are strictly gated with `#[cfg(feature = "host-pg")]`.

pub mod count;
pub mod eval;
pub mod eval_abi;
pub mod eval_api;
pub mod eval_host_rs;
pub mod host;
pub mod host_ops;
pub mod iter;
pub mod kernels;
pub mod liveness;
pub mod livestream;
pub mod par_api;
#[cfg(feature = "host-pg")]
pub mod pg_a;
#[cfg(feature = "host-pg")]
pub mod pg_b;
#[cfg(feature = "host-pg")]
pub mod pg_build_plan_ffi;
#[cfg(feature = "host-pg")]
pub mod pg_cache_api;
#[cfg(feature = "host-pg")]
pub mod pg_doc_api;
#[cfg(feature = "host-pg")]
pub mod pg_helpers;
#[cfg(feature = "host-pg")]
pub mod pg_highlight_ffi;
#[cfg(feature = "host-pg")]
pub mod pg_misc_api;
#[cfg(feature = "host-pg")]
pub mod pg_score_fallback_ffi;
#[cfg(feature = "host-pg")]
pub mod pg_wbuf_ffi;
pub mod prefix;
pub mod rank_abi;
pub mod rank_api;
pub mod rank_bounds;
pub mod rank_core;
pub mod rank_host_rs;
pub mod rank_search;
pub mod rank_stream;
pub mod runs;
pub mod seg_abi;
pub mod seg_api;
pub mod seg_live_api;
pub mod segment;
pub(crate) mod status;
pub mod tail;
pub mod toast_decode;
pub mod walk_post_ffi;
pub mod wbind;
pub mod writer;
