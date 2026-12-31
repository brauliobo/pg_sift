//! `sift-pg-base`: the PostgreSQL C-ABI foundation shared by the `sift-pg-*` crates.
//!
//! - [`abi`]: PostgreSQL and Sift `#[repr(C)]` mirrors and constants.
//! - [`pg`]: server leaf declarations, `MemoryContext` helpers and `SIFT_HOST_TRY` wrappers.
//! - [`cpu`]: the SIMD dispatch registry the kernel tables rebind from.
//! - [`c_host`]: the `sift_host_*` adapter implementing `sift_host::Host`.
extern crate self as sift_pg_base;
pub use sift_pg_sys as sys;
pub mod abi;
pub mod backend_cell;
pub mod c;
pub mod callback;
pub mod colz;
pub mod cpu;
pub mod cstr;
pub mod fault;
pub mod guard;
pub mod hash;
mod host_table;
pub mod kept;
pub use host_table::host_unregistered;
mod leaf_calls;
pub mod per_worker;
pub mod pg;
pub mod read_page;
pub mod string_info;
pub mod view;
pub mod zero;
pub use view::{BorrowedView, opt_mut, opt_ref, require_mut, require_ref, slice_i32, slice_i32_mut};
#[repr(transparent)]
#[derive(Debug)]
pub struct FnTable<const N: usize>(pub [*const (); N]);
// SAFETY: `FnTable` holds only immutable static function pointers exported to C.
unsafe impl<const N: usize> Sync for FnTable<N> {}

unsafe extern "C" {
    pub fn palloc(size: usize) -> *mut core::ffi::c_void;
}
