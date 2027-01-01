#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::{pg, snapshot};
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
pub fn eval_switch(a: NodeOpt<'_>, b: *mut PgNode) -> Result<(u64, u64, u64), SiftError> {
    let v = pg::eval_switch(a.as_ptr(), b)?;
    Ok((v.value, v.is_null, v.ty))
}
pub fn route_callback(a: *mut PgNode) -> Result<(), SiftError> {
    let ap = pg::route_callback()?;
    let cb = ap;
    pg::on_reset(a, cb, a)?;
    Ok(())
}
pub fn planstate_ps_exprcontext_fields(a: NodeOpt<'_>) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let ec = fd_ptr(a.as_ptr(), FD_PLANSTATE_PS_EXPRCONTEXT);
    let st = fd_ptr(a.as_ptr(), FD_PLANSTATE_STATE);
    let sn = fd_ptr(st, FD_ESTATE_ES_SNAPSHOT);
    let qc = fd_ptr(st, FD_ESTATE_ES_QUERY_CXT);
    Ok((ec, sn, qc))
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
pub fn current_context() -> Result<*mut PgNode, SiftError> {
    let settings = snapshot::planner_settings();
    Ok(settings.current_context.cast())
}
pub fn clear_spec_relation(a: NodeOpt<'_>) -> Result<(), SiftError> {
    fd_set(a.as_ptr(), FD_SIFTAGGSPEC_RELID, 0);
    fd_set(a.as_ptr(), FD_SIFTAGGSPEC_IS_TABLE, 0);
    Ok(())
}
pub fn spec_unnest(a: *mut PgNode) -> Result<u64, SiftError> {
    let ext = fd_ptr(a, FD_SIFTAGGSPEC_EXT);
    Ok(fd_get(ext, FD_SIFTAGGEXT_UNNEST))
}
pub fn parameters(a: *mut PgNode) -> Result<u64, SiftError> {
    let st = fd_ptr(a, FD_PLANSTATE_STATE);
    Ok(fd_get(st, FD_ESTATE_ES_PARAM_LIST_INFO))
}
pub fn plan_state(a: NodeOpt<'_>) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, *mut PgNode), SiftError> {
    let ec = fd_ptr(a.as_ptr(), FD_PLANSTATE_PS_EXPRCONTEXT);
    let st = fd_ptr(a.as_ptr(), FD_PLANSTATE_STATE);
    let pl = fd_ptr(a.as_ptr(), FD_PLANSTATE_PLAN);
    let sn = fd_ptr(st, FD_ESTATE_ES_SNAPSHOT);
    let qc = fd_ptr(st, FD_ESTATE_ES_QUERY_CXT);
    Ok((ec, sn, qc, pl))
}
pub fn slot_desc(a: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let mut out = ptr::null_mut::<PgNode>();

    if !a.is_null() {
        let ap = pg::slot_info(a, 0)?;
        out = ap.desc.cast();
    }
    Ok(out.cast())
}
pub fn set_aggspec_relid(a: NodeOpt<'_>, value1: u64) -> Result<(), SiftError> {
    fd_set(a.as_ptr(), FD_SIFTAGGSPEC_RELID, value1);
    Ok(())
}
pub fn pgstat_count_index_scan(a: *mut PgNode) -> Result<(), SiftError> {
    crate::plan::host::inlines::pgstat_count_index_scan(a)?;
    Ok(())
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
pub fn create_context(a: *mut PgNode, value0: *const PgNode) -> Result<*mut PgNode, SiftError> {
    pg::create_context(a, value0.cast_mut())
}
pub fn delete_context(a: *mut PgNode) -> Result<(), SiftError> {
    pg::delete_context(a)?;
    Ok(())
}
pub fn own(a: *mut PgNode, value0: *mut PgNode, value1: *mut PgNode) -> Result<(), SiftError> {
    pg::own(a, value0, value1)?;
    Ok(())
}
pub fn scope_shell(a: NodeOpt<'_>, value0: u64, value1: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    pg::scope_shell(a.as_ptr(), value1.as_ptr(), i64::from(value0 != 0))
}
pub fn set_aggspec_scope_weights(a: *mut PgNode, value1: *mut PgNode) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_SIFTAGGSPEC_SCOPE_WEIGHTS, value1);
    Ok(())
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
