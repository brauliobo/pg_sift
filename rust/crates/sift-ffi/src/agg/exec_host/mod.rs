//! Builds and registers the `AggExecHost` table of `sift-pg-agg-exec`.

use sift_pg_agg_exec::host::{AggExecHost, register};

mod agg;
mod f1;
mod f2;
mod ile;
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

static HOST: AggExecHost = AggExecHost {
    agg: agg::AGG,
    f1: f1::F1,
    f2: f2::F2,
    ile: ile::ILE,
    pg_host: pg_host::PG_HOST,
    plan_bridge: plan_bridge::PLAN_BRIDGE,
    plan_cost: plan_cost::PLAN_COST,
    plan_expr: plan_expr::PLAN_EXPR,
    plan_fuse: plan_fuse::PLAN_FUSE,
    plan_group: plan_group::PLAN_GROUP,
    plan_ir: plan_ir::PLAN_IR,
    plan_join: plan_join::PLAN_JOIN,
    plan_node: plan_node::PLAN_NODE,
    plan_order: plan_order::PLAN_ORDER,
    plan_par: plan_par::PLAN_PAR,
    plan_pb: plan_pb::PLAN_PB,
    plan_qual: plan_qual::PLAN_QUAL,
    plan_rewrites: plan_rewrites::PLAN_REWRITES,
    plan_s1: plan_s1::PLAN_S1,
    plan_scope: plan_scope::PLAN_SCOPE,
    plan_spill: plan_spill::PLAN_SPILL,
    plan_star: plan_star::PLAN_STAR,
    plan_tail: plan_tail::PLAN_TAIL,
    plan_unnest: plan_unnest::PLAN_UNNEST,
    sys: sys::SYS,
};

/// Registers the table `sift-pg-agg-exec` calls through: engine init and the standalone C harnesses run it.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_agg_exec_install() {
    register(&HOST);
}
