//! Agg Plan Core, Fuse, Qual, Hybrid, Order & JSONB-Safety Finish FFI (`r3_apc_ffi`).
//!
//! All PostgreSQL-side callbacks that can `ereport(ERROR)` / `siglongjmp` are invoked
//! Strictly through `SIFT_HOST_TRY` C hooks returning `SiftStatus` + `SiftErrBuf`.

pub mod bsort;
pub mod bsort_cursor;
pub mod bsort_merge;
pub mod bsort_sort;
pub mod exists_plan_ffi;
pub mod fuse_api;
pub mod fuse_safety;
pub mod hybrid_core;
pub mod hybrid_exec;
pub mod join_abi;
pub mod jsonb_qual_ffi;
pub mod lateral_plan_ffi;
pub mod order_host;
pub mod plan_core;
pub mod qual_core;
pub mod rank;
pub mod rank_ffi;
pub mod rank_tail;
pub mod s1_hybrid_agg;
pub mod s1_hybrid_exec;
pub mod s1_hybrid_plan;
pub mod s1_hybrid_quals;
pub mod s1_hybrid_semi;
pub mod s1_hybrid_state;
pub mod s1_hybrid_store;
pub mod s1_qual;
pub mod s1_qual_bq;
pub mod s1_qual_contains;
#[cfg(feature = "host-pg")]
pub mod s1_qual_exports;
pub mod s1_qual_jsonb;
