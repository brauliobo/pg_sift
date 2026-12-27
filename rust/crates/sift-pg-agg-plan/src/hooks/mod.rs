use std::sync::OnceLock;
static HOST: OnceLock<&'static AggPlanHost> = OnceLock::new();
pub fn register(host: &'static AggPlanHost) {
    HOST.get_or_init(|| host);
}
#[inline]
fn host() -> &'static AggPlanHost {
    match HOST.get() {
        Some(host) => host,
        None => unreachable!(
            "`AggPlanHost` is registered by `_PG_init` before any planner entry point runs"
        ),
    }
}
#[doc(hidden)]
#[macro_export]
macro_rules! agg_plan_hooks {
    (
        $group:ident: $table:ident;
        $($(#[$meta:meta])* [$($qual:tt)*] $kind:ident fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*
    ) => {
        #[derive(Clone, Copy, Debug)]
        pub struct $table {
            $($(#[$meta])* pub $name: $($qual)* fn($($ty),*) $(-> $ret)?,)*
        }
        $($crate::agg_plan_hook!($kind [$($qual)*] $group $(#[$meta])* $name($($arg: $ty),*) $(-> $ret)?);)*
    };
}
#[doc(hidden)]
#[macro_export]
macro_rules! agg_plan_hook {
    (unsafe [$($qual:tt)*] $group:ident $(#[$meta:meta])* $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $(#[$meta])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub $($qual)* fn $name($($arg: $ty),*) $(-> $ret)? {
            unsafe { ($crate::hooks::host().$group.$name)($($arg),*) }
        }
    };
    (safe [$($qual:tt)*] $group:ident $(#[$meta:meta])* $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $(#[$meta])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub $($qual)* fn $name($($arg: $ty),*) $(-> $ret)? {
            ($crate::hooks::host().$group.$name)($($arg),*)
        }
    };
}
mod acc;
mod acc_group;
mod acc_unnest;
mod agg;
mod bm25;
mod codec;
mod col;
mod exec;
mod exec_agg;
mod exec_group;
mod exec_unnest;
mod exec_window;
mod f1;
mod f2;
mod pg;
mod pwt;
mod stream;
mod sys;
mod table;
mod vector_exec;
mod vector_exec_bounds;
mod vector_exec_sip;
mod vector_exec_vexpr;
pub use crate::hooks::exec_window::*;
pub use crate::hooks::pg::*;
pub use crate::hooks::sys::crt::*;
pub use crate::hooks::sys::crt_host::*;
pub use crate::hooks::sys::crt_osa::*;
pub use crate::hooks::sys::csys::*;
pub use crate::hooks::sys::maint::*;
pub use crate::hooks::sys::root::*;
pub use crate::hooks::sys::runtime::*;
pub use crate::hooks::sys::shm::*;
pub use crate::hooks::sys::shm_agg::*;
pub use crate::hooks::sys::shm_agg_exports::*;
pub use acc::*;
pub use acc_group::*;
pub use acc_unnest::*;
pub use agg::*;
pub use bm25::*;
pub use codec::*;
pub use col::*;
pub use exec::*;
pub use exec_agg::*;
pub use exec_group::*;
pub use exec_unnest::*;
pub use f1::*;
pub use f2::*;
pub use pwt::*;
pub use stream::*;
pub use sys::*;
pub use table::*;
pub use vector_exec::*;
pub use vector_exec_bounds::*;
pub use vector_exec_sip::*;
pub use vector_exec_vexpr::*;
#[derive(Clone, Copy, Debug)]
pub struct AggPlanHost {
    pub f1: F1Hooks,
    pub f2: F2Hooks,
    pub sys_crt: SysCrtHooks,
    pub sys_crt_host: SysCrtHostHooks,
    pub sys_csys: SysCsysHooks,
    pub sys_maint: SysMaintHooks,
    pub sys_root: SysRootHooks,
    pub sys_shm: SysShmHooks,
    pub sys_shm_agg: SysShmAggHooks,
    pub sys_shm_agg_exports: SysShmAggExportsHooks,
}
pub(crate) mod pg_fields;
