use std::sync::OnceLock;
static HOST: OnceLock<&'static AggExecHost> = OnceLock::new();
pub fn register(host: &'static AggExecHost) {
    HOST.get_or_init(|| host);
}
#[inline]
fn host() -> &'static AggExecHost {
    match HOST.get() {
        Some(host) => host,
        None => sift_pg_base::host_unregistered("AggExecHost"),
    }
}
#[doc(hidden)]
#[macro_export]
macro_rules! agg_exec_hooks {
    (
        $group:ident: $table:ident;
        $($(#[$meta:meta])* [$($qual:tt)*] $kind:ident fn $name:ident $(<$lt:lifetime>)? ($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)*
    ) => {
        #[derive(Clone, Copy, Debug)]
        pub struct $table {
            $($(#[$meta])* pub $name: $(for<$lt>)? $($qual)* fn($($ty),*) $(-> $ret)?,)*
        }
        $($crate::agg_exec_hook!($kind [$($qual)*] $group $(#[$meta])* $name $(<$lt>)? ($($arg: $ty),*) $(-> $ret)?);)*
    };
}
#[doc(hidden)]
#[macro_export]
macro_rules! agg_exec_hook {
    (unsafe [$($qual:tt)*] $group:ident $(#[$meta:meta])* $name:ident $(<$lt:lifetime>)? ($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $(#[$meta])*
        #[inline]
        pub $($qual)* fn $name $(<$lt>)? ($($arg: $ty),*) $(-> $ret)? {
            unsafe { ($crate::host::host().$group.$name)($($arg),*) }
        }
    };
    (safe [$($qual:tt)*] $group:ident $(#[$meta:meta])* $name:ident $(<$lt:lifetime>)? ($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $(#[$meta])*
        #[inline]
        pub $($qual)* fn $name $(<$lt>)? ($($arg: $ty),*) $(-> $ret)? {
            ($crate::host::host().$group.$name)($($arg),*)
        }
    };
    (safe_raw [$($qual:tt)*] $group:ident $(#[$meta:meta])* $name:ident $(<$lt:lifetime>)? ($($arg:ident: $ty:ty),*) $(-> $ret:ty)?) => {
        $(#[$meta])*
        #[inline]
        pub fn $name $(<$lt>)? ($($arg: $ty),*) $(-> $ret)? {
            unsafe { ($crate::host::host().$group.$name)($($arg),*) }
        }
    };
}
#[doc(hidden)]
#[macro_export]
macro_rules! pg_safe_fns {
    ($($(#[$meta:meta])* $vis:vis $name:ident$(<$($lt:lifetime),* $(,)?>)?($($params:tt)*) $(-> $ret:ty)? => $body:expr;)*) => {$(
        $(#[$meta])*
        #[allow(unused_unsafe, unused_braces)]
        $vis fn $name$(<$($lt),*>)?($($params)*) $(-> $ret)? {
            unsafe { $body }
        }
    )*};
}
mod agg;
mod f1;
mod f2;
mod ile;
#[cfg(feature = "host-pg")]
mod pg;
pub(crate) mod plan;
mod sys;
#[cfg(feature = "host-pg")]
pub use crate::host::pg::*;
pub use crate::host::plan::bridge::*;
pub use crate::host::plan::cost::*;
pub use crate::host::plan::expr::*;
pub use crate::host::plan::fuse::*;
pub use crate::host::plan::group::*;
pub use crate::host::plan::ir::*;
pub use crate::host::plan::join::*;
pub use crate::host::plan::node::*;
pub use crate::host::plan::order::*;
pub use crate::host::plan::par::*;
pub use crate::host::plan::pb::*;
pub use crate::host::plan::qual::*;
pub use crate::host::plan::rewrites::*;
pub use crate::host::plan::s1::*;
pub use crate::host::plan::scope::*;
pub use crate::host::plan::spill::*;
pub use crate::host::plan::star::*;
pub use crate::host::plan::tail::*;
pub use crate::host::plan::unnest::*;
pub use agg::*;
pub use f1::*;
pub use f2::*;
pub use ile::*;
pub use sys::*;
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
