//! PostgreSQL runtime, maintenance, shared memory and SIMD dispatch.

#[cfg(feature = "host-pg")]
#[macro_use]
extern crate sift_pg_core;

use sift_abi::SiftRsCpu;
use sift_pg_base::{abi, c_host};
use sift_pg_base::guard;
#[cfg(feature = "host-pg")]
use sift_pg_base::{pg, try_status};
use sift_pg_bm25 as bm25;
#[cfg(feature = "host-pg")]
use sift_pg_col as col;
#[cfg(feature = "host-pg")]
use sift_pg_core::sketches;
use sift_pg_core::{codec_policy, shred};
#[cfg(feature = "host-pg")]
use sift_pg_f1 as f1;
#[cfg(feature = "host-pg")]
use sift_pg_table as table;

#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct RuntimeHost {
    pub register: extern "C" fn(),
    pub abi_version: extern "C" fn() -> u32,
    pub init:
        unsafe extern "C" fn(*const SiftRsCpu, *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
    pub install_exec: extern "C" fn(),
}

pub use sift_pg_core::sys::common;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code, unused_imports))]
pub mod crt;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code, unused_imports))]
pub mod csys;
pub mod exports;
pub use sift_pg_core::sys::hll;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code, unused_imports))]
pub mod maint;
pub mod root;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
pub mod runtime;
pub mod shm;
pub mod simd;

/// Updates Rust's SIMD dispatch snapshot whenever `sift.simd` changes.
///
/// # Safety
/// `cpu` must be null or point to a valid `SiftRsCpu`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cpu_rebind(cpu: *const SiftRsCpu) {
    // SAFETY: caller passes a valid `SiftRsCpu` pointer (or null, ignored).
    if let Some(cpu_ref) = unsafe { cpu.as_ref() } {
        sift_simd::rebind(cpu_ref);
        shred::rebind_like_simd();
        bm25::rebind_bm25_simd();
    }
}
