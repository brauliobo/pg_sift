//! Static library entry points and host registration.

#[cfg(feature = "host-pg")]
use sift_pg_base::pg;
use sift_pg_base::{c_host, ffi_guard};
use sift_pg_f1 as f1;
use sift_pg_runtime as sys;
use sift_pg_table as table;

mod agg;
#[cfg(feature = "host-pg")]
mod agg_core;
pub mod alloc;
mod bm25_host_table;
mod col_host;
mod f1_host_table;
pub mod f2;
#[cfg(feature = "host-pg")]
mod f2_agg_host;
#[cfg(feature = "host-pg")]
mod f2_scope_host;
#[cfg(feature = "host-pg")]
mod f2_storage_host;
#[cfg(feature = "testing")]
pub mod selftest;
mod table_host;
#[cfg(feature = "host-pg")]
pub mod tgv_host;

#[cfg(feature = "host-pg")]
use agg::compat::{
    agg_plan_ffi, agg_plan_pl_rest_ffi, agg_pwt_ffi, agg2_planner_ffi, r3_ajsp_ffi, r3_apv_ffi,
    unnest_pg,
};
#[cfg(feature = "host-pg")]
use sift_pg_agg_plan::{ile, ile as ile_ffi, plan as flip6_planner};
#[cfg(feature = "host-pg")]
use sift_pg_f2_storage::storage::compat::r3_f2_gp_ffi;

#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_register_host() {
    #[cfg(feature = "host-pg")]
    agg::host::install();
    f1_host_table::register();
    bm25_host_table::register();
    #[cfg(feature = "host-pg")]
    f2_scope_host::register();
    #[cfg(feature = "host-pg")]
    f2_agg_host::register();
    table_host::register();
    sift_pg_col::host::register(&col_host::COL_HOST);
    #[cfg(feature = "host-pg")]
    f2_storage_host::register();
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
    ffi_guard!(err, {
        if cpu.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_init: cpu pointer must not be null".to_owned(),
            });
        }
        #[cfg(feature = "host-embed")]
        sift_rs_register_host();
        // SAFETY: the caller supplies a valid CPU snapshot.
        unsafe { sys::sift_rs_cpu_rebind(cpu) };
        Ok(())
    })
}

#[cfg(feature = "host-pg")]
static RUNTIME_HOST: sys::RuntimeHost = sys::RuntimeHost {
    register: sift_rs_register_host,
    abi_version: sift_rs_abi_version,
    init: sift_rs_init,
    install_exec: agg::exec_host::sift_rs_agg_exec_install,
};

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_core_cb(id: u32, a: *mut core::ffi::c_void, b: u64) -> u64 {
    unsafe { sys::crt::catalog_callbacks::core_callback(&RUNTIME_HOST, id, a, b) }
}
