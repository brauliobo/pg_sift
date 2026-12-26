//! Services supplied by the engine at initialization.
#[cfg(feature = "host-pg")]
use core::ffi::c_uint;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use std::sync::OnceLock;
#[cfg(feature = "host-pg")]
mod trampoline;
#[cfg(feature = "host-pg")]
pub use trampoline::{host_try, host_try_unit};
mod agg_types;
pub use agg_types::*;
#[cfg(feature = "host-pg")]
mod f2_types;
#[cfg(feature = "host-pg")]
pub use f2_types::*;
mod f1_types;
pub use f1_types::*;
#[cfg(feature = "host-pg")]
mod cube_types;
#[cfg(feature = "host-pg")]
pub use cube_types::*;
#[cfg(feature = "host-pg")]
mod preagg_types;
#[cfg(feature = "host-pg")]
pub use preagg_types::*;
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub static sift_format_version: c_int;
    pub static sift_format_write_ceiling: c_int;
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_read_stats: SiftPreaggReadStats;
    #[cfg(feature = "testing")]
    pub static mut sift_preagg_refresh_stats: SiftPreaggRefreshStats;
}
#[cfg(feature = "host-pg")]
mod scope_types;
#[cfg(feature = "host-pg")]
pub use scope_types::*;
mod crt_types;
pub use crt_types::*;
mod csys_types;
pub use csys_types::*;
mod maint_types;
pub use maint_types::*;
mod root_types;
pub use root_types::*;
mod shm_types;
pub use shm_types::*;
mod table_types;
pub use table_types::*;
#[cfg(feature = "host-pg")]
mod agg;
#[cfg(feature = "host-pg")]
pub use agg::*;
#[cfg(feature = "host-pg")]
mod am;
#[cfg(feature = "host-pg")]
pub use am::*;
#[cfg(feature = "host-pg")]
mod compress;
#[cfg(feature = "host-pg")]
pub use compress::*;
#[cfg(feature = "host-pg")]
mod f2;
#[cfg(feature = "host-pg")]
pub use f2::*;
#[cfg(feature = "host-pg")]
mod gran;
#[cfg(feature = "host-pg")]
pub use gran::*;
#[cfg(feature = "host-pg")]
mod pg_prim;
#[cfg(feature = "host-pg")]
pub use pg_prim::*;
#[cfg(feature = "host-pg")]
mod f1;
#[cfg(feature = "host-pg")]
pub use f1::*;
#[cfg(feature = "host-pg")]
mod cube;
#[cfg(feature = "host-pg")]
pub use cube::*;
#[cfg(feature = "host-pg")]
mod preagg;
#[cfg(feature = "host-pg")]
pub use preagg::*;
#[cfg(feature = "host-pg")]
mod scope;
#[cfg(feature = "host-pg")]
pub use scope::*;
#[cfg(feature = "host-pg")]
mod crt;
#[cfg(feature = "host-pg")]
pub use crt::*;
#[cfg(feature = "host-pg")]
mod csys;
#[cfg(feature = "host-pg")]
pub use csys::*;
#[cfg(feature = "host-pg")]
mod maint;
#[cfg(feature = "host-pg")]
pub use maint::*;
#[cfg(feature = "host-pg")]
mod root;
#[cfg(feature = "host-pg")]
pub use root::*;
#[cfg(feature = "host-pg")]
mod runtime;
#[cfg(feature = "host-pg")]
pub use runtime::*;
#[cfg(feature = "host-pg")]
mod shm;
#[cfg(feature = "host-pg")]
pub use shm::*;
#[cfg(feature = "host-pg")]
mod table;
#[cfg(feature = "host-pg")]
pub use table::*;
#[allow(missing_debug_implementations)]
#[cfg(feature = "host-pg")]
pub struct F2StorageHost {
    pub agg: AggHost,
    pub am: AmHost,
    pub compress: CompressHost,
    pub f2: F2Host,
    pub gran: GranHost,
    pub pg_prim: PgPrimHost,
    pub f1: F1Host,
    pub cube: CubeHost,
    pub preagg: PreaggHost,
    pub scope: ScopeHost,
    pub crt: CrtHost,
    pub csys: CsysHost,
    pub maint: MaintHost,
    pub root: RootHost,
    pub runtime: RuntimeHost,
    pub shm: ShmHost,
    pub table: TableHost,
}
#[cfg(feature = "host-pg")]
static HOST: OnceLock<&'static F2StorageHost> = OnceLock::new();
#[cfg(feature = "host-pg")]
pub fn register_host(table: &'static F2StorageHost) {
    HOST.get_or_init(|| table);
}
#[cfg(feature = "host-pg")]
fn host() -> &'static F2StorageHost {
    match HOST.get() {
        Some(table) => table,
        None => unreachable!("F2StorageHost must be registered before storage runs"),
    }
}

use crate::consts::*;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_cost::card_stats::{CARD_HIST_BUCKETS, CARD_MAX_PREDS, CARD_MCV_MAX};
#[cfg(feature = "host-pg")]
use sift_f2_scope_store::list_meas::{LIST_MAX, LIST_VAL_BYTES};
#[cfg(feature = "host-pg")]
use sift_f2_wire::synopses::spsy::SIFT_SCOPE_SYNOPSIS_MAX_TOP_KEYS;
pub const SIFT_PREAGG_MAX_SKETCHES: usize = 16;
pub const SIFT_COMB_SHARDS: usize = 16;
pub const SIFT_SCOPE_MEAS_CAP: usize = 128;
mod methods;
pub use methods::CRefreshPolicy;
#[cfg(feature = "host-pg")]
mod scan_types;
#[cfg(feature = "host-pg")]
pub use scan_types::*;
