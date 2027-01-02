//! Static library entry points and host registration.

use sift_pg_base::guard::run_ffi;
use sift_pg_f1 as f1;
use sift_pg_runtime as sys;
use sift_pg_table as table;

mod agg;
mod bm25_host_table;
mod col;
#[cfg(any(feature = "host-embed", feature = "testing"))]
mod embed_regex;
#[cfg(feature = "host-pg")]
pub mod entries;
mod f1_host_table;
#[cfg(feature = "host-pg")]
mod f1_jitter;
#[cfg(feature = "host-pg")]
mod f1_store_pg;
pub mod f2;
#[cfg(feature = "host-pg")]
mod f2_agg;
#[cfg(feature = "host-pg")]
mod f2_scope;
#[cfg(feature = "host-pg")]
mod f2_storage;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub mod selftest;
#[cfg(feature = "host-pg")]
mod table_bind;

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_register_host() {
    #[cfg(feature = "host-pg")]
    crate::agg::rt::install();
    f1_host_table::register();
    bm25_host_table::register();
    #[cfg(feature = "host-pg")]
    crate::f2_scope::register();
    #[cfg(feature = "host-pg")]
    crate::f2_agg::register();
    #[cfg(feature = "host-pg")]
    crate::table_bind::register();
    sift_pg_col::host::register(&crate::col::COL_HOST);
    #[cfg(feature = "host-pg")]
    crate::f2_storage::register();
}

use sift_abi::{SIFT_RS_ABI_VERSION, SiftErrBuf, SiftRsCpu, SiftStatus};
use sift_host::SiftError;

/// Returns the compile-time ABI version so the host verifies header parity at load.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_abi_version() -> u32 {
    SIFT_RS_ABI_VERSION
}

/// One-time single-threaded initialization called from `_PG_init()` / `engine_init()`.
///
/// Must stay strictly fork-safe: installs the panic hook and snapshots CPU
/// capabilities, spawning zero threads and touching no host catalogs.
///
/// # Safety
/// `cpu` must be null or point to a valid `SiftRsCpu`; `err` must be null or
/// point to a valid writable `SiftErrBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_init(cpu: *const SiftRsCpu, err: *mut SiftErrBuf) -> SiftStatus {
    sift_pg_base::guard::install_panic_hook();
    let f = || {
        if cpu.is_null() {
            return Err(SiftError::invalid("sift_rs_init: cpu pointer must not be null"));
        }
        #[cfg(feature = "host-embed")]
        sift_rs_register_host();
        // SAFETY: the caller supplies a valid CPU snapshot.
        unsafe { sys::sift_rs_cpu_rebind(cpu) };
        Ok(())
    };
    // SAFETY: caller upholds `err` contract.
    unsafe { run_ffi(err, f) }
}

#[cfg(feature = "host-pg")]
static RUNTIME_HOST: sys::RuntimeHost = sys::RuntimeHost {
    register: sift_rs_register_host,
    abi_version: sift_rs_abi_version,
    init: sift_rs_init,
    install_exec: crate::agg::exec_bind::sift_rs_agg_exec_install,
    install_projection_scan: crate::f2::agg::proj::sort_open::plan::install,
    install_f2_agg_format: || {
        sift_pg_runtime::crt::host::store::sift_store_ops_register(unsafe {
            (&raw const crate::f2::agg::ops_vtables::sift_f2_store_ops)
                .cast::<sift_pg_runtime::csys::store::CStoreOps>()
                .as_ref()
        });
        crate::f2::agg::ops_vtables::register_scope_plan_methods();
    },
};

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_core_cb(id: u32, a: *mut core::ffi::c_void, b: u64) -> u64 {
    unsafe { sys::crt::catalog_callbacks::core_callback(&RUNTIME_HOST, id, a.cast(), b) }
}
