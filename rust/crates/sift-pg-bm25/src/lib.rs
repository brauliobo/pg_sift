//! BM25 full-text engine: analysis, postings, ranking, its SIMD kernels and its PostgreSQL C-ABI.

#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::pg;
pub(crate) use sift_pg_base::{c_host, ffi_guard, guard, try_status};

pub mod bm25_host;
pub mod bm25_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_kern_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod bm25_kern_neon;

pub mod abi;
pub mod bitmap_abi;
pub mod consts;
pub use abi::*;
pub use bitmap_abi::*;

pub mod analyze;
pub mod analyze_api;
pub mod analyze_doc;
pub mod bitmap_api;
pub mod blob;
pub mod bmw128;
pub mod caches_api;
pub mod chunk;
pub mod count;
pub mod cursor;
pub mod cursor_list;
pub mod cursor_ops;
pub mod deadkeys;
pub mod dict_api;
pub mod dict_driver;
pub mod dict_read_api;
pub mod eval;
pub mod eval_abi;
pub mod eval_api;
pub mod eval_host_rs;
pub mod fielddl_api;
pub mod fst;
pub mod fst_api;
pub mod host;
pub mod host_ops;
#[cfg(feature = "host-pg")]
pub mod index_access;
pub mod inv;
pub mod inv_api;
pub mod inv_driver;
pub mod iter;
pub mod kernels;
pub mod livebounds_api;
pub mod livebounds_walk;
pub mod liveness;
pub mod livestream;
pub mod merge;
pub mod par_api;
#[cfg(feature = "host-pg")]
pub mod planner_maintenance;
#[cfg(feature = "host-pg")]
pub use {index_access as pg_a, planner_maintenance as pg_b};
#[cfg(feature = "host-pg")]
pub mod pg_build_plan;
#[cfg(feature = "host-pg")]
pub mod pg_cache_api;
#[cfg(feature = "host-pg")]
pub mod pg_doc_api;
#[cfg(feature = "host-pg")]
pub mod pg_helpers;
#[cfg(feature = "host-pg")]
pub mod pg_highlight;
#[cfg(feature = "host-pg")]
pub mod pg_misc_api;
#[cfg(feature = "host-pg")]
pub mod pg_score_fallback;
#[cfg(feature = "host-pg")]
pub mod pg_wbuf;
pub mod phrase_api;
pub mod pos_api;
pub mod pos_driver;
pub mod pos_phrase;
pub mod posblk;
pub mod posblk_api;
pub mod post_stream;
pub mod posting;
pub mod posting_api;
pub mod posting_tf_api;
pub mod postw_api;
pub mod postw_driver;
pub mod prefix;
pub mod prefix_cache;
pub mod query;
pub mod query_api;
pub mod query_match;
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
pub mod status;
pub mod tail;
pub mod toast_decode;
pub mod walk_api;
pub mod walk_driver;
pub mod walk_post;
pub mod walk_verify_api;
pub mod wbind;
pub mod wmemo;
pub mod wmemo_prefix_api;
pub mod writer;
