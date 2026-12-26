//! Aggregate execution's calls into `sift-ffi`, as a typed table registered once at load.

use std::sync::OnceLock;

static HOST: OnceLock<&'static AggExecHost> = OnceLock::new();

/// Installs the table; later calls keep the first one.
pub fn register(host: &'static AggExecHost) {
    HOST.get_or_init(|| host);
}

#[inline]
fn host() -> &'static AggExecHost {
    match HOST.get() {
        Some(host) => host,
        None => unreachable!(
            "`AggExecHost` is registered by `_PG_init` before any executor entry point runs"
        ),
    }
}

/// Declares one group of hooks: its table struct and a forwarding function per entry.
#[doc(hidden)]
#[macro_export]
macro_rules! agg_exec_hooks {
    (
        $group:ident: $table:ident;
        $($(#[$meta:meta])* [$($qual:tt)*] $kind:ident fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*
    ) => {
        #[derive(Clone, Copy, Debug)]
        pub struct $table {
            $($(#[$meta])* pub $name: $($qual)* fn($($ty),*) $(-> $ret)?,)*
        }

        $($crate::agg_exec_hook!($kind [$($qual)*] $group $(#[$meta])* $name($($arg: $ty),*) $(-> $ret)?);)*
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! agg_exec_hook {
    (unsafe [$($qual:tt)*] $group:ident $(#[$meta:meta])* $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $(#[$meta])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        /// # Safety
        /// The contract of the `sift-ffi` function registered under this name.
        pub $($qual)* fn $name($($arg: $ty),*) $(-> $ret)? {
            // SAFETY: forwards the caller's contract to the registered function.
            unsafe { ($crate::host::host().$group.$name)($($arg),*) }
        }
    };
    (safe [$($qual:tt)*] $group:ident $(#[$meta:meta])* $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $(#[$meta])*
        #[inline]
        #[allow(clippy::too_many_arguments)]
        pub $($qual)* fn $name($($arg: $ty),*) $(-> $ret)? {
            ($crate::host::host().$group.$name)($($arg),*)
        }
    };
}

mod agg;
mod f1;
mod f2;
mod ile;
#[cfg(feature = "host-pg")]
mod pg_host;
mod plan_bridge;
mod plan_cost;
mod plan_expr;
mod plan_fuse;
mod plan_group;
mod plan_ir;
mod plan_join;
mod plan_node;
mod plan_order;
mod plan_par;
mod plan_pb;
mod plan_qual;
mod plan_rewrites;
mod plan_s1;
mod plan_scope;
mod plan_spill;
mod plan_star;
mod plan_tail;
mod plan_unnest;
mod sys;

pub use agg::*;
pub use f1::*;
pub use f2::*;
pub use ile::*;
#[cfg(feature = "host-pg")]
pub use pg_host::*;
pub use plan_bridge::*;
pub use plan_cost::*;
pub use plan_expr::*;
pub use plan_fuse::*;
pub use plan_group::*;
pub use plan_ir::*;
pub use plan_join::*;
pub use plan_node::*;
pub use plan_order::*;
pub use plan_par::*;
pub use plan_pb::*;
pub use plan_qual::*;
pub use plan_rewrites::*;
pub use plan_s1::*;
pub use plan_scope::*;
pub use plan_spill::*;
pub use plan_star::*;
pub use plan_tail::*;
pub use plan_unnest::*;
pub use sys::*;

/// Every `sift-ffi` function aggregate execution calls.
#[derive(Clone, Copy, Debug)]
pub struct AggExecHost {
    pub agg: AggHooks,
    pub f1: F1Hooks,
    pub f2: F2Hooks,
    pub ile: IleHooks,
    pub plan_bridge: PlanBridgeHooks,
    pub plan_cost: PlanCostHooks,
    pub plan_expr: PlanExprHooks,
    pub plan_fuse: PlanFuseHooks,
    pub plan_group: PlanGroupHooks,
    pub plan_ir: PlanIrHooks,
    pub plan_join: PlanJoinHooks,
    pub plan_node: PlanNodeHooks,
    pub plan_order: PlanOrderHooks,
    pub plan_par: PlanParHooks,
    pub plan_pb: PlanPbHooks,
    pub plan_qual: PlanQualHooks,
    pub plan_rewrites: PlanRewritesHooks,
    pub plan_s1: PlanS1Hooks,
    pub plan_scope: PlanScopeHooks,
    pub plan_spill: PlanSpillHooks,
    pub plan_star: PlanStarHooks,
    pub plan_tail: PlanTailHooks,
    pub plan_unnest: PlanUnnestHooks,
    pub sys: SysHooks,
}
