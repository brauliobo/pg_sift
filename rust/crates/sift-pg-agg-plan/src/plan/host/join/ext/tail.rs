use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr};
use crate::plan::host::inlines::scalar_op;
use crate::plan::host::{invoke, operations, pg, snapshot};
use core::ptr;
pub fn scope_route_explain_choice(a: u64, b: u64, value0: u64, value1: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApScopeExec::default();
    let args = [b, value0, value1, 2];
    ap.action = 7;
    ap.mode = 10;
    ap.scope = u2p(a).cast();
    ap.context = args.as_ptr() as *mut _;
    operations::scope_exec(&mut ap)?;
    Ok(ap.action)
}
pub fn scope_route_probe(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: u64,
    value4: u64,
) -> Result<Option<(c_int, *mut sift_abi::PgNode, u32)>, SiftError> {
    let mut ap = operations::ApScopeExec::default();
    let args = [
        b,
        value0,
        value1,
        value2,
        crate::pg::node_ptr(value3),
        crate::pg::node_ptr(value4),
        ptr::null_mut(),
        ptr::null_mut(),
        ptr::null_mut(),
    ];
    let _ = fd_ptr(a, FD_SIFTSTOREOPS_SCOPE);
    ap.action = 6;
    ap.mode = 7;
    ap.scope = a.cast();
    ap.context = args.as_ptr() as *mut _;
    operations::scope_exec(&mut ap)?;
    Ok((ap.action != 0).then_some((ap.mode as i64 as c_int, crate::pg::node_ptr(ap.flags), ap.count as u32)))
}
pub fn callback(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    c: u64,
    inp: &[*mut sift_abi::PgNode],
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    let g = |i: usize| inp.get(i).copied().unwrap_or(ptr::null_mut());
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    if c == 0 {
        out[0] = crate::pg::node_ptr(invoke::bool_ptr_ptr(a, b, g(0))?).cast();
    } else if c == 1 {
        out[0] = crate::pg::node_ptr(invoke::bool_ptr_ptr(a, b, g(0))?).cast();
    } else {
        out = [join_cb(7)?.cast(), join_cb(8)?.cast(), join_cb(9)?.cast(), join_cb(10)?.cast()];
    };
    Ok(out)
}
pub fn order_push_paths(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    sift_agg_order_push_paths(a.cast(), b.cast(), value0.cast())?;
    Ok(0)
}
pub fn plan_rows_scan_price(
    a: &mut crate::plan::abi::rewrite::CAggPlan,
    b: u64,
    value0: u64,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
) -> Result<u64, SiftError> {
    let pr = crate::plan::ir::emit_cost::plan_rows_scan_price(a, f64::from_bits(value0))?.to_bits();
    crate::plan::tail::topn_cost::rows_add_impl(
        a,
        b as u32,
        f64::from_bits(value0),
        f64::from_bits(value0),
        f64::from_bits(pr),
        value1,
        f64::from_bits(value2),
        f64::from_bits(value3),
    )?;
    Ok(0)
}
pub fn add_join_path(
    ap: &mut crate::plan::abi::rewrite::CAggPlan,
    b: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    value0: *mut sift_abi::PgNode,
    value1: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::pg::Node>,
    value2: u64,
    value3: u64,
    value4: u64,
) -> Result<u64, SiftError> {
    let hv = if !value0.is_null() { fd_ptr(value0, FD_GROUPPATHEXTRADATA_HAVINGQUAL) } else { ptr::null_mut() };
    crate::plan::rewrites::plan_paths::add_join_path_impl(
        ap,
        b,
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(hv.cast()) },
        value1,
        f64::from_bits(value2),
        f64::from_bits(value3),
        f64::from_bits(value4),
    )?;
    Ok(0)
}
pub fn cscan_rescan(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    crate::plan::host::inlines::sift_cscan_rescan(a)?;
    Ok(0)
}
pub fn source_enter(a: *mut sift_abi::PgNode, b: u64, value0: u64) -> Result<u64, SiftError> {
    crate::ile::keys_src::source_enter_impl(a.cast(), b != 0, crate::pg::node_ptr(value0).cast())?;
    Ok(0)
}
pub fn source_rescan(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut ap = operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [15], p = [a])?;
    Ok(0)
}
pub fn explain_with_callback(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::void_ptr(a, b)?;
    Ok(0)
}
pub fn check_interrupts() -> Result<u64, SiftError> {
    scalar_op(operations::join_exec, &[16])?;
    Ok(0)
}
pub fn scope_route_explain(a: *mut sift_abi::PgNode, b: u64, value0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    invoke::void_ptr_u32_ptr(sift_agg_scope_route_explain as *mut sift_abi::PgNode, a, b, value0)?;
    Ok(0)
}
pub fn explain_filter(a: *mut sift_abi::PgNode, b: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut ap = operations::ApJoinExec::default();
    host_op!(ap, join_exec, u = [17], p = [a, b])?;
    Ok(0)
}
pub fn set_plan_input(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    fd_set_ptr(a, FD_AGGPLAN_PG_INPUT, b);
    fd_set(a, FD_AGGPLAN_CHECK_PATH_AVG, u64::from(value0 != 0));
    fd_set_ptr(a, FD_AGGPLAN_SUB_QUAL, value1);
    Ok(0)
}
pub fn set_plan_key_share(a: *mut sift_abi::PgNode, b: u64, value0: u64) -> Result<u64, SiftError> {
    fd_set(a, FD_AGGPLAN_SPEC_KEY_SHARE, b);
    fd_set(a, FD_AGGPLAN_SPEC_KEY_RUNS, f64::from(value0 as i32).to_bits());
    Ok(0)
}
pub fn set_plan_dead_dimension(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<u64, SiftError> {
    fd_set(a, FD_AGGPLAN_LIFT_ROWS, b);
    fd_set(a, FD_AGGPLAN_DEAD_DIM_IDX, value0);
    fd_set(a, FD_AGGPLAN_DEAD_DIM_STARTUP, value1);
    fd_set(a, FD_AGGPLAN_DEAD_DIM_TOTAL, value2);
    Ok(0)
}
pub fn set_aggplan_elem_rel_fields(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<u64, SiftError> {
    fd_set_ptr(a, FD_AGGPLAN_ELEM_REL, b);
    fd_set_ptr(a, FD_AGGPLAN_ELEM_MAP, value0);
    fd_set(a, FD_AGGPLAN_ELEM_STREAM, value1);
    Ok(0)
}
pub fn set_aggplan_kexpr_raises_fields(
    a: *mut sift_abi::PgNode,
    b: u64,
    value0: u64,
    value1: u64,
) -> Result<u64, SiftError> {
    let cur_kr = fd_get(a, FD_AGGPLAN_KEXPR_RAISES);
    let cur_kf = fd_get(a, FD_AGGPLAN_EXT_ON_KEEPS_FACT);
    fd_set(a, FD_AGGPLAN_KEXPR_RAISES, u64::from(cur_kr != 0 || b != 0));
    fd_set(a, FD_AGGPLAN_EXT_NO_FANOUT, u64::from(value0 != 0));
    fd_set(a, FD_AGGPLAN_EXT_ON_KEEPS_FACT, u64::from(cur_kf != 0 || value1 != 0));
    Ok(0)
}
pub fn custom_path(a: *mut sift_abi::PgNode) -> Result<[u64; 4], SiftError> {
    let m = fd_ptr(a, FD_CUSTOMPATH_METHODS);
    let cp = fd_get(a, FD_CUSTOMPATH_CUSTOM_PATHS);
    let cpr = fd_get(a, FD_CUSTOMPATH_CUSTOM_PRIVATE);
    let fl = fd_get(a, FD_CUSTOMPATH_FLAGS);
    let g5 = snapshot::plan_methods();
    let is_grp = m == g5.group.cast();
    let is_bagg = m == join_cb(19)?;
    let is_join = m == join_cb(17)?;
    let is_sip = m == join_cb(25)?;
    let is_tt = m == join_cb(26)? || m == join_cb(27)?;
    let ap = pg::is_aggregate(a)?;
    Ok([
        u64::from(is_grp)
            | (u64::from(is_bagg) << 1)
            | (u64::from(is_join) << 2)
            | (u64::from(is_sip) << 3)
            | (u64::from(is_tt) << 4)
            | (u64::from(ap != 0) << 5),
        cp,
        cpr,
        fl,
    ])
}
pub fn count(a: u64) -> Result<[u64; 4], SiftError> {
    let out = [0u64; 4];
    if a == 2 {
        pg::count_join()?;
    } else {
        pg::ast_check_stack()?;
    };
    Ok(out)
}
pub fn jrnl_vouches(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    crate::plan::host::invoke::int_ptr_ptr_ptr_ptr(sift_jrnl_vouches as *mut sift_abi::PgNode, a, b, value0, value1)
}
pub fn jrnl_inserted_rows(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    crate::plan::host::invoke::u64_ptr_ptr_ptr_ptr(
        sift_jrnl_inserted_rows as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
    )
}
pub fn jrnl_changed(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    crate::plan::host::invoke::u32_ptr_ptr_ptr_ptr_u32_bool_ptr(
        sift_jrnl_changed as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
        16384,
        0,
        value3,
    )
}
pub fn scope_route_build(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: *mut sift_abi::PgNode,
    value5: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(crate::plan::host::invoke::ptr_ptr_ptr_u32_int_ptr_ptr_ptr_ptr(
        sift_agg_scope_route_build as *mut sift_abi::PgNode,
        a,
        b,
        value0,
        value1,
        value2,
        value3,
        value4,
        value5,
    )?)
}
pub fn join_fact_probe_quals(a: u64, b: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe { sift_agg_join_fact_probe_quals(crate::pg::node_ptr(a).cast(), crate::pg::node_ptr(b).cast()) }
        .map(|p| p.cast::<sift_abi::PgNode>())?)
}
