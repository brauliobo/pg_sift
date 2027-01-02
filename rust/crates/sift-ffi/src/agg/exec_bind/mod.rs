//! Builds and registers the `AggExecHost` table of `sift-pg-agg-exec`.

use sift_pg_agg_exec::host::{AggExecHost, register};

mod agg;
mod f1;
mod f2;
mod ile;
#[cfg(feature = "host-pg")]
mod pipe_pg;
pub(crate) mod plan;
mod sys;

static HOST: AggExecHost = AggExecHost {
    agg: crate::agg::exec_bind::agg::AGG,
    f1: crate::agg::exec_bind::f1::F1,
    f2: crate::agg::exec_bind::f2::F2,
    ile: crate::agg::exec_bind::ile::ILE,
    #[cfg(feature = "host-pg")]
    pipe_pg: crate::agg::exec_bind::pipe_pg::PIPE_PG,
    #[cfg(not(feature = "host-pg"))]
    pipe_pg: sift_pg_agg_exec::host::PipePgHooks {},
    plan_bridge: crate::agg::exec_bind::plan::bridge::PLAN_BRIDGE,
    plan_cost: crate::agg::exec_bind::plan::cost::PLAN_COST,
    plan_expr: crate::agg::exec_bind::plan::expr::PLAN_EXPR,
    plan_fuse: crate::agg::exec_bind::plan::fuse::PLAN_FUSE,
    plan_group: crate::agg::exec_bind::plan::group::PLAN_GROUP,
    plan_ir: crate::agg::exec_bind::plan::ir::PLAN_IR,
    plan_join: crate::agg::exec_bind::plan::join::PLAN_JOIN,
    plan_node: crate::agg::exec_bind::plan::node::PLAN_NODE,
    plan_order: crate::agg::exec_bind::plan::order::PLAN_ORDER,
    plan_par: crate::agg::exec_bind::plan::par::PLAN_PAR,
    plan_pb: crate::agg::exec_bind::plan::pb::PLAN_PB,
    plan_qual: crate::agg::exec_bind::plan::qual::PLAN_QUAL,
    plan_rewrites: crate::agg::exec_bind::plan::rewrites::PLAN_REWRITES,
    plan_s1: crate::agg::exec_bind::plan::s1::PLAN_S1,
    plan_scope: crate::agg::exec_bind::plan::scope::PLAN_SCOPE,
    plan_spill: crate::agg::exec_bind::plan::spill::PLAN_SPILL,
    plan_star: crate::agg::exec_bind::plan::star::PLAN_STAR,
    plan_tail: crate::agg::exec_bind::plan::tail::PLAN_TAIL,
    plan_unnest: crate::agg::exec_bind::plan::unnest::PLAN_UNNEST,
    sys: crate::agg::exec_bind::sys::SYS,
};

/// Registers the table `sift-pg-agg-exec` calls through: engine init and the standalone C harnesses run it.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_agg_exec_install() {
    register(&HOST);
}
