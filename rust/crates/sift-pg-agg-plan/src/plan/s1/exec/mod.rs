pub(crate) mod records;
use crate::hooks::{
    agg_osa_takes, sift_agg_pct_cont_of, sift_agg_pct_disc_of, sift_approx_fold_vec_row, sift_approx_vec_ok,
    sift_mem_release_os, sift_mem_trim_os,
};
use crate::pg::NodeOpt;
use crate::plan::fields::{Child, child, typed};
use crate::plan::host::client::list_node;
use crate::plan::host::inlines::pack;
use crate::plan::host::{operations, pg};
use core::ptr;
use records::gen_agg;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_sys::pg as pg_type;
#[cfg(feature = "host-pg")]
pub mod executor;
#[cfg(feature = "host-pg")]
pub mod star_lazy;
#[cfg(feature = "host-pg")]
pub mod star_leaves;
use super::{op_e, u2p};
use crate::ile::keys_src::source_enter_impl;
use crate::ile::util::rel_open_impl;
use crate::plan::bridge::shells::{sift_star_dim_finish, sift_star_dim_free, sift_star_intersect_pushes};
use crate::plan::expr::lower::{sift_agg_input_add_value, sift_agg_input_init_rel, sift_agg_input_init_table};
use crate::plan::host::client::{node_tags, read};
use crate::plan::order::osa::{
    agg_mode_finish, agg_mode_new, agg_osa_put, agg_osa_take, mode_free_res, mode_take_count_res, osa_hold_impl,
    osa_release_impl,
};
use crate::plan::star::exec::sift_star_dim_add;
use core::ffi::{CStr, c_void};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
pub fn fake_agg_state(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarBuild::default();
    let value: Result<*mut PgNode, SiftError> = {
        pack!(ap, p = [a0.as_ptr()], i = [1]);
        Ok(op_e(operations::star_build, 6, ap)?.aggregate.cast())
    };
    Ok(value? as usize as u64)
}
pub fn sort_comparator(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr()], u[1] = [a2]);
    let r = op_e(operations::star_build, 4, ap)?;
    Ok((r.action, r.final_fn))
}
pub fn aggregate_transition_state(a0: NodeOpt<'_>) -> Result<(u64, u64, u64), SiftError> {
    let agg = gen_agg(a0)?;
    Ok((agg.mode_addr(), u64::from(agg.nsid), agg.initval as u64))
}
pub fn aggregate_properties(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let agg = gen_agg(a0)?;
    let layout = (agg.rbyval as u64) | (u64::from(agg.rlen as u16) << 16) | ((agg.initnull as u64) << 32);
    let ty = agg.transtype as u64;
    let strict = agg.strict as u64;
    let combine = agg.has_combine as u64;
    let sort = agg.sort_addr();
    let ap = operations::ApStarBuild { aggregate: a0.as_ptr().cast(), ..Default::default() };
    let ex = op_e(operations::star_build, 6, ap)?;
    Ok((sort, layout, ty, strict | (ex.action << 1) | (combine << 2) | (ex.final_fn << 3)))
}
pub fn grouping_set_count(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr()], u[1] = [(a1.as_ptr()) as usize as u64, 0, 0], i = [(-1_i64)]);
    let r = op_e(operations::star_build, 5, ap)?;
    Ok(r.action)
}
pub fn grouping_set_info(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr()], u[1] = [(a1.as_ptr()) as usize as u64, a2, 0], i = [0]);
    let r = op_e(operations::star_build, 5, ap)?;
    Ok((r.action, (r.aggregate) as usize as u64, r.final_fn, r.combine_fn))
}
pub fn next_set_state(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarBuild::default();
    let value: Result<*mut PgNode, SiftError> = {
        pack!(ap, p = [a0.as_ptr()], u[1] = [(a1.as_ptr()) as usize as u64, a2, a3], i = [1]);
        let r = op_e(operations::star_build, 5, ap)?;
        if r.action != 0 {
            out[1] = r.final_fn;
            Ok(r.aggregate.cast())
        } else {
            Ok(ptr::null_mut())
        }
    };
    out[0] = value? as usize as u64;
    Ok((out[0], out[1]))
}
pub fn osa_hold(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(), SiftError> {
    unsafe { osa_hold_impl(&*a0.as_ptr().cast(), &*a1.as_ptr().cast())? };
    gen_agg(a1)?.nsid = 0;
    Ok(())
}
pub fn copy_transition_value(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a1.as_ptr(), crate::pg::node_ptr(a2)].map(|p| p.cast::<c_void>()),
        u[1] = [a2, 0, 0],
        i = [0, 0]
    );
    Ok(op_e(operations::star_build, 1, ap)?.action)
}
pub fn reset_mode_table(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    if let Some(md) = gen_agg(a0)?.clear_mode_and_sort()? {
        mode_free_res(md);
    }
    Ok(())
}
pub fn open_mode_table(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<(), SiftError> {
    gen_agg(a0)?.set_sort(a1);
    let md = unsafe { agg_mode_new(&*a0.as_ptr().cast(), McxtRef::from_raw(u2p(a2).cast()), a3 as i32) }?;
    gen_agg(a0)?.set_mode(md);
    Ok(())
}
pub fn set_transition_argument(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64, a4: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a1.as_ptr(), crate::pg::node_ptr(a2)].map(|p| p.cast::<c_void>()),
        u[1] = [a2, a3, a4],
        i = [1, 0]
    );
    op_e(operations::star_build, 1, ap)?;
    Ok(())
}
pub fn call_transition(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a5: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a1.as_ptr(), crate::pg::node_ptr(a2)].map(|p| p.cast::<c_void>()),
        u[1] = [a2, 0, 0],
        i = [2, a5 as i64]
    );
    op_e(operations::star_build, 1, ap)?;
    Ok(())
}
pub fn call_combine(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(
        ap,
        p = [a0.as_ptr(), a1.as_ptr(), crate::pg::node_ptr(a2)].map(|p| p.cast::<c_void>()),
        u[1] = [a3, a4, a4],
        i = [3, a5 as i64]
    );
    op_e(operations::star_build, 1, ap)?;
    Ok(())
}
pub fn begin_final_call(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr(), crate::pg::node_ptr(a2)].map(|p| p.cast::<c_void>()), u[1] = [0], i = [0]);
    let r = op_e(operations::star_build, 2, ap)?;
    Ok((r.action, r.final_fn, r.combine_fn))
}
fn final_step(
    agg: NodeOpt<'_>,
    generic: NodeOpt<'_>,
    target: u64,
    value: u64,
    step: i64,
) -> Result<operations::ApStarBuild, SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [agg.as_ptr(), generic.as_ptr(), u2p(target)], u[1] = [value], i = [step]);
    op_e(operations::star_build, 2, ap)
}
pub fn call_final(agg: NodeOpt<'_>, generic: NodeOpt<'_>, target: u64, count: u64) -> Result<(u64, u64), SiftError> {
    let result = final_step(agg, generic, target, count, 2)?;
    Ok((result.action, result.final_fn))
}
pub fn serialize_state(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<(), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr(), u2p(a3)], u[1] = [a2], i = [0]);
    let r = op_e(operations::star_build, 3, ap)?;
    r.aggregate;
    r.action;
    Ok(())
}
pub fn deserialize_state(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64) -> Result<(u64, u64), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr(), u2p(a2)], u[1] = [a2], i = [1]);
    let r = op_e(operations::star_build, 3, ap)?;
    Ok((r.action, (r.aggregate) as usize as u64))
}
pub fn osa_release(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    let mut ap = operations::ApStarExec::default();
    unsafe { osa_release_impl(&*a0.as_ptr().cast())? };
    pack!(ap, p = [gen_agg(a0)?.head.cx], i = [5]);
    op_e(operations::star_exec, 1, ap)?;
    Ok(())
}
pub fn open_generic_aggregate(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarBuild::default();
    let value: Result<*mut PgNode, SiftError> = {
        pack!(ap, p = [a0.as_ptr(), a1.as_ptr()], u[1] = [a2, a3]);
        Ok(op_e(operations::star_build, 0, ap)?.aggregate.cast())
    };
    Ok(value? as usize as u64)
}
pub fn set_direct_argument(a0: NodeOpt<'_>, index: usize, a2: u64, a3: u64) -> Result<(), SiftError> {
    gen_agg(a0)?.set_direct(index, a2, a3 != 0);
    Ok(())
}
pub fn approx_vec_ok(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    let ok = u64::from(unsafe { sift_approx_vec_ok(a0.as_ptr().cast::<sift_abi::handles::AggGenAgg>().as_ref()) }?);
    gen_agg(a0)?.head.hll_vec = ok != 0;
    Ok(())
}
pub fn sort_properties(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut ap = operations::ApStarBuild::default();
    let agg = gen_agg(a0)?;
    let rf = agg.head.r#ref.cast::<PgNode>();
    let ord = u64::from(agg.head.ordered);
    let dist = u64::from(agg.head.distinct);
    let rbv = u64::from(agg.rbyval);
    ap.aggregate = a0.as_ptr().cast();
    let ex = op_e(operations::star_build, 6, ap)?;
    let varies = ex.combine_fn != 0;
    let ty0 = ex.serialize_fn;
    let rf_aggref = typed::<pg_type::Aggref>(unsafe { PgRef::from_raw(rf) });
    let fnoid = rf_aggref.map(|v| v.aggfnoid()).unwrap_or_default() as u64;
    let da = rf_aggref.and_then(|v| Child::node_opt(v.aggdirectargs())).as_ptr();
    let dd = rf_aggref.and_then(|v| Child::node_opt(v.aggdistinct())).as_ptr();
    let ao = rf_aggref.and_then(|v| Child::node_opt(v.aggorder())).as_ptr() as u64;
    let mut pd = false;
    let w = fnoid == 3984 && varies; // F_MODE == 3984
    let pc = varies && unsafe { pg_try_call(|| sift_agg_pct_cont_of(rf.cast(), (&raw mut pd).cast())) }?;
    let pdisc = !pc && varies && unsafe { pg_try_call(|| sift_agg_pct_disc_of(rf.cast(), (&raw mut pd).cast())) }?;
    let cut = if pc || pdisc || dist != 0 {
        0
    } else {
        let ca = operations::ApStarBuild { aggregate: rf.cast(), kind: 2, ..Default::default() };
        op_e(operations::star_build, 6, ca)?.action
    };
    Ok((
        u64::from(w)
            | (u64::from(pc) << 1)
            | (u64::from(pdisc) << 2)
            | (u64::from(pd) << 3)
            | (u64::from((pc || pdisc) && ty0 == 701) << 4)
            | (dist << 5)
            | (rbv << 6),
        if pc || pdisc {
            let c0 = list_node(da.cast(), 0);
            read::const_value(typed(unsafe { PgRef::from_raw(c0) }))
        } else {
            0.0f64.to_bits()
        },
        cut,
        if ord != 0 && !w && !pc && !pdisc {
            0
        } else if !dd.is_null() {
            (dd) as usize as u64
        } else {
            ao
        },
    ))
}
pub fn sort_key(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let clause = a0.as_ptr();
    let clause_sort_group_clause = typed::<pg_type::SortGroupClause>(a0);
    let sort = clause_sort_group_clause.map(|v| v.sortop()).unwrap_or_default() as u64;
    let eq = clause_sort_group_clause.map(|v| v.eqop()).unwrap_or_default() as u64;
    let nulls = u64::from(clause_sort_group_clause.map(|v| v.nulls_first()).unwrap_or_default());
    let tle = pg::sort_tle(clause, a1.as_ptr())?;
    Ok((tle as usize as u64, sort | (eq << 32), child!(unsafe { PgRef::from_raw(tle) }, TargetEntry, expr).as_ptr() as u64, nulls))
}
pub fn operator_info(operator: u32) -> Result<u64, SiftError> {
    let ap = pg::operator_info(u64::from(operator))?;
    Ok(ap.function)
}
fn scan_state(a0: NodeOpt<'_>, kind: i64) -> Result<operations::ApStarExec, SiftError> {
    let args = operations::ApStarExec::default().ptrs((a0.as_ptr(),)).with_i(&[kind]);
    op_e(operations::star_exec, 2, args)
}
crate::plan::host::pg::pg_direct!(pub fold_approx_row(a0: *mut PgNode, a1: *mut PgNode, a2: u64, a3: u64) -> () => sift_approx_fold_vec_row(a0.cast(), a1.cast(), crate::pg::node_ptr(a2).cast(), a3 as u16));
pub fn osa_takes(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| agg_osa_takes(a0.as_ptr().cast(), a1.as_ptr().cast())) }.map(u64::from)
}
pub fn set_current_set(a0: NodeOpt<'_>, index: u32) -> Result<(), SiftError> {
    gen_agg(a0)?.nsid = index;
    Ok(())
}
pub fn mode_take(a0: NodeOpt<'_>, index: u32, a2: u64) -> Result<u64, SiftError> {
    // SAFETY: `a0.as_ptr()` is a live `AggGenAgg` holding a mode handle from `open_mode_table`.
    Ok(u64::from(unsafe { mode_take_count_res(&*a0.as_ptr().cast(), index, a2 as usize, 1)? }))
}
pub fn mode_finish(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<(), SiftError> {
    unsafe {
        agg_mode_finish(
            &*a0.as_ptr().cast(),
            &*a1.as_ptr().cast(),
            sift_pg_base::guard::opt_slice(crate::pg::u64_ptr(a2), a3 as usize),
        )
    }
}
pub fn osa_put(a1: NodeOpt<'_>, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    Ok(u64::from(unsafe {
        agg_osa_put(&*a1.as_ptr().cast(), a2 as u32, &mut *crate::pg::u64_ptr(a3), &mut *crate::pg::u64_ptr(a4))
    }?))
}
pub fn set_final_argument(agg: NodeOpt<'_>, generic: NodeOpt<'_>, index: u64) -> Result<u64, SiftError> {
    Ok(final_step(agg, generic, index, index, 1)?.action)
}
pub fn expanded(value: sift_pg_sys::pg::Datum) -> Result<u64, SiftError> {
    pg::expanded(value as u64)
}
pub fn take_ordered_state(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let input = super::ast::node_u64(a3).ok_or_else(|| SiftError::invariant("missing ordered-set input"))?;
    let consumed =
        unsafe { agg_osa_take(&*a0.as_ptr().cast(), &*a1.as_ptr().cast(), &mut *crate::pg::u64_ptr(a2), input) }?;
    Ok(input.as_ptr().wrapping_add(consumed).expose_provenance() as u64)
}
