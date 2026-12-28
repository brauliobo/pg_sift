#![cfg(feature = "host-pg")]
use crate::plan::bridge::ast_helpers::single_rel_query_impl;
use crate::plan::bridge::pg::{
    copy_object, list_make1, list_make2, list_nth, make_ands_explicit, make_string_node,
    make_tlist_entry, pstrdup_bytes, run_pg,
};
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_cost::plan_tail::run_plan_tail_entry;
use sift_host::SiftError;
fn make_key_subquery(
    drte: *mut sift_abi::PgNode,
    perminfos: *mut sift_abi::PgNode,
    d: u32,
    dv: *mut sift_abi::PgNode,
    dconds: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let rte = copy_object(drte)? as usize as *mut sift_abi::PgNode;
    let out = copy_object(dv)?;
    let quals = copy_object(dconds)? as usize as *mut sift_abi::PgNode;
    if d != 1 {
        let _ = throwing::change_vars(quals, u64::from(d))?;
        let att = read::var_attno(out as usize as *mut sift_abi::PgNode);
        set::var_source(out, 1, att);
        set::var_syntax(out, 1, att);
    }
    let funcs = nodes::rte_join(rte)[1];
    set::functions(rte, funcs, u64::from(!perminfos.is_null()));
    let kn = pstrdup_bytes(b"k\0")?;
    single_rel_query_impl(
        rte,
        perminfos,
        make_ands_explicit(quals)?,
        list_make1(make_tlist_entry(out, 1, kn, false)? as usize as *mut sift_abi::PgNode)?,
    )
}
pub fn key_sublink_impl(
    q: u64,
    drte: *mut sift_abi::PgNode,
    d: u32,
    dv: *mut sift_abi::PgNode,
    key: *mut sift_abi::PgNode,
    eq: *mut sift_abi::PgNode,
    dconds: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let pinfo = nodes::rte(drte)[3];
    let perms = if pinfo == 0 {
        ptr::null_mut::<sift_abi::PgNode>()
    } else {
        let qp = read::query_rteperminfos(q as usize as *mut sift_abi::PgNode).cast::<c_void>();
        (list_make1(
            copy_object(throwing::permissions(qp.cast(), drte)?)? as usize as *mut sift_abi::PgNode,
        )?)
        .cast()
    };
    let k = make_key_subquery(drte, perms.cast(), d, dv, dconds)?;
    let sl = (crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?) as usize as u64;
    let op = copy_object(eq)?;
    let p = (crate::plan::host::pg::make_or_copy(8, ptr::null_mut())?) as usize as u64;
    let v0 = nodes::var(dv);
    let v1 = nodes::var_source(dv);
    set::param(
        p as usize as *mut sift_abi::PgNode,
        1,
        (v0[2] >> 32) | ((v1[0] & 0xFFFF_FFFF) << 32),
    );
    set::param_collation(p as usize as *mut sift_abi::PgNode, v0[3] & 0xFFFF_FFFF);
    let a0 = list_nth(
        (read::op_args(op as usize as *mut sift_abi::PgNode)).cast(),
        0,
    )?
    .cast::<c_void>();
    let s0 = throwing::strip_relabel(a0.cast())?;
    let new_args = if (read::var_no(s0) as u32) == d {
        list_make2(p, copy_object(key)?)?
    } else {
        list_make2(copy_object(key)?, p)?
    };
    set::operator_args(op, new_args, 0);
    set::sublink_type(sl, 2);
    set::sublink_body(sl, k, op);
    set::operator_name(
        sl as usize as *mut sift_abi::PgNode,
        list_make1(make_string_node(b"=")? as usize as *mut sift_abi::PgNode)?,
    );
    set::sublink_location(sl, (-1i64) as u64);
    Ok(sl)
}
struct MakeKeyArraySaopArgs {
    drte: *mut sift_abi::PgNode,
    perminfos: *mut sift_abi::PgNode,
    d: u32,
    dv: *mut sift_abi::PgNode,
    key: *mut sift_abi::PgNode,
    opno: u32,
    inputcollid: u32,
    dconds: *mut sift_abi::PgNode,
}
fn make_key_array_saop(
    MakeKeyArraySaopArgs {
        drte,
        perminfos,
        d,
        dv,
        key,
        opno,
        inputcollid,
        dconds,
    }: MakeKeyArraySaopArgs,
) -> Result<u64, SiftError> {
    let vt = (nodes::var(dv)[2] >> 32) as u32;
    if catalog::type_base(u64::from(vt))?.2 == 0 {
        return Ok(0);
    }
    let arr = u64_p(crate::plan::host::pg::make_or_copy(19, ptr::null_mut())?);
    set::sublink_type(arr, 4);
    set::sublink_body(arr, make_key_subquery(drte, perminfos, d, dv, dconds)?, 0);
    set::sublink_location(arr, (-1i64) as u64);
    crate::plan::bridge::pg::make_saop_node(opno, inputcollid, copy_object(key)?, arr)
}
pub unsafe extern "C" fn sift_agg_key_push(q: *mut c_void) -> bool {
    unsafe {
        run_pg(false, || {
            let host = PtRestHost::new(&|op, a, b, c, d, in_u64, _| {
                let mut out = [0u64; 4];
                if op == 1 {
                    out[0] = key_sublink_impl(
                        a,
                        b as usize as *mut sift_abi::PgNode,
                        c as u32,
                        in_u64[0] as usize as *mut sift_abi::PgNode,
                        in_u64[1] as usize as *mut sift_abi::PgNode,
                        in_u64[2] as usize as *mut sift_abi::PgNode,
                        in_u64[3] as usize as *mut sift_abi::PgNode,
                    )?;
                } else if op == 2 {
                    let qp = read::query_rteperminfos(a as usize as *mut sift_abi::PgNode)
                        .cast::<c_void>();
                    let perms = if d == 1 {
                        copy_object(qp.cast())? as usize as *mut sift_abi::PgNode
                    } else if nodes::rte(b as usize as *mut sift_abi::PgNode)[3] == 0 {
                        ptr::null_mut()
                    } else {
                        (list_make1(copy_object(throwing::permissions(
                            qp.cast(),
                            b as usize as *mut sift_abi::PgNode,
                        )?)? as usize
                            as *mut sift_abi::PgNode)?)
                        .cast()
                    };
                    out[0] = make_key_array_saop(MakeKeyArraySaopArgs {
                        drte: b as usize as *mut sift_abi::PgNode,
                        perminfos: perms,
                        d: c as u32,
                        dv: in_u64[0] as usize as *mut sift_abi::PgNode,
                        key: in_u64[1] as usize as *mut sift_abi::PgNode,
                        opno: in_u64[2] as u32,
                        inputcollid: in_u64[3] as u32,
                        dconds: in_u64[4] as usize as *mut sift_abi::PgNode,
                    })?;
                }
                Ok(out)
            });
            let mut out = [0u64; 2];
            run_plan_tail_entry(9, &host, &[u64_p(q)], &mut out)?;
            Ok(out[0] != 0)
        })
    }
}
