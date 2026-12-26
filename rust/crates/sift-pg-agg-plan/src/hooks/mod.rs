//! The planner's calls into `sift-ffi`, as a typed table registered once at load.

use std::sync::OnceLock;

static HOST: OnceLock<&'static AggPlanHost> = OnceLock::new();

/// Installs the table; later calls keep the first one.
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

/// Declares one group of hooks: its table struct and a forwarding function per entry.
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
        /// # Safety
        /// The contract of the `sift-ffi` function registered under this name.
        pub $($qual)* fn $name($($arg: $ty),*) $(-> $ret)? {
            // SAFETY: forwards the caller's contract to the registered function.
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
mod exec_c;
mod exec_group;
mod exec_unnest;
mod f1;
mod f2;
mod pg_host;
mod pwt;
mod stream;
mod sys;
mod sys_crt;
mod sys_crt_host;
mod sys_crt_osa;
mod sys_csys;
mod sys_maint;
mod sys_root;
mod sys_runtime;
mod sys_shm;
mod sys_shm_agg;
mod sys_shm_agg_exports;
mod table;
mod vector_exec;
mod vector_exec_bounds;
mod vector_exec_sip;
mod vector_exec_vexpr;

pub use acc::*;
pub use acc_group::*;
pub use acc_unnest::*;
pub use agg::*;
pub use bm25::*;
pub use codec::*;
pub use col::*;
pub use exec::*;
pub use exec_agg::*;
pub use exec_c::*;
pub use exec_group::*;
pub use exec_unnest::*;
pub use f1::*;
pub use f2::*;
pub use pg_host::*;
pub use pwt::*;
pub use stream::*;
pub use sys::*;
pub use sys_crt::*;
pub use sys_crt_host::*;
pub use sys_crt_osa::*;
pub use sys_csys::*;
pub use sys_maint::*;
pub use sys_root::*;
pub use sys_runtime::*;
pub use sys_shm::*;
pub use sys_shm_agg::*;
pub use sys_shm_agg_exports::*;
pub use table::*;
pub use vector_exec::*;
pub use vector_exec_bounds::*;
pub use vector_exec_sip::*;
pub use vector_exec_vexpr::*;

/// Every `sift-ffi` function the planner and ILE call.
#[derive(Clone, Copy, Debug)]
pub struct AggPlanHost {
    pub f1: F1Hooks,
    pub f2: F2Hooks,
    pub pg_host: PgHostHooks,
    pub sys: SysHooks,
    pub sys_crt: SysCrtHooks,
    pub sys_crt_host: SysCrtHostHooks,
    pub sys_crt_osa: SysCrtOsaHooks,
    pub sys_csys: SysCsysHooks,
    pub sys_maint: SysMaintHooks,
    pub sys_root: SysRootHooks,
    pub sys_runtime: SysRuntimeHooks,
    pub sys_shm: SysShmHooks,
    pub sys_shm_agg: SysShmAggHooks,
    pub sys_shm_agg_exports: SysShmAggExportsHooks,
}

#[inline]
pub fn pg_op(op: u32, a: u64, b: u64, c: i64) -> Result<u64, sift_host::SiftError> {
    use crate::plan::host::client::{list_length, list_ptr, node_tags, read};
    let p = a as *const _;
    Ok(match (op, c) {
        (1, _) => list_length(p),
        (2, _) => list_ptr(p, c),
        (5, _) => node_tags(p, true).4 as u64,
        (9, _) if a == 0 => 0,
        (9, _) => sift_pg_sys::pg_tag_code(read::node_tag(a) as usize),
        (10, 0) => {
            (read::var_no(a) & 0xffff)
                | ((read::var_attno(a) & 0xffff) << 16)
                | ((read::var_levelsup(a) & 0xffff) << 32)
                | (u64::from(read::var_nulling(a) == 0) << 48)
        }
        (10, 1) => read::var_type(a),
        (10, 2) => read::var_collid(a),
        (11, 0) => read::const_type(a) | (read::const_isnull(a) << 32),
        (11, 1) => {
            let layout = sift_pg_sys::pg_layout();
            let v = read::const_value(a);
            match read::const_type(a) as u32 {
                t if t == layout.int2oid => v as i16 as u64,
                t if t == layout.int4oid => v as i32 as u64,
                _ => v,
            }
        }
        (12 | 13 | 16, 0) => {
            let (id, info) = match op {
                12 => (read::op_no(a), read::op_funcid(a)),
                13 => (read::func_id(a), read::func_retset(a)),
                _ => (read::agg_fnoid(a), read::agg_type(a)),
            };
            id | (info << 32)
        }
        (12, 1) => read::op_args(a),
        (12, 2) => read::op_inputcollid(a),
        (13, 1) => read::func_args(a),
        (13, 2) => read::func_inputcollid(a),
        (13, 3) => read::func_resulttype(a),
        (16, 1) => read::agg_args(a),
        (16, 2) => read::agg_filter(a),
        (18, 0) => read::tle_expr(a),
        (18, 1) => {
            read::tle_resjunk(a)
                | (read::tle_sortgroupref(a) << 1)
                | ((read::tle_resno(a) & 0xffff) << 33)
        }
        (21, 0) => read::query_rtable(a),
        (21, 1) => read::query_target_list(a),
        (21, 4) => read::query_window_clause(a),
        (21, 5) => read::query_distinct_clause(a),
        (21, 6) => read::query_sort_clause(a),
        (21, 7) => read::query_group_clause(a),
        (21, 8) => read::query_limit_count(a),
        (22, 0) => list_ptr(read::query_rtable(a) as *const _, b as i64 - 1),
        (22, 2) => read::rte_relid(a),
        (22, 3) => read::rte_subquery(a),
        _ => return sys_crt_host::pg_op(op, a, b, c),
    })
}
