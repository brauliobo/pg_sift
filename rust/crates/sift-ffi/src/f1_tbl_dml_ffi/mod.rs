//! Live C-ABI FFI cutover for:
//! - Format 1 core storage (`dirchain`, `freelist`, `space`, `tomb/dv`) via `sift-f1-store`
//! - Scope key stores (`keystore`) via `sift-keystore` and `sift-f1-col`
//! - Format 2 `col_delta` atomic `ElemGroup` folding, watch/head CRC, and CDDIR v2 coverage via `sift-table-f2::col_delta`
//! - Format 2 3-tier lock manager helpers, VM orphan/clear helpers, `vac_order` chunk ordering,
//!   DDL `F2ColMap`, and wide-blob validation via `sift-table-f2`
//! - Format 1 `sift_table` write-buffer `page_rec`, `vers`, `mvcc`, and `maint` helpers via `sift-table-f1`
//!
//! All `extern "C"` entrypoints uphold:
//! - zero `longjmp` through Rust frames (all host allocations use `sift_host_alloc` / `sift_host_free`)
//! - every `unsafe` block carries a `// SAFETY:` justification
//! - zero `mul_add` calls

#[cfg(feature = "host-pg")]
pub mod f1_am_slot;
#[cfg(feature = "host-pg")]
pub mod f1_aux_bulk;
#[cfg(feature = "host-pg")]
pub mod f1_aux_promote;
#[cfg(feature = "host-pg")]
pub mod f1_c_prims;
#[cfg(feature = "host-pg")]
pub mod f1_core_dml;
#[cfg(feature = "host-pg")]
pub mod f1_core_fetch;
#[cfg(feature = "host-pg")]
pub mod f1_core_gscan_ffi;
#[cfg(feature = "host-pg")]
pub mod f1_core_ops;
#[cfg(feature = "host-pg")]
pub mod f1_core_orch;
#[cfg(feature = "host-pg")]
pub mod f1_datum_io;
#[cfg(feature = "host-pg")]
pub mod f1_fetch_ffi;
#[cfg(feature = "host-pg")]
pub mod f1_gcache_ffi;
#[cfg(feature = "host-pg")]
pub mod f1_gscan_exec;
#[cfg(feature = "host-pg")]
pub mod f1_gscan_fetch;
#[cfg(feature = "host-pg")]
pub mod f1_leaf;
#[cfg(feature = "host-pg")]
pub mod f1_load_exec;
#[cfg(feature = "host-pg")]
pub mod f1_load_ring;
#[cfg(feature = "host-pg")]
pub mod f1_maint_orch;
#[cfg(feature = "host-pg")]
pub mod f1_promote_gscan_ffi;
#[cfg(feature = "host-pg")]
pub mod f1_reader_exec;
#[cfg(feature = "host-pg")]
pub mod f1_reader_io;
#[cfg(feature = "host-pg")]
pub mod f1_scan_exec;
#[cfg(feature = "host-pg")]
pub mod f1_scan_ffi;
#[cfg(feature = "host-pg")]
pub mod f1_scan_idx;
#[cfg(feature = "host-pg")]
pub mod f1_scan_io;
#[cfg(feature = "host-pg")]
pub mod f1_scan_orch;
#[cfg(feature = "host-pg")]
pub mod f1_seg_layout;
#[cfg(feature = "host-pg")]
pub mod f1_seg_maint;
#[cfg(feature = "host-pg")]
pub mod f1_stor_direct;
pub mod f1_store_ks;
pub mod f1_table;
pub mod f1_tomb_dv;
#[cfg(feature = "host-pg")]
pub mod f1_vac_copy;
#[cfg(feature = "host-pg")]
pub mod f1_vac_exec;
#[cfg(feature = "host-pg")]
pub mod f1_vac_ffi;
pub mod f2_col_delta;
pub mod f2_fold_group;
pub mod f2_lock_vm_vac;

use core::ffi::c_void;

use sift_abi::{HostMemCtx, SiftErrBuf};

use crate::c_host::sift_host_alloc;

/// Allocates `bytes` (at least 1 byte) in host memory context `cx` (or current context when null)
/// without ever `longjmp`ing across Rust frames.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext` pointer.
#[inline]
pub(crate) unsafe fn host_alloc_in(cx: *mut HostMemCtx, bytes: usize, zero: bool) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    let req = bytes.max(1);
    // SAFETY: `sift_host_alloc` wraps PostgreSQL allocation in `SIFT_HOST_TRY` and never longjmps.
    unsafe { sift_host_alloc(cx, core::ptr::null_mut(), req, 8, zero, &mut eb) }
}
