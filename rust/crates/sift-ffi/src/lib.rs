//! Static library entry points and host registration.

pub use sift_pg_base::{abi, ffi_catch_or, ffi_guard, pg, try_status};
pub use sift_pg_core::{bm25_simd, st_try};
pub use sift_pg_core::{
    codec, codec_policy, kll, kll_wire, shred, shred_dec, shred_simd, sketches,
};

pub mod agg;

#[cfg(feature = "host-pg")]
pub(crate) use agg_core::exec::compat::agg1_exec_ffi;
pub mod agg_core;
pub use agg::exec as agg_exec_f2_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg_core::exec::compat::agg_core_b_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg_core::exec::compat::agg_pwt_ffi;
pub mod alloc;
pub use sift_pg_bm25 as bm25;
pub use table::compat::am_table as am_table_ffi;
mod bm25_host_table;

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

mod col_host;
#[cfg(feature = "host-pg")]
mod f2_agg_host;
#[cfg(feature = "host-pg")]
mod f2_scope_host;
#[cfg(feature = "host-pg")]
mod f2_storage_host;
pub use bm25 as bm25_engine;
pub use sift_pg_base::c_host;
pub(crate) use sift_pg_col as col;
pub(crate) use sift_pg_f1 as f1;
pub use sys::exports::core_runtime;
mod f1_host_table;
pub mod f1_tbl_dml_ffi {
    pub use crate::f2::col_delta_fold_group as f2_fold_group;
    pub use crate::f2::lock_vm_vac as f2_lock_vm_vac;
    pub use crate::table::col_delta_abi as f2_col_delta;
    pub use sift_pg_f1::dml::{store_ks as f1_store_ks, table as f1_table, tomb_dv as f1_tomb_dv};
}
pub(crate) mod f2;
#[cfg(feature = "host-pg")]
pub use agg::exec as flip5_agg_exec;
pub use bm25 as flip1_bm25;
pub mod flip2_f1 {
    pub use sift_pg_f1::core::{
        ctest_run, mirror, misc_state, order_bound, tbl_cost, wide, xstamp,
    };
    pub use sift_pg_f1::pagg::{super_leaf as pagg_super, types as pagg_types};
}
#[cfg(feature = "host-pg")]
pub use f2::agg::compat::f2_source;
#[cfg(feature = "host-pg")]
pub use f2::agg::compat::f2e_f2agg_ffi;
#[cfg(feature = "host-pg")]
pub use f2::manifest::legacy_fsm as f2_fsm_manifest_ffi;
#[cfg(feature = "host-pg")]
pub use f2::scope::legacy_f as f2f_scope_unnest_ffi;
pub use f2::storage as f2_store;
#[cfg(feature = "host-pg")]
pub use f2::storage::compat::derived_compact as f2_derived_compact_ffi;
#[cfg(feature = "host-pg")]
pub use f2::storage::compat::f2d_storage_ffi;
pub use f2::storage::compat::flip3 as flip3_f2_storage;
#[cfg(feature = "host-pg")]
pub use f2::storage::compat::part_l0 as f2_part_l0_ffi;
pub use f2::storage::compat::storage as f2_storage;
pub use sys::exports::flip7_core_root;
#[cfg(feature = "host-pg")]
pub use table::compat::f2 as flip4_table_f2;
pub mod guard;
pub use agg::exec as r3_agv_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg_core::exec::compat::r3_aex_ffi;
pub use col::compat as r3_col_ffi;
#[cfg(feature = "host-pg")]
pub use f2::agg::compat::f2_source as r3_f2as_ffi;
#[cfg(feature = "host-pg")]
pub use f2::storage::compat::pc as r3_f2_pc_ffi;
#[cfg(feature = "host-pg")]
pub use f2::storage::compat::r3_f2_gp_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use ile as ile_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use sift_pg_agg_plan::ile;
pub(crate) use sift_pg_runtime as sys;
pub(crate) use sift_pg_table as table;
#[cfg(feature = "host-pg")]
pub use sys::exports::maint_pg_ffi;
#[cfg(feature = "host-pg")]
pub use sys::exports::r3_core_ffi;
#[cfg(feature = "host-pg")]
pub use sys::exports::r3_csys_ffi;
pub use sys::hll as hll_ffi;
pub use sys::simd as simd_ffi;
#[cfg(feature = "host-pg")]
pub use table::compat::r3_tbl2 as r3_tbl2_ffi;
mod table_host;
pub use sys::exports::tbc_rest_ffi;
pub use table::compat::table_core;
#[cfg(feature = "host-pg")]
pub mod tgv_host;

#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::agg_core_plan as agg2_planner_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::agg_core_plan as flip6_planner;
#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::agg_core_plan as plan_pg_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::agg_plan_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::agg_plan_pl_rest_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::r3_ajsp_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::r3_apv_ffi;
#[cfg(feature = "host-pg")]
pub(crate) use agg::compat::unnest_pg;

#[cfg(feature = "testing")]
pub mod selftest;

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
    guard::install_panic_hook();
    ffi_guard!(err, {
        // SAFETY: caller passes a valid `SiftRsCpu` pointer (or null, checked below).
        let cpu_ref = unsafe { cpu.as_ref() }.ok_or_else(|| SiftError::InvalidParam {
            msg: "sift_rs_init: cpu pointer must not be null".to_owned(),
        })?;
        #[cfg(feature = "host-embed")]
        sift_rs_register_host();
        sift_simd::rebind(cpu_ref);
        shred::rebind_like_simd();
        bm25::rebind_bm25_simd();
        Ok(())
    })
}

#[cfg(feature = "host-pg")]
static RUNTIME_HOST: sift_pg_runtime::RuntimeHost = sift_pg_runtime::RuntimeHost {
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

pub use sys::sift_rs_cpu_rebind;
