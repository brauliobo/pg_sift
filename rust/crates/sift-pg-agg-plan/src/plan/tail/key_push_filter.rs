#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::bridge::pg::{
    copy_node, copy_object, list_first, list_make1, list_make2, make_ands_explicit, make_string_node, make_tlist_entry,
    pstrdup_bytes,
};
use crate::plan::bridge::pg_ast::NodePtr;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planner::live;

fn make_key_subquery<'pg>(
    drte: NodeOpt<'pg>,
    perminfos: NodeOpt<'pg>,
    d: u32,
    dv: NodeOpt<'pg>,
    dconds: NodeOpt<'pg>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let rte = copy_node(drte.node())?;
    let out = copy_node(dv.node())?;
    let quals = copy_node(dconds.node())?;
    if d != 1 {
        let _ = throwing::change_vars(quals, u64::from(d))?;
        let att = read::var_attno(out);
        set::var_source(u64_p(out), 1, att);
        set::var_syntax(u64_p(out), 1, att);
    }
    set::permission_index(unsafe { live(rte)? }, u32::from(perminfos.is_some()));
    let kn = pstrdup_bytes(b"k\0")?;
    Ok(unsafe {
        borrow_node(single_rel_query_impl(
            rte,
            perminfos.node(),
            make_ands_explicit(quals)?,
            list_make1(crate::pg::node_ptr(make_tlist_entry(u64_p(out), 1, kn, false)?))?,
        )?)
    })
}
pub(crate) fn key_sublink_impl(
    q: u64,
    drte: NodeOpt<'_>,
    d: u32,
    dv: NodeOpt<'_>,
    key: NodeOpt<'_>,
    eq: NodeOpt<'_>,
    dconds: NodeOpt<'_>,
) -> Result<u64, SiftError> {
    let pinfo = nodes::rte(unsafe { PgRef::from_raw(drte.node().cast()) })[3];
    let perms = if pinfo == 0 {
        None
    } else {
        let qp = read::query_rteperminfos(crate::pg::node_ptr(q)).cast::<c_void>();
        unsafe { borrow_node(list_make1(copy_node(throwing::permissions(qp.cast(), drte.node())?)?)?) }
    };
    let k = make_key_subquery(drte, perms, d, dv, dconds)?;
    let sl = crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?;
    let op = copy_node(eq.node())?;
    let p = crate::plan::host::pg::make_or_copy(8, ptr::null_mut())?;
    let v0 = nodes::var(dv.node());
    let v1 = nodes::var_source(dv.node());
    set::param(p, 1, (v0[2] >> 32) | ((v1[0] & 0xFFFF_FFFF) << 32));
    set::param_collation(p, v0[3] & 0xFFFF_FFFF);
    let a0 = list_first((read::op_args(op)).cast())?.cast::<c_void>();
    let s0 = throwing::strip_relabel(a0.cast())?;
    let new_args = if (read::var_no(s0) as u32) == d {
        list_make2(u64_p(p), copy_object(key.node())?)?
    } else {
        list_make2(copy_object(key.node())?, u64_p(p))?
    };
    set::operator_args(u64_p(op), new_args, 0);
    let sl_u = u64_p(sl);
    set::sublink_type(sl_u, 2);
    set::sublink_body(sl_u, k.node(), u64_p(op));
    set::operator_name(sl, list_make1(crate::pg::node_ptr(make_string_node(b"=")?))?);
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
    let vt = (nodes::var(dv.node())[2] >> 32) as u32;
    if catalog::type_base(u64::from(vt))?.2 == 0 {
        return Ok(0);
    }
    let arr = u64_p(crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?);
    set::sublink_type(arr, 4);
    set::sublink_body(arr, make_key_subquery(drte, perminfos, d, dv, dconds)?.node(), 0);
    set::sublink_location(arr, (-1i64) as u64);
    crate::plan::bridge::pg::make_saop_node(opno, inputcollid, copy_object(key.node())?, arr)
}
pub fn sift_agg_key_push(q: *mut c_void) -> Result<bool, sift_host::SiftError> {
    let host = PtRestHost::new(&|op, a, b, c, d, in_u64, _| {
        let mut out = [0u64; 4];
        if op == 1 {
            out[0] = key_sublink_impl(
                a,
                unsafe { borrow_node(crate::pg::node_ptr(b)) },
                c as u32,
                unsafe { borrow_node(crate::pg::node_ptr(in_u64[0])) },
                unsafe { borrow_node(crate::pg::node_ptr(in_u64[1])) },
                unsafe { borrow_node(crate::pg::node_ptr(in_u64[2])) },
                unsafe { borrow_node(crate::pg::node_ptr(in_u64[3])) },
            )?;
        } else if op == 2 {
            let bp = crate::pg::node_ptr(b);
            let qp = read::query_rteperminfos(crate::pg::node_ptr(a)).cast::<c_void>();
            let perms = if d == 1 {
                copy_node(qp.cast())?
            } else if nodes::rte(unsafe { PgRef::from_raw(bp.cast()) })[3] == 0 {
                ptr::null_mut()
            } else {
                (list_make1(copy_node(throwing::permissions(qp.cast(), bp)?)?)?).cast()
            };
            out[0] = make_key_array_saop(
                unsafe { borrow_node(bp) },
                unsafe { borrow_node(perms) },
                c as u32,
                unsafe { borrow_node(crate::pg::node_ptr(in_u64[0])) },
                unsafe { borrow_node(crate::pg::node_ptr(in_u64[1])) },
                in_u64[2] as u32,
                in_u64[3] as u32,
                unsafe { borrow_node(crate::pg::node_ptr(in_u64[4])) },
            )?;
        }
        Ok(out)
    });
    let mut out = [0u64; 2];
    run_plan_tail_entry(9, &host, &[u64_p(q)], &mut out)?;
    Ok(out[0] != 0)
}
