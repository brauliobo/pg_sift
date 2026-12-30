#[cfg(feature = "host-pg")]
pub mod tail;
use super::cat_ops;
use super::cat_walk::{
    ReadsRelCtx, SublinkIdCtx, VarMutCtx, match_lax_jsonpath_filter, reads_rel_cb, sublink_id_cb,
    var_mut_cb,
};
use super::u2p;
use crate::plan::host::client::{fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::fields::*;
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::pg;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::scope::summary;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub fn rewrite_expr_pairs(
    expr: *mut sift_abi::PgNode,
    origs: &[*mut sift_abi::PgNode],
    vals: &[*mut sift_abi::PgNode],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if origs.is_empty() {
        return Ok(expr);
    }
    let mut mcx = VarMutCtx {
        mode: 4,
        varno: 0,
        attno: 0,
        repl: ptr::null_mut(),
        row: ptr::null(),
        origs: origs.as_ptr().cast_mut().cast(),
        vals: vals.as_ptr().cast_mut().cast(),
        npairs: origs.len() as i32,
        ok: true,
    };
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let res = unsafe { var_mut_cb(expr.cast(), (&raw mut mcx).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(res.cast())
}
pub fn cat_ap_var_mut_cb(
    a: u64,
    b: u64,
    value0: u64,
    value1: u64,
    value2: *mut sift_abi::PgNode,
    value3: u64,
    value4: *mut sift_abi::PgNode,
    value5: *mut sift_abi::PgNode,
    value6: u64,
) -> Result<(u64, u64), SiftError> {
    let mut mcx = VarMutCtx {
        mode: b as i32,
        varno: value0 as u32,
        attno: value1 as i16,
        repl: value2.cast(),
        row: u2p(value3).cast_const().cast(),
        origs: value4.cast(),
        vals: value5.cast(),
        npairs: value6 as i32,
        ok: true,
    };
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let res = unsafe { var_mut_cb(u2p(a).cast(), (&raw mut mcx).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(((res) as usize as u64, u64::from(mcx.ok)))
}
pub fn make_var(
    a: u64,
    value0: u64,
    value1: u64,
    value2: u64,
    value4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let v = pg::make_var(
        a,
        value4 as i64,
        value0,
        i64::from(value1 as i32),
        value2,
        0,
    )?;

    Ok(v)
}
pub fn cat_ap_make_var(
    value0: u64,
    value1: u64,
    value2: u64,
    value4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let v = pg::make_var(
        4294967293,
        value4 as i64,
        value0,
        i64::from(value1 as i32),
        value2,
        0,
    )?;
    fd_set(v, FD_VAR_VARNOSYN, 4294967293);
    fd_set(v, FD_VAR_VARATTNOSYN, value4);
    Ok(v)
}
pub fn nulltest_arg_fields(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let nt = new_node(
        9,
        [
            (FD_NULLTEST_ARG, (a) as usize as u64),
            (FD_NULLTEST_NULLTESTTYPE, u64::from(1 != 0)),
        ],
    )?;
    Ok(nt)
}
pub fn cat_ap_reads_rel_cb(a: *mut sift_abi::PgNode, b: u64) -> Result<u64, SiftError> {
    let mut rcx = ReadsRelCtx { rel: b as u32 };
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let hit = unsafe { reads_rel_cb(a.cast(), (&raw mut rcx).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(u64::from(hit))
}
pub fn set_path_startup_cost_fields(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<(), SiftError> {
    fd_set(a, FD_PATH_STARTUP_COST, value0);
    fd_set(a, FD_PATH_TOTAL_COST, value1);
    fd_set(a, FD_PATH_PARALLEL_SAFE, u64::from(value2 != 0));
    Ok(())
}
pub fn set_path_pathkeys_fields(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
) -> Result<(), SiftError> {
    fd_set(a, FD_PATH_PATHKEYS, value0);
    fd_set(a, FD_CUSTOMPATH_CUSTOM_PATHS, value1);
    fd_set(a, FD_CUSTOMPATH_CUSTOM_PRIVATE, value2);
    Ok(())
}
pub fn set_plan_targetlist_fields(
    a: u64,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: u64,
    value3: u64,
    value4: u64,
    value5: u64,
    value6: u64,
    value7: *mut sift_abi::PgNode,
    value8: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cs = new_node(
        22,
        [
            (FD_PLAN_TARGETLIST, (value0) as usize as u64),
            (FD_SCAN_SCANRELID, 0),
            (FD_CUSTOMSCAN_FLAGS, a & 0xFFFF_FFFF),
            (FD_PLAN_PARALLEL_SAFE, u64::from(value8 != 0)),
        ],
    )?;
    fd_set_ptr(cs, FD_CUSTOMSCAN_CUSTOM_PLANS, value1);
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_PRIVATE, value2);
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_SCAN_TLIST, value3);
    fd_set(cs, FD_PLAN_QUAL, value4);
    fd_set(cs, FD_CUSTOMSCAN_CUSTOM_EXPRS, value5);
    fd_set(cs, FD_PLAN_LEFTTREE, value6);
    fd_set_ptr(cs, FD_CUSTOMSCAN_METHODS, value7);
    Ok(cs)
}
pub fn append_oid(a: *mut sift_abi::PgNode, value0: u64) -> Result<(), SiftError> {
    let glob = field_pointer(a, FD_PLANNERINFO_GLOB);
    let cur = field_pointer(glob, FD_PLANNERGLOBAL_RELATIONOIDS);
    let nw = pg::append_oid(cur, value0)?;
    fd_set_ptr(glob, FD_PLANNERGLOBAL_RELATIONOIDS, nw);
    Ok(())
}
pub fn cat_ap_set_path_pathkeys_fields(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set(a, FD_PATH_PATHKEYS, value0);
    fd_set(a, FD_CUSTOMPATH_CUSTOM_PATHS, value1);
    fd_set(a, FD_CUSTOMPATH_CUSTOM_PRIVATE, value2);
    if !value3.is_null() {
        fd_set_ptr(a, FD_PATH_PATHTARGET, value3);
    }
    Ok(())
}
pub fn source_open(a: u64, value0: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();

    {
        host_op!(
            ap,
            unnest_plan,
            u = [12, 15, a],
            i = [i64::from(value0 != 0)]
        )?;
        Ok(ap.root.cast())
    }
}
pub fn source_close(a: *mut sift_abi::PgNode, value0: u64) -> Result<(), SiftError> {
    let mut ap = crate::plan::host::operations::ApUnnestPlan::default();

    {
        host_op!(
            ap,
            unnest_plan,
            u = [4],
            p = [a],
            i = [i64::from(value0 != 0)]
        )?;
    }
    Ok(())
}
pub fn rel_misc_try_index_open(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    let out = cat_ops::rel_misc_try_index_open(
        a,
        sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw() as u64,
    )?;
    Ok(crate::pg::node_ptr(out[0]))
}
pub fn cat_ap_sublink_id_cb(a: *mut sift_abi::PgNode, b: u64) -> Result<u64, SiftError> {
    let mut scx = SublinkIdCtx {
        target_id: b as i32,
        found_type: -1,
    };
    let mut st = SiftStatus::Ok;
    let mut eb = SiftErrBuf::default();
    let hit = unsafe { sublink_id_cb(a.cast(), (&raw mut scx).cast(), &mut st, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(SiftError::from_err_buf(st, &eb));
    }
    Ok(if hit {
        i64::from(scx.found_type) as u64
    } else {
        (-1i64) as u64
    })
}
pub fn sort_expression(a: u64, b: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::sort_expression(u2p(a), u2p(b))
}
pub fn walk_expr_children(a: u64) -> Result<u64, SiftError> {
    Ok((pg::walk_expr_children(u2p(a))?) as usize as u64)
}
pub fn table_open(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::table_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)
}
pub fn make_integer(a: u64) -> Result<u64, SiftError> {
    Ok((pg::make_integer(a as i64)?) as usize as u64)
}
pub fn empty_target() -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::empty_target()
}
pub fn make_const(
    a: u64,
    value0: u64,
    value1: u64,
    value2: u64,
    value4: u64,
    value5: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::make_const(
        a,
        i64::from(value5 as i32),
        value0,
        value1 as i64,
        value2,
        0,
        u64::from(value4 != 0),
    )?)
}
pub fn index_open(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::index_open(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)
}
pub fn null_const(a: u64, value0: u64, value1: u64) -> Result<u64, SiftError> {
    Ok((pg::null_const(a, i64::from(value0 as i32), value1)?) as usize as u64)
}
pub fn boolean_node(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::boolean_node(a)
}
pub fn relation_open(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::relation_open(
        a,
        sift_pg_base::pg::LockMode::ACCESS_SHARE,
        u64::from(3 == 4),
    )
}
pub fn float_node(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::float_node(f64::from_bits(a))
}
pub fn cat_ap_relation_open(a: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::relation_open(
        a,
        sift_pg_base::pg::LockMode::ACCESS_SHARE,
        u64::from(4 == 4),
    )
}
pub fn table_close(
    a: *mut sift_abi::PgNode,
    lock: sift_pg_base::pg::LockMode,
) -> Result<(), SiftError> {
    pg::table_close(a, lock)?;
    Ok(())
}
pub fn change_vars(a: u64, b: u64, value0: u64) -> Result<(), SiftError> {
    pg::ast_change_vars(u2p(a), b, value0, 0)?;
    Ok(())
}
pub fn make_string(a: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok((pg::make_string(a, 1)?) as usize as u64)
}
pub fn add_column(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::add_column(a, value0, 0)?;
    Ok(())
}
pub fn cost_target(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    pg::cost_target(a, value0)?;
    Ok(())
}
pub fn project_path(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::project_path(a, value0, u2p(value1), value2)
}
pub fn deparse(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::deparse(a, value0, u64::from(value1 != 0), 0)
}
pub fn deparse_planning(
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    summary::deparse_planning(a, b, value0 != 0)
}
pub fn relabel(a: *mut sift_abi::PgNode, value1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::relabel(a, 25, i64::from(value1 as i32), 100, 2)
}
pub fn target_entry(
    a: *mut sift_abi::PgNode,
    value0: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::target_entry(a, value0 as i64, ptr::null_mut(), 0, 0)
}
pub fn single_rel_query(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    checks::single_rel_query(a, value0, value1)
}
pub fn cat_ap_deparse(
    a: *mut sift_abi::PgNode,
    b: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::deparse(a, b, 0, 0)
}
pub fn index_close(
    a: *mut sift_abi::PgNode,
    lock: sift_pg_base::pg::LockMode,
) -> Result<(), SiftError> {
    pg::index_close(a, lock)?;
    Ok(())
}
pub fn tle_by_resno(a: *mut sift_abi::PgNode, b: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_tle_by_resno(a, b as i64))
}
pub fn eval_const(a: *mut sift_abi::PgNode, b: u64) -> Result<u64, SiftError> {
    Ok(cat_ops::eval_const(a, b)?)
}
pub fn join_rel(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::join_rel(a, value0)
}
pub fn custom_path(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: u64,
    value2: u64,
    value3: *mut sift_abi::PgNode,
    value4: *mut sift_abi::PgNode,
    value5: u64,
    value6: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::custom_path(
        a,
        value3,
        value4,
        u2p(value5),
        value6,
        f64::from_bits(value0),
        f64::from_bits(value1),
        f64::from_bits(value2),
    )?)
}
pub fn target_from_list(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::target_from_list(a)
}
pub fn postgres_path(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
    value3: *mut sift_abi::PgNode,
    value4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::postgres_path(
        a,
        value0,
        value1,
        value2,
        value3,
        f64::from_bits(value4),
    )?)
}
pub fn sort_path(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: u64,
    value2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::sort_path(a, value0, u2p(value1), value2, -1.0)
}
pub fn add_path(a: *mut sift_abi::PgNode, value0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::add_path(a, value0)?;
    Ok(())
}
pub fn set_reloptinfo_pathlist(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(a, FD_RELOPTINFO_PATHLIST, value0);
    Ok(())
}
pub fn copy_path(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::copy_path(a)
}
pub fn copy_target(a: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::copy_target(a)
}
pub fn relation_close(a: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    pg::relation_close(a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok(())
}
pub fn source_enter(
    a: *mut sift_abi::PgNode,
    value0: u64,
    value1: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    cat_ops::source_enter(a, value0, value1)?;
    Ok(())
}
pub fn unique_path(
    a: *mut sift_abi::PgNode,
    value0: *mut sift_abi::PgNode,
    value1: *mut sift_abi::PgNode,
    value2: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    pg::unique_path(a, value0, value1, value2)
}
pub fn set_reloptinfo_rows(a: *mut sift_abi::PgNode, value0: u64) -> Result<(), SiftError> {
    fd_set(a, FD_RELOPTINFO_ROWS, value0);
    Ok(())
}
pub fn set_path_rows(a: *mut sift_abi::PgNode, value0: u64) -> Result<(), SiftError> {
    fd_set(a, FD_PATH_ROWS, value0);
    Ok(())
}
