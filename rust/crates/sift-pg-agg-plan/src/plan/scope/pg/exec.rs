#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use sift_pg_base::pg::borrow::PgRef;

use crate::plan::host::{pg, snapshot};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn eval_switch(a: NodeOpt<'_>, context: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let v = pg::eval_switch(a.as_ptr(), context.as_ptr())?;
    Ok((v.value, v.is_null, v.ty))
}
pub fn route_callback(context: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::on_reset(context.as_ptr(), pg::route_callback()?, context.as_ptr())?;
    Ok(())
}
pub fn slot_attr(a: NodeOpt<'_>, value0: u64) -> Result<(u64, u64), SiftError> {
    let ap = pg::slot_attr(a.as_ptr(), value0 as i64)?;
    Ok((ap.value, ap.is_null))
}
pub fn planner_limits() -> Result<(u64, u64, u64, u64), SiftError> {
    let settings = snapshot::planner_settings();
    let fl = settings.flags;
    let pg_ver = settings.version & 0xFFFF_FFFF;
    let wm = settings.work_mem as u64;
    let mpw = settings.max_workers as u64;
    let g2 = snapshot::plan_limits();
    let rme = g2.memo_entries;
    let g3 = snapshot::planner_constants();
    let juo = g3.encoding & 0xFFFF;
    let bits = ((fl >> 2) & 1)
        | ((fl & 1) << 1)
        | (((fl >> 6) & 1) << 2)
        | (((fl >> 1) & 1) << 3)
        | (((fl >> 3) & 1) << 4)
        | (((fl >> 4) & 1) << 5)
        | (((fl >> 5) & 1) << 6)
        | (((fl >> 7) & 1) << 7)
        | (u64::from(pg_ver >= 190_000) << 8)
        | (juo << 16);
    Ok((bits, wm, mpw, rme))
}
pub fn scan_costs() -> Result<(u64, u64, u64, u64), SiftError> {
    let settings = snapshot::planner_settings();
    Ok((
        settings.operator_cost.to_bits(),
        settings.tuple_cost.to_bits(),
        settings.index_cost.to_bits(),
        settings.seq_cost.to_bits(),
    ))
}
pub fn setup_costs() -> Result<(u64, u64, u64, u64), SiftError> {
    let settings = snapshot::planner_settings();
    let rpc = settings.random_cost.to_bits();
    let psc = settings.setup_cost.to_bits();
    let csb = settings.cache_bytes;
    let g2 = snapshot::plan_limits();
    Ok((rpc, psc, g2.scope_members, csb))
}
pub fn slot_desc(slot: &sift_abi::HostSlot) -> Result<NodeOpt<'_>, SiftError> {
    let info = pg::slot_info(slot.as_ptr().cast(), 0)?;
    Ok(unsafe { PgRef::from_raw(info.desc.cast()) })
}
pub(crate) use pg::{huge_zero, init_expr};
pub fn explain_text(a: NodeOpt<'_>, value0: NodeOpt<'_>, value1: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::explain_text(a.as_ptr(), value0.as_ptr(), value1.as_ptr())?;
    Ok(())
}
pub fn explain_integer(a: NodeOpt<'_>, value0: NodeOpt<'_>, value1: u64) -> Result<(), SiftError> {
    pg::explain_integer(a.as_ptr(), value0.as_ptr(), value1 as i64)?;
    Ok(())
}
pub fn init_qual(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    pg::init_qual(a, ptr::null_mut())
}
pub fn exec_qual(a: NodeOpt<'_>, b: NodeOpt<'_>, value0: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::exec_qual(a.as_ptr(), b.as_ptr(), value0.as_ptr())
}
pub fn runtime_keys(a: *mut PgNode, b: *mut PgNode, value0: u64) -> Result<(), SiftError> {
    pg::runtime_keys(a, b, value0 as i64)?;
    Ok(())
}
pub fn custom_rescan(a: NodeOpt<'_>) -> Result<(), SiftError> {
    pg::custom_rescan(a)?;
    Ok(())
}

#[derive(Debug)]
pub struct ScopeKey(ptr::NonNull<sift_pg_sys::pg::ExprState>);

impl ScopeKey {
    pub fn init(
        key: sift_pg_base::pg::borrow::PgRef<'_, sift_pg_sys::pg::Node>,
        node: &sift_abi::PgCustomScanState,
    ) -> Result<Self, SiftError> {
        let state = pg::init_expr(key.as_ptr().cast(), node.as_ptr().cast())?;
        ptr::NonNull::new(state.cast())
            .map(Self)
            .ok_or_else(|| SiftError::invariant("scope key has no expression state"))
    }

    pub fn evaluate(&self, context: &sift_abi::PgExprContext) -> Result<(u64, u64, u64), SiftError> {
        let v = pg::eval_switch(self.0.as_ptr().cast(), context.as_ptr().cast())?;
        Ok((v.value, v.is_null, v.ty))
    }
}
