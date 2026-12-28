#![cfg(feature = "host-pg")]
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::ir::ptr_u;
use crate::plan::cte::cols::{col_mut_rs, host_att, store_att, with_cols_host, zero_col};
use crate::plan::cte::leaf::fd_ptr;
use crate::plan::cte::leaf::fd_set_ptr;
use crate::plan::cte::leaf::{
    FD_AP_COLREL, FD_AP_ELEM_REL, FD_AP_INDEX, FD_AP_IS_TABLE, FD_AP_NUM_PATHS, FD_AP_OPS,
    FD_AP_PAIR_DOC, FD_AP_REL, FD_AP_SCH, FD_AP_TAB_ATT, FD_AP_XSEED, FD_COLREL_FIRST,
    FD_COLREL_JSON, FD_COLREL_NLEAVES, FD_COLREL_SCHEMA, FD_COLREL_STALE, FD_EXT_ELEM_ATTNO,
    FD_EXT_ELEM_KEY, FD_EXT_ELEM_LEFT, FD_EXT_ELEM_SEMI, FD_EXT_UNNEST, FD_IDXOPT_KEYS,
    FD_IDXOPT_OPFAM, FD_REL_MAXATT, FD_REL_NOTNULL, FD_REL_RELID, FD_SCH_ATT_FIRST,
    FD_SCH_ATT_NLEAVES, FD_SCH_ATT_OPFAM, FD_SCH_ATTS, FD_SCH_LEAVES, FD_SCH_NATTS, NK_VAR,
    PL_MAX_TUPLE_ATTR, arr_get, arr_set, fd_addr, fd_get, fd_set, node_tags, p_bms_add,
};
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::pg;
use crate::plan::host::scope::run;
use crate::plan::host::scope::shape::checks;
use crate::plan::join::pg::u64_p;
use crate::plan::rewrites::planner::remap_parent_schema_rs;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_plan_ir::pg_ast::PgPtr;
use sift_planner::plan_rewrites::cols;
fn fast_plain_var_col(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if e.is_null() || node_tags(e).1 != NK_VAR || fd_ptr(p, FD_AP_OPS).is_null() {
        return Ok(false);
    }
    let relid = fd_get(fd_ptr(p, FD_AP_REL), FD_REL_RELID) as u32;
    let attno = read::var_attno(e) as i16;
    if read::var_no(e) as u32 != relid
        || read::var_levelsup(e) != 0
        || attno <= 0
        || attno > PL_MAX_TUPLE_ATTR
    {
        return Ok(false);
    }
    let typid = read::var_type(e) as u32;
    if !matches!(
        typid,
        INT2OID
            | INT4OID
            | INT8OID
            | FLOAT4OID
            | FLOAT8OID
            | BOOLOID
            | DATEOID
            | TIMESTAMPOID
            | TIMESTAMPTZOID
            | TEXTOID
    ) {
        return Ok(false);
    }
    let att = host_att(p, attno);
    let cls = checks::type_class(u64::from(typid))?;
    let satt = if att > 0 { store_att(p, att) } else { 0 };
    if att <= 0 || satt <= 0 || run::leaf_holds(p, satt as u64, cls)? == 0 {
        return Ok(false);
    }
    let dst = unsafe { &mut *co.cast::<CSiftAggCol>() };
    *dst = CSiftAggCol {
        attno: att,
        typid,
        scale: 0,
        ..zero_col()
    };
    Ok(true)
}
pub fn plan_column_rs(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    num_ok: bool,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if fast_plain_var_col(p, e, co)? {
        return Ok(true);
    }
    with_cols_host(co, |h| {
        cols::run_column_of(h, p as usize as u64, e as usize as u64, num_ok)
    })
}
pub fn plan_read_column_rs(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    num_ok: bool,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if fast_plain_var_col(p, e, co)? {
        return Ok(true);
    }
    with_cols_host(co, |h| {
        cols::run_plan_read_column(h, p as usize as u64, e as usize as u64, num_ok)
    })
}
pub fn read_of_rs(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    num_ok: bool,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if fast_plain_var_col(p, e, co)? {
        return Ok(true);
    }
    with_cols_host(co, |h| {
        cols::run_read_of(h, p as usize as u64, e as usize as u64, num_ok)
    })
}
pub fn plan_doc_column_rs(
    p: *mut sift_abi::PgNode,
    e: u64,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(e != 0
        && checks::has_jsonb(e)? != 0
        && with_cols_host(co, |h| cols::run_plan_doc_column(h, u64_p(p), e))?)
}
pub fn plan_expr_column_rs(
    p: *mut sift_abi::PgNode,
    e: u64,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    with_cols_host(co, |h| cols::run_plan_expr_column(h, u64_p(p), e))
}
pub fn resolve_column_rs(
    p: *mut sift_abi::PgNode,
    e: u64,
    num_ok: bool,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(
        plan_column_rs(p, e as usize as *mut sift_abi::PgNode, num_ok, co)?
            || cte::columns(&[4, u64_p(p), u64_p(co), e, 10, 0, 0, 0])?[0] != 0,
    )
}
pub fn resolve_datum_col_rs(
    p: *mut sift_abi::PgNode,
    e: u64,
    num_ok: bool,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(
        with_cols_host(co, |h| cols::run_datum_column_of(h, u64_p(p), e))?
            || plan_doc_column_rs(p, e, co)?
            || plan_read_column_rs(p, e as usize as *mut sift_abi::PgNode, num_ok, co)?
            || cte::columns(&[4, u64_p(p), u64_p(co), e, 10, 0, 0, 0])?[0] != 0,
    )
}
pub fn member_vatt_rs(p: u64, e: u64) -> Result<(i32, u32), SiftError> {
    let flag = cte::columns(&[4, p, 0, e, 12, 0, 0, 0])?[0] as i64 as i32;
    if flag != 0 {
        return Ok((flag, BOOLOID));
    }
    let mut col = zero_col();
    let cp = ptr::from_mut(&mut col).cast::<c_void>();
    if !with_cols_host(cp.cast(), |h| cols::run_member_of(h, p, e))? {
        return Ok((0, 0));
    }
    let res = cte::columns(&[4, p, u64_p(cp), 0, 11, 0, 0, 0])?;
    Ok((res[0] as i64 as i32, res[1] as u32))
}
pub fn plan_json_vars_or_test_rs(
    p: *mut sift_abi::PgNode,
    e: u64,
    values: bool,
    is_test: bool,
) -> Result<u64, SiftError> {
    if e == 0 || checks::has_jsonb(e)? == 0 {
        return expressions::copy_node(pg_ptr(e)).map(ptr_u);
    }
    with_cols_host(ptr::null_mut::<sift_abi::PgNode>().cast(), |h| {
        cols::run_json_vars(h, u64_p(p), e, values, is_test)
    })
}
pub fn doc_nulls_as_presence_rs(p: *mut sift_abi::PgNode, e: u64) -> Result<u64, SiftError> {
    if e == 0 || checks::has_jsonb(e)? == 0 {
        return expressions::copy_node(pg_ptr(e)).map(ptr_u);
    }
    col_mut_rs(p, e, 2)
}
pub fn gen_raises_rs(aggs: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    with_cols_host(ptr::null_mut::<sift_abi::PgNode>().cast(), |h| {
        cols::run_gen_raises(h, u64_p(aggs))
    })
}
pub fn piped_keeps_fact_rs(p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    with_cols_host(ptr::null_mut::<sift_abi::PgNode>().cast(), |h| {
        cols::run_piped_keeps_fact(h, u64_p(p))
    })
}
pub fn derived_col_rs(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    key: bool,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(!e.is_null() && with_cols_host(co, |h| cols::run_derived_col(h, u64_p(p), u64_p(e), key))?)
}
pub fn pg_derived_col_rs(
    p: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
    key: bool,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    Ok(!e.is_null()
        && with_cols_host(co, |h| cols::run_pg_derived_col(h, u64_p(p), u64_p(e), key))?)
}
pub fn single_refused_rs(p: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    with_cols_host(ptr::null_mut::<sift_abi::PgNode>().cast(), |h| {
        cols::run_single_refused(h, u64_p(p))
    })?;
    Ok(())
}
pub fn plan_rows_notnull_rs(p: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let x = fd_ptr(p, FD_AP_XSEED);
    let att = if !fd_ptr(p, FD_AP_ELEM_REL).is_null()
        && !x.is_null()
        && fd_get(x, FD_EXT_UNNEST) != 0
        && fd_get(p, FD_AP_IS_TABLE) == 0
        && fd_get(x, FD_EXT_ELEM_LEFT) == 0
        && fd_get(x, FD_EXT_ELEM_SEMI) == 0
        && fd_get(x, FD_EXT_ELEM_KEY) != 0
    {
        let eatt = fd_get(x, FD_EXT_ELEM_ATTNO) as usize;
        let keys = fd_ptr(fd_ptr(p, FD_AP_INDEX), FD_IDXOPT_KEYS);
        arr_get(keys, 4, eatt.saturating_sub(1) as u64, true) as i32
    } else {
        0
    };
    let pair_doc = fd_get(p, FD_AP_PAIR_DOC) as i32;
    let mut nn = fd_ptr(fd_ptr(p, FD_AP_REL), FD_REL_NOTNULL).cast::<PgNode>();
    if att > 0 || pair_doc > 0 {
        nn = expressions::bitmap_copy(PgPtr::new(nn))?.raw;
    }
    if att > 0 {
        nn = p_bms_add(nn, att)? as usize as *mut PgNode;
    }
    if pair_doc > 0 {
        nn = p_bms_add(nn, pair_doc)? as usize as *mut PgNode;
    }
    Ok(nn.cast())
}
pub fn plan_opfamily_rs(p: *mut sift_abi::PgNode, att: i32) -> u32 {
    if fd_get(p, FD_AP_IS_TABLE) != 0 {
        let of = fd_ptr(fd_addr(p, FD_AP_SCH), FD_SCH_ATT_OPFAM);
        arr_get(of, 4, att as u64, false) as u32
    } else {
        let of = fd_ptr(fd_ptr(p, FD_AP_INDEX), FD_IDXOPT_OPFAM);
        arr_get(of, 4, (att - 1) as u64, false) as u32
    }
}
pub fn plan_table_rs(p: *mut sift_abi::PgNode, relid: u32) -> Result<bool, SiftError> {
    let ops = checks::store_ops(u64::from(relid), 1)?;
    fd_set_ptr(p, FD_AP_OPS, ops)?;
    let is_tab = !ops.is_null() && run::load_schema(p, u64::from(relid), 1)? != 0;
    fd_set(p, FD_AP_IS_TABLE, u64::from(is_tab))?;
    let sch = fd_addr(p, FD_AP_SCH);
    let tab_att = fd_ptr(p, FD_AP_TAB_ATT);
    if is_tab && !tab_att.is_null() {
        let own_natts = fd_get(sch, FD_SCH_NATTS) as i32;
        let own_atts = fd_get(sch, FD_SCH_ATTS);
        let own_first = fd_ptr(sch, FD_SCH_ATT_FIRST);
        let own_nleaves = fd_ptr(sch, FD_SCH_ATT_NLEAVES);
        let own_opfam = fd_ptr(sch, FD_SCH_ATT_OPFAM);
        let na = fd_get(fd_ptr(p, FD_AP_REL), FD_REL_MAXATT) as i32;
        let att_sz = expressions::store_sizes()? & 0xffff;
        let as_ptr = if own_atts != 0 {
            u64_p(expressions::alloc_zero((na.max(1) as u64) * att_sz)?)
        } else {
            0
        };
        let (mut pf, mut pnl, mut pof) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        unsafe {
            remap_parent_schema_rs(crate::plan::rewrites::planner::RemapParentSchemaRsArgs {
                natts: na,
                own_natts,
                tab_att: tab_att.cast(),
                own_first: own_first.cast(),
                own_nleaves: own_nleaves.cast(),
                own_opfamily: own_opfam.cast(),
                out_first: &mut pf,
                out_nleaves: &mut pnl,
                out_opfamily: &mut pof,
            });
        }
        fd_set_ptr(sch, FD_SCH_ATT_FIRST, pf.cast::<c_void>())?;
        fd_set_ptr(sch, FD_SCH_ATT_NLEAVES, pnl.cast::<c_void>())?;
        fd_set_ptr(sch, FD_SCH_ATT_OPFAM, pof.cast::<c_void>())?;
        if as_ptr != 0 {
            for i in 1..=na {
                let ta = arr_get(tab_att, 2, (i - 1) as u64, true) as i32;
                if ta > 0 {
                    cte::columns(&[
                        8,
                        u64_p(p),
                        2,
                        as_ptr,
                        own_atts,
                        (i - 1) as u64,
                        (ta - 1) as u64,
                        0,
                    ])?;
                }
            }
        }
        fd_set(sch, FD_SCH_NATTS, na as i64 as u64)?;
        fd_set(sch, FD_SCH_ATTS, as_ptr)?;
    } else if is_tab
        && fd_get(sch, FD_SCH_LEAVES) != 0
        && (expressions::json_features(p)? & 32) != 0
    {
        let natts = fd_get(sch, FD_SCH_NATTS) as usize;
        let js = expressions::alloc_zero((natts + 1) as u64)?;
        for a in 1..=natts {
            let ty = pg::attribute_type(u64::from(relid), a as i64)? as u32;
            arr_set(js, 1, a as u64, u64::from(ty == JSONBOID))?;
        }
        cte::columns(&[
            8,
            u64_p(p),
            1,
            fd_get(sch, FD_SCH_LEAVES),
            fd_get(sch, FD_SCH_ATT_FIRST),
            fd_get(sch, FD_SCH_ATT_NLEAVES),
            u64_p(js),
            0,
        ])?;
    }
    cte::columns(&[8, u64_p(p), 4, u64::from(relid), 0, 0, 0, 0])?;
    Ok(is_tab)
}
pub fn plan_index_rs(
    p: *mut sift_abi::PgNode,
    irel: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let colrel = expressions::index_relation(irel)?;
    fd_set_ptr(p, FD_AP_COLREL, colrel)?;
    if !colrel.is_null() {
        cte::columns(&[
            8,
            u64_p(p),
            1,
            fd_get(colrel, FD_COLREL_SCHEMA),
            fd_get(colrel, FD_COLREL_FIRST),
            fd_get(colrel, FD_COLREL_NLEAVES),
            fd_get(colrel, FD_COLREL_JSON),
            0,
        ])?;
    }
    let irid = expressions::relation_oid(irel)?;
    let ops = if !colrel.is_null() && fd_get(colrel, FD_COLREL_STALE) != 0 {
        ptr::null_mut::<sift_abi::PgNode>()
    } else {
        checks::store_ops(irid, 0)?.cast()
    };
    fd_set_ptr(p, FD_AP_OPS, ops)?;
    if !ops.is_null() && run::load_schema(p, irid, 0)? == 0 {
        fd_set_ptr(p, FD_AP_OPS, ptr::null_mut::<sift_abi::PgNode>())?;
    }
    cte::columns(&[8, u64_p(p), 5, u64_p(irel), 0, 0, 0, 0])?;
    Ok(())
}
pub fn read_numeric_path_rs(
    p: *mut sift_abi::PgNode,
    e: u64,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let np = fd_get(p, FD_AP_NUM_PATHS) != 0 && (expressions::json_features(p)? & 8) != 0;
    if !np || e == 0 || expressions::expression_info(pg_ptr(e))?[0] as u32 != NUMERICOID {
        return Ok(false);
    }
    let ex = if fd_ptr(p, FD_AP_COLREL).is_null() {
        e
    } else {
        col_mut_rs(p, e, 0)?
    };
    if cte::columns(&[4, u64_p(p), u64_p(co), ex, 2, 1, 0, 0])?[0] != 0 {
        return Ok(true);
    }
    Ok(cte::columns(&[4, u64_p(p), u64_p(co), e, 4, 1, 0, 0])?[0] != 0)
}
