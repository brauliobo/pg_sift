//! Public module paths exported by the static library.

pub mod core_runtime {
    pub use crate::runtime::arena as arena_ffi;
    pub use crate::runtime::codec as codec_bridge_ffi;
    pub use crate::runtime::cpu_api;
    pub use crate::runtime::maint::pick;
    pub use crate::runtime::maint::pick_admit;
    pub use crate::runtime::maint::policy;
    pub use crate::runtime::maint::reap;
    pub use crate::runtime::maint::sched;
    pub use crate::runtime::pacer;
    pub use crate::runtime::qset;
    pub use crate::runtime::quarantine;
    pub use crate::runtime::shm_budget;
    pub use crate::runtime::shm_morsel;
    pub use crate::runtime::shm_par;
    pub use crate::runtime::spool as spool_ffi;
}

#[cfg(feature = "host-pg")]
pub mod maint_pg_ffi {
    pub use crate::maint::*;
}

pub mod tbc_rest_ffi {
    #[cfg(feature = "host-pg")]
    pub use crate::shm::{agg_join as agg_join_ffi, *};
}
