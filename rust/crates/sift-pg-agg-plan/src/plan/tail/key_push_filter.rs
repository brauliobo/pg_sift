#![cfg(feature = "host-pg")]
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_list, required_node};
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::bridge::pg::{
    copy_node, copy_object, list_first, list_make1, list_make2, make_ands_explicit, make_string_node, make_tlist_entry,
    pstrdup_bytes,
};
use crate::plan::fields::typed;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};

use crate::plan::bridge::pt::PtRestHost;
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_sys::pg as sys;
use sift_pg_sys::pg::{Query, RangeTblEntry};

fn make_key_subquery<'pg>(
    drte: NodeOpt<'pg>,
    perminfos: NodeOpt<'pg>,
    d: u32,
    dv: NodeOpt<'pg>,
    dconds: NodeOpt<'pg>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let rte = copy_node(drte)?;
    let out = copy_node(dv)?;
    let quals = copy_node(dconds)?;
    if d != 1 {
        let _ = crate::plan::host::pg::ast_change_vars((quals).as_ptr(), u64::from(d), 1, 0)?;
        let att = read::var_attno((out).as_ptr());
        set::var_source(u64_p((out).as_ptr()), 1, att);
        set::var_syntax(u64_p((out).as_ptr()), 1, att);
    }
    set::permission_index(crate::plan::fields::required(rte)?, u32::from(perminfos.is_some()));
    let kn = pstrdup_bytes(b"k\0")?;
    Ok(opt_abi(Some(single_rel_query_impl(rte, perminfos, make_ands_explicit(quals)?, unsafe {
        PgListRef::from_raw(list_make1(node_ptr(make_tlist_entry(u64_p((out).as_ptr()), 1, kn, false)?))?.cast())
    })?)))
}
fn key_permissions<'pg>(
    query: PgRef<'pg, Query>,
    entry: PgRef<'pg, RangeTblEntry>,
    all: bool,
) -> Result<NodeOpt<'pg>, SiftError> {
    let permissions = query.rteperminfos();
    if all {
        return expressions::copy_node(opt_abi(permissions.node()));
    }
    let Some(idx) = entry.perminfoindex().checked_sub(1) else { return Ok(None) };
    let permission =
        permissions.get(idx as usize).ok_or_else(|| SiftError::invalid("invalid range table permission index"))?;
    expressions::append(None, expressions::copy_node(opt_abi(Some(permission)))?)
}

pub(crate) fn key_sublink_impl(
    query: PgRef<'_, Query>,
    entry: PgRef<'_, RangeTblEntry>,
    d: u32,
    dv: NodeOpt<'_>,
    key: NodeOpt<'_>,
    eq: NodeOpt<'_>,
    dconds: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let perms = key_permissions(query, entry, false)?;
    let k = make_key_subquery(opt_abi(Some(entry)), perms, d, dv, dconds)?;
    let sl = crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?;
    let op = copy_node(eq)?;
    let p = crate::plan::host::pg::make_or_copy(8, ptr::null_mut())?;
    let v0 = nodes::var(typed(dv));
    let v1 = nodes::var_source(typed(dv));
    set::param(required_node(&p)?, 1, (v0[2] >> 32) | ((v1[0] & 0xFFFF_FFFF) << 32));
    set::param_collation(required_node(&p)?, v0[3] & 0xFFFF_FFFF);
    let a0 = list_first(planner_list(&(read::op_args((op).as_ptr())).cast())).as_ptr().cast::<c_void>();
    let s0 = crate::plan::host::pg::ast_strip_relabel(a0.cast());
    let new_args = if (read::var_no(s0) as u32) == d {
        list_make2(u64_p(p), copy_object(key)?)?
    } else {
        list_make2(copy_object(key)?, u64_p(p))?
    };
    set::operator_args(
        crate::pg::planner_operator(&op.as_ptr())
            .ok_or_else(|| sift_host::SiftError::invariant("expected operator"))?,
        crate::pg::planner_list(&new_args.as_ptr()),
        0,
    );
    let sl_u = u64_p(sl);
    set::sublink_type(sl_u, 2);
    set::sublink_body(required_node(&sl)?, crate::pg::planner_node(&k.as_ptr()), crate::pg::tagged(op));
    set::operator_name(required_node(&sl)?, list_make1(node_ptr(make_string_node(b"=")?))?);
    set::sublink_location(sl_u, (-1i64) as u64);
    Ok(sl_u)
}
fn make_key_array_saop(
    drte: NodeOpt<'_>,
    perminfos: NodeOpt<'_>,
    d: u32,
    dv: NodeOpt<'_>,
    key: NodeOpt<'_>,
    opno: u32,
    inputcollid: u32,
    dconds: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let vt = (nodes::var(typed(dv))[2] >> 32) as u32;
    if catalog::type_base(u64::from(vt))?.2 == 0 {
        return Ok(0);
    }
    let arr = u64_p(crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?);
    set::sublink_type(arr, 4);
    set::sublink_body(
        crate::pg::required_node(&crate::pg::node_ptr(arr))?,
        crate::pg::planner_node(&make_key_subquery(drte, perminfos, d, dv, dconds)?.as_ptr()),
        None,
    );
    set::sublink_location(arr, (-1i64) as u64);
    crate::plan::bridge::pg::make_saop_node(opno, inputcollid, copy_object(key)?, arr)
}
pub fn sift_agg_key_push(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, sift_host::SiftError> {
    let host = PtRestHost::new(&|op, a, b, c, d, in_u64, _| {
        let mut out = [0u64; 4];
        let (query, entry) = (
            crate::plan::fields::required::<Query>(crate::plan::expr::analyze::nref(a))?,
            crate::plan::fields::required::<RangeTblEntry>(crate::plan::expr::analyze::nref(b))?,
        );
        out[0] = match (op, in_u64) {
            (1, &[dv, key, eq, conds]) => {
                let [dv, key, eq, conds] = [dv, key, eq, conds].map(crate::plan::expr::analyze::nref);
                key_sublink_impl(query, entry, c as u32, dv, key, eq, conds)?
            }
            (2, &[dv, key, opno, collation, conds]) => {
                let [dv, key, conds] = [dv, key, conds].map(crate::plan::expr::analyze::nref);
                let perms = key_permissions(query, entry, d == 1)?;
                make_key_array_saop(
                    opt_abi(Some(entry)),
                    perms,
                    c as u32,
                    dv,
                    key,
                    opno as u32,
                    collation as u32,
                    conds,
                )?
            }
            _ => return Err(SiftError::invalid("invalid key pushdown inputs")),
        };
        Ok(out)
    });
    let mut out = [0u64; 2];
    run_plan_tail_entry(9, &host, &[u64_p(q.as_ptr())], &mut out)?;
    Ok(out[0] != 0)
}
