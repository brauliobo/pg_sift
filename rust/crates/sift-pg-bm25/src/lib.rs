//! BM25 full-text engine: analysis, postings, ranking, its SIMD kernels and its PostgreSQL C-ABI.
/// Runs a guarded PostgreSQL call block, turning any PG `ereport(ERROR)` into a `PgError`.
#[cfg(feature = "host-pg")]
macro_rules! pg_guard {
    ($($body:tt)*) => {
        sift_pg_base::pg::guard(|| {
            #[allow(unused_unsafe)]
            unsafe { $($body)* }
        })
    };
}
#[cfg(feature = "host-pg")]
pub(crate) use pg_guard;
/// Runs a `host_try`-guarded block returning `Result<T, SiftError>`.
macro_rules! bm25_try {
    ($($body:tt)*) => {
        $crate::dispatch::host_try(|| unsafe { $($body)* })
    };
}
pub(crate) use bm25_try;
/// Runs an FFI-guarded body inside `sift_pg_base::ffi_guard!` with an `unsafe` block.
#[cfg(feature = "host-pg")]
macro_rules! bm25_ffi {
    ($err:expr, { $($body:tt)* }) => {
        sift_pg_base::ffi_guard!($err, { unsafe { $($body)* } })
    };
    ($err:expr, $($body:tt)*) => {
        sift_pg_base::ffi_guard!($err, { unsafe { $($body)* } })
    };
}
#[cfg(feature = "host-pg")]
pub(crate) use bm25_ffi;
/// Runs a `pg_call` entry with an `unsafe` body.
#[cfg(feature = "host-pg")]
macro_rules! bm25_pg_call {
    ($rel:expr, { $($body:tt)* }) => {
        $crate::index_access::pg_call($rel, || unsafe { $($body)* })
    };
    ($rel:expr, $($body:tt)*) => {
        $crate::index_access::pg_call($rel, || unsafe { $($body)* })
    };
}
#[cfg(feature = "host-pg")]
pub(crate) use bm25_pg_call;
/// Runs `host::call_host` with an `unsafe` closure body.
macro_rules! bm25_call_host {
    ($eb:ident, { $($body:tt)* }) => {
        $crate::host::call_host(|$eb| unsafe { $($body)* })
    };
    ($eb:ident, $($body:tt)*) => {
        $crate::host::call_host(|$eb| unsafe { $($body)* })
    };
}
pub(crate) use bm25_call_host;
/// Runs `host::unwrap_or_raise` on an `unsafe` expression.
macro_rules! bm25_unwrap {
    ($($body:tt)*) => {
        $crate::host::unwrap_or_raise({
            #[allow(unused_unsafe)]
            unsafe { $($body)* }
        })
    };
}
pub(crate) use bm25_unwrap;
/// Declares one or more `unsafe extern "C"` FFI entrypoints whose bodies run inside a single `unsafe` block.
macro_rules! bm25_c_api {
    ($(
        $(#[$meta:meta])*
        $vis:vis unsafe extern "C" fn $name:ident $(<$($lt:lifetime),+ $(,)?>)? ($($arg:ident : $ty:ty),* $(,)?) $(-> $ret:ty)? {
            $($body:tt)*
        }
    )+) => {$(
        $(#[$meta])*
        $vis unsafe extern "C" fn $name $(<$($lt),+>)? ($($arg: $ty),*) $(-> $ret)? {
            unsafe { $($body)* }
        }
    )+};
}
pub(crate) use bm25_c_api;
/// Declares safe functions whose bodies run inside a single `unsafe` block (for internal FFI/ABI helpers).
macro_rules! pg_safe_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis fn $name:ident $(<$($lt:lifetime),* $(,)? $($ty:ident $(: $bound:path)?),* $(,)?>)? ($($arg:tt)*) $(-> $ret:ty)? {
            $($body:tt)*
        }
    )+) => {$(
        $(#[$meta])*
        $vis fn $name $(<$($lt,)* $($ty $(: $bound)?,)*>)? ($($arg)*) $(-> $ret)? {
            #[allow(unused_unsafe)]
            unsafe { $($body)* }
        }
    )+};
}
pub(crate) use pg_safe_fns;
/// Declares safe inherent methods whose bodies run inside a single `unsafe` block.
macro_rules! pg_safe_methods {
    ($(
        $(#[$meta:meta])*
        $vis:vis fn $name:ident $(<$($lt:lifetime),* $(,)? $($ty:ident $(: $bound:path)?),* $(,)?>)? ($($arg:tt)*) $(-> $ret:ty)? {
            $($body:tt)*
        }
    )+) => {$(
        $(#[$meta])*
        $vis fn $name $(<$($lt,)* $($ty $(: $bound)?,)*>)? ($($arg)*) $(-> $ret)? {
            unsafe { $($body)* }
        }
    )+};
}
pub(crate) use pg_safe_methods;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_base::pg;
pub(crate) use sift_pg_base::{c, guard};
pub mod abi;
pub mod bitmap_abi;
pub mod bm25;
pub mod bm25_kern;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_kern_avx2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod bm25_kern_avx512;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
mod bm25_kern_neon;
pub mod consts;
pub mod dispatch;
pub mod entry;
pub mod eval_direct;
pub mod rank;
pub mod rank_direct;
mod record;
pub use abi::*;
pub use bitmap_abi::*;
pub use terms::SiftTermFreq;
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
pub mod dict;
pub mod dict_api;
pub mod eval;
pub mod eval_abi;
pub mod eval_api;
pub mod fielddl_api;
pub mod fst_api;
#[cfg(feature = "codec-harness")]
#[path = "../tests/codec/mod.rs"]
mod harness;
pub mod host;
#[cfg(feature = "host-pg")]
pub mod index_access;
pub mod inv;
#[cfg(feature = "host-pg")]
mod inv_api;
pub mod iter;
pub mod kernels;
pub mod livebounds_api;
pub mod livebounds_walk;
pub mod liveness;
pub mod livestream;
pub(crate) mod lru_cache;
pub mod matcher;
pub mod merge;
pub mod parallel;
#[cfg(feature = "host-pg")]
pub mod pg_am;
#[cfg(feature = "host-pg")]
pub mod planner_maintenance;
#[cfg(feature = "host-pg")]
pub use {index_access as pg_a, planner_maintenance as pg_b};
mod host_callbacks;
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
pub mod rank_search;
pub mod rank_stream;
pub mod runs;
pub mod seg_abi;
pub mod seg_api;
pub mod seg_live_api;
pub mod segment;
pub(crate) mod stream;
pub mod tail;
pub mod terms;
#[cfg(feature = "host-pg")]
mod text_index;
pub mod views;
pub mod walk_api;
pub mod walk_verify_api;
pub mod wbind;
pub mod wmemo;
pub mod wmemo_prefix_api;
#[cfg(feature = "host-pg")]
mod write;
pub mod writer;
