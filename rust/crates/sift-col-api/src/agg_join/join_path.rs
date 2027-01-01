//! Join classification and cost estimates.
use crate::agg_join::host::GJ_ANTI;
use crate::agg_join::host::GJ_INNER;
use crate::agg_join::host::GJ_LEFT;
use crate::agg_join::host::GJ_SEMI;
use crate::agg_join::host::PG_JOIN_ANTI;
use crate::agg_join::host::PG_JOIN_FULL;
use crate::agg_join::host::PG_JOIN_INNER;
use crate::agg_join::host::PG_JOIN_LEFT;
use crate::agg_join::host::PG_JOIN_SEMI;
use crate::agg_join::host::PIPE_MAX_COLS;
use crate::agg_join::host::SSJ_ANTI;
use crate::agg_join::host::SSJ_FULL;
use crate::agg_join::host::SSJ_INNER;
use crate::agg_join::host::SSJ_LEFT;
use crate::agg_join::host::SSJ_OTHER;
use crate::agg_join::host::SSJ_RIGHT;
use crate::agg_join::host::SSJ_SEMI;
use crate::agg_join::host::{PG_JOIN_RIGHT, PG_JOIN_RIGHT_ANTI};
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_abi::pg::TEXTOID;
use sift_abi::pg::VARCHAROID;

#[inline]
pub const fn shape_type(jt: i32) -> u32 {
    match jt {
        PG_JOIN_INNER => SSJ_INNER,
        PG_JOIN_LEFT => SSJ_LEFT,
        PG_JOIN_RIGHT => SSJ_RIGHT,
        PG_JOIN_SEMI => SSJ_SEMI,
        PG_JOIN_ANTI => SSJ_ANTI,
        PG_JOIN_FULL => SSJ_FULL,
        _ => SSJ_OTHER,
    }
}

#[inline]
pub const fn key_family(t: u32) -> u32 {
    match t {
        INT2OID | INT4OID => INT8OID,
        FLOAT4OID => FLOAT8OID,
        VARCHAROID => TEXTOID,
        _ => t,
    }
}

#[inline]
pub const fn is_outer_join(jt: i32) -> bool {
    matches!(jt, PG_JOIN_LEFT | PG_JOIN_FULL | PG_JOIN_RIGHT | PG_JOIN_ANTI | PG_JOIN_RIGHT_ANTI)
}

#[derive(Clone, Copy, Debug)]
pub struct JoinPathCostIn {
    pub build_bytes: f64,
    pub hash_mem_bytes: u64,
    pub nparts: f64,
    pub probe_bytes: f64,
    pub blcksz: f64,
    pub seq_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub disable_cost: f64,
    pub nequi: i32,
    pub vec_child: bool,
    pub dis_hj: bool,
    pub op_startup: f64,
    pub op_total: f64,
    pub op_rows: f64,
    pub ip_total: f64,
    pub ip_rows: f64,
    pub out_rows: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct JoinPathCostOut {
    pub startup: f64,
    pub total: f64,
}

pub fn compute_join_path_costs(c: &JoinPathCostIn) -> JoinPathCostOut {
    let half_mem = (c.hash_mem_bytes / 2) as f64;
    let spilled = if c.build_bytes > half_mem { 1.0 - 1.0 / c.nparts } else { 0.0 };
    let spill_build = c.seq_page_cost * spilled * (c.build_bytes / c.blcksz);
    let spill_probe = c.seq_page_cost * spilled * (c.probe_bytes / c.blcksz);
    let cpu_f = if c.vec_child || spilled > 0.0 { 0.65 } else { 2.5 };
    let dis = if c.dis_hj { c.disable_cost } else { 0.0 };
    let key_cost = c.cpu_tuple_cost * cpu_f + c.cpu_operator_cost * (c.nequi as f64);
    let startup = dis + c.op_startup + c.ip_total + key_cost * c.ip_rows + spill_build;
    let total = startup
        + (c.op_total - c.op_startup)
        + key_cost * c.op_rows
        + c.cpu_tuple_cost * cpu_f * c.out_rows
        + spill_build
        + 2.0 * spill_probe;
    JoinPathCostOut { startup, total }
}

pub const fn supported_shape(shape: u32) -> bool {
    shape != SSJ_OTHER
}
pub const fn parallel_kind(kind: u32) -> bool {
    matches!(kind, GJ_INNER | GJ_LEFT | GJ_SEMI | GJ_ANTI)
}
pub const fn outputs_inner(kind: u32) -> bool {
    !matches!(kind, GJ_SEMI | GJ_ANTI)
}
pub fn targets_fit(columns: [usize; 3]) -> bool {
    columns.into_iter().all(|n| n <= PIPE_MAX_COLS)
}
