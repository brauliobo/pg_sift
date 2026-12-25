#![forbid(unsafe_code)]

//! Format 1 Column Index Access Method & Unified Analytical Engine Bridge (`sift-f1-col`).
//!
//! Preserves 100% of Format 1 functionality & wire formats (minors `3..=55`) with
//! strict compile-time `f1 ⊥ f2` isolation (zero imports of any `sift-f2-*` crate).

pub mod amscan;
pub mod build;
pub mod choices_logic;
pub mod conn;
pub mod engine;
pub mod engine_logic;
pub mod f1_c_logic;
pub mod fold_marks;
pub mod keycols;
pub mod maint;
pub mod maint_pick;
pub mod merge_plan;
pub mod order;
pub mod rowfile_driver;
pub mod sample_sets;
pub mod scan;
mod scan_decode;
pub mod scan_filters;
pub mod scope;
pub mod spool_driver;
pub mod track;
pub mod verify;
pub mod wbuf;
pub mod wbuf_arena;
mod wbuf_read;
pub mod wide_codec;
pub mod wide_num;

/// Helper converting `sift_col_api::ColStore` to `sift_f1_store::enc::ColStore`.
#[inline]
pub const fn to_store_col(store: sift_col_api::ColStore) -> sift_f1_store::enc::ColStore {
    match store {
        sift_col_api::ColStore::Int => sift_f1_store::enc::ColStore::Int,
        sift_col_api::ColStore::F4 | sift_col_api::ColStore::F8 => {
            sift_f1_store::enc::ColStore::Float
        }
        sift_col_api::ColStore::Str => sift_f1_store::enc::ColStore::Str,
        sift_col_api::ColStore::Var => sift_f1_store::enc::ColStore::Var,
    }
}
