//! PostgreSQL runtime, maintenance, shared memory and SIMD dispatch.
use sift_abi::SiftRsCpu;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg;
use sift_pg_base::{abi, c, guard};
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
    pub init: unsafe extern "C" fn(*const SiftRsCpu, *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
    pub install_exec: extern "C" fn(),
    pub install_projection_scan: fn() -> Result<(), sift_pg_base::pg::PgError>,
    pub install_f2_agg_format: fn(),
}
pub use sift_pg_core::sys::common;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub mod crt;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub mod csys;
pub mod exports;
pub use sift_pg_core::sys::hll;
#[cfg(feature = "host-pg")]
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub mod maint;
pub mod root;
#[cfg_attr(not(feature = "host-pg"), allow(dead_code))]
pub mod runtime;
pub mod shm;
#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub static sift_agg_par_min_rows: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(80000);
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod test;
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cpu_rebind(cpu: *const SiftRsCpu) {
    if let Some(cpu_ref) = unsafe { cpu.as_ref() } {
        sift_simd::rebind(cpu_ref);
        shred::rebind_like_simd();
        bm25::rebind_bm25_simd();
    }
}
#[cfg(feature = "host-pg")]
mod host_callbacks;

#[inline]
fn ffi_ptr<T, U>(ptr: *const T) -> *mut U {
    ptr.cast::<U>().cast_mut()
}
