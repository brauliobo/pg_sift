//! Format 2 hot scope execution and unnest engine.
#[cfg(feature = "host-pg")]
pub use sift_pg_f2_scope_maint::{
    call_host_ptr, call_host_val, check_status, cube, err_of, err_of_hint, host, nullable_mut,
    pg_status, pg_try_fn, preagg, status_of,
};
pub use sift_pg_f2_scope_maint::{consts, shared};
#[cfg(feature = "host-pg")]
pub mod scope;
#[cfg(feature = "host-pg")]
mod f2 {
    pub use crate::{consts, cube, scope};
}
#[cfg(feature = "host-pg")]
use sift_pg_base::{abi, c, guard, pg, try_status};
mod host_callbacks;
