//! Public entrypoints and table/index schema setup for `pl_cte_cols`.

#![cfg(feature = "host-pg")]

use core::ffi::c_int;

use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_planner::plan_rewrites::dispatch_entry;

use crate::agg::plan::rewrites::planner::remap_parent_schema_rs;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;

use crate::agg::plan::cte::cols::{ColsHost, col_mut_rs, host_att, store_att, zero_col};
use crate::agg::plan::cte::leaf::{
    FD_AP_COLREL, FD_AP_ELEM_REL, FD_AP_INDEX, FD_AP_IS_TABLE, FD_AP_NUM_PATHS, FD_AP_OPS,
    FD_AP_PAIR_DOC, FD_AP_REL, FD_AP_SCH, FD_AP_TAB_ATT, FD_AP_XSEED, FD_COLREL_FIRST,
    FD_COLREL_JSON, FD_COLREL_NLEAVES, FD_COLREL_SCHEMA, FD_COLREL_STALE, FD_EXT_ELEM_ATTNO,
    FD_EXT_ELEM_KEY, FD_EXT_ELEM_LEFT, FD_EXT_ELEM_SEMI, FD_EXT_UNNEST, FD_IDXOPT_KEYS,
    FD_IDXOPT_OPFAM, FD_REL_MAXATT, FD_REL_NOTNULL, FD_REL_RELID, FD_SCH_ATT_FIRST,
    FD_SCH_ATT_NLEAVES, FD_SCH_ATT_OPFAM, FD_SCH_ATTS, FD_SCH_LEAVES, FD_SCH_NATTS, FD_VAR_ATTNO,
    FD_VAR_LVLSUP, FD_VAR_NO, FD_VAR_TYPE, NK_VAR, PL_MAX_TUPLE_ATTR, arr_get, arr_set, fd_addr,
    fd_get, fd_set, leaf, node_tags, p_bms_add, pred,
};

fn run_cols_rewrite(entry: u32, col_out: u64, args: &[u64]) -> Result<u64, SiftError> {
    let host = ColsHost { col_out };
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, args, &mut out)?;
    Ok(out[0])
}

fn fast_plain_var_col(p: u64, e: u64, co: u64) -> Result<bool, SiftError> {
    if e == 0 || node_tags(e).1 != NK_VAR || fd_get(p, FD_AP_OPS) == 0 {
        return Ok(false);
    }
    let relid = fd_get(fd_get(p, FD_AP_REL), FD_REL_RELID) as u32;
    let attno = fd_get(e, FD_VAR_ATTNO) as i16;
    if fd_get(e, FD_VAR_NO) as u32 != relid
        || fd_get(e, FD_VAR_LVLSUP) != 0
        || attno <= 0
        || attno > PL_MAX_TUPLE_ATTR
    {
        return Ok(false);
    }
    let typid = fd_get(e, FD_VAR_TYPE) as u32;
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
    let cls = pred(50, u64::from(typid), 0, 0)?;
    let satt = if att > 0 { store_att(p, att) } else { 0 };
    if att <= 0 || satt <= 0 || pred(155, p, satt as u64, cls)? == 0 {
        return Ok(false);
    }
    // SAFETY: `co` points to a valid caller-provided `CSiftAggCol`.
    let dst = unsafe { &mut *(co as usize as *mut CSiftAggCol) };
    *dst = CSiftAggCol {
        attno: att,
        typid,
        scale: 0,
        ..zero_col()
    };
    Ok(true)
}

pub(crate) fn plan_column_rs(p: u64, e: u64, num_ok: bool, co: u64) -> Result<bool, SiftError> {
    if fast_plain_var_col(p, e, co)? {
        return Ok(true);
    }
    Ok(run_cols_rewrite(25, co, &[p, e, u64::from(num_ok)])? != 0)
}

pub(crate) fn plan_read_column_rs(
    p: u64,
    e: u64,
    num_ok: bool,
    co: u64,
) -> Result<bool, SiftError> {
    if fast_plain_var_col(p, e, co)? {
        return Ok(true);
    }
    Ok(run_cols_rewrite(28, co, &[p, e, u64::from(num_ok)])? != 0)
}

pub(crate) fn read_of_rs(p: u64, e: u64, num_ok: bool, co: u64) -> Result<bool, SiftError> {
    if fast_plain_var_col(p, e, co)? {
        return Ok(true);
    }
    Ok(run_cols_rewrite(31, co, &[p, e, u64::from(num_ok)])? != 0)
}

pub(crate) fn plan_doc_column_rs(p: u64, e: u64, co: u64) -> Result<bool, SiftError> {
    Ok(e != 0 && pred(48, e, 0, 0)? != 0 && run_cols_rewrite(27, co, &[p, e])? != 0)
}

pub(crate) fn plan_expr_column_rs(p: u64, e: u64, co: u64) -> Result<bool, SiftError> {
    Ok(run_cols_rewrite(29, co, &[p, e])? != 0)
}

pub(crate) fn resolve_column_rs(p: u64, e: u64, num_ok: bool, co: u64) -> Result<bool, SiftError> {
    Ok(plan_column_rs(p, e, num_ok, co)? || leaf(14, &[4, p, co, e, 10])?[0] != 0)
}

pub(crate) fn resolve_datum_col_rs(
    p: u64,
    e: u64,
    num_ok: bool,
    co: u64,
) -> Result<bool, SiftError> {
    Ok(run_cols_rewrite(26, co, &[p, e])? != 0
        || plan_doc_column_rs(p, e, co)?
        || plan_read_column_rs(p, e, num_ok, co)?
        || leaf(14, &[4, p, co, e, 10])?[0] != 0)
}

pub(crate) fn member_vatt_rs(p: u64, e: u64) -> Result<(i32, u32), SiftError> {
    let flag = leaf(14, &[4, p, 0, e, 12])?[0] as i64 as i32;
    if flag != 0 {
        return Ok((flag, BOOLOID));
    }
    let mut col = zero_col();
    let cp = core::ptr::from_mut(&mut col) as usize as u64;
    if run_cols_rewrite(30, cp, &[p, e])? == 0 {
        return Ok((0, 0));
    }
    let res = leaf(14, &[4, p, cp, 0, 11])?;
    Ok((res[0] as i64 as i32, res[1] as u32))
}

pub(crate) fn plan_json_vars_or_test_rs(
    p: u64,
    e: u64,
    values: bool,
    is_test: bool,
) -> Result<u64, SiftError> {
    if e == 0 || pred(48, e, 0, 0)? == 0 {
        return pred(63, e, 0, 0);
    }
    run_cols_rewrite(37, 0, &[p, e, u64::from(values), u64::from(is_test)])
}

pub(crate) fn doc_nulls_as_presence_rs(p: u64, e: u64) -> Result<u64, SiftError> {
    if e == 0 || pred(48, e, 0, 0)? == 0 {
        return pred(63, e, 0, 0);
    }
    col_mut_rs(p, e, 2)
}

pub(crate) fn gen_raises_rs(aggs: u64) -> Result<bool, SiftError> {
    Ok(run_cols_rewrite(32, 0, &[aggs])? != 0)
}

pub(crate) fn piped_keeps_fact_rs(p: u64) -> Result<bool, SiftError> {
    Ok(run_cols_rewrite(33, 0, &[p])? != 0)
}

pub(crate) fn derived_col_rs(p: u64, e: u64, key: bool, co: u64) -> Result<bool, SiftError> {
    Ok(e != 0 && run_cols_rewrite(34, co, &[p, e, u64::from(key)])? != 0)
}

pub(crate) fn pg_derived_col_rs(p: u64, e: u64, key: bool, co: u64) -> Result<bool, SiftError> {
    Ok(e != 0 && run_cols_rewrite(35, co, &[p, e, u64::from(key)])? != 0)
}

pub(crate) fn single_refused_rs(p: u64) -> Result<(), SiftError> {
    let _ = run_cols_rewrite(36, 0, &[p])?;
    Ok(())
}

pub(crate) fn plan_rows_notnull_rs(p: u64) -> Result<u64, SiftError> {
    let x = fd_get(p, FD_AP_XSEED);
    let att = if fd_get(p, FD_AP_ELEM_REL) != 0
        && x != 0
        && fd_get(x, FD_EXT_UNNEST) != 0
        && fd_get(p, FD_AP_IS_TABLE) == 0
        && fd_get(x, FD_EXT_ELEM_LEFT) == 0
        && fd_get(x, FD_EXT_ELEM_SEMI) == 0
        && fd_get(x, FD_EXT_ELEM_KEY) != 0
    {
        let eatt = fd_get(x, FD_EXT_ELEM_ATTNO) as usize;
        let keys = fd_get(fd_get(p, FD_AP_INDEX), FD_IDXOPT_KEYS);
        arr_get(keys, 4, eatt.saturating_sub(1) as u64, true) as i32
    } else {
        0
    };
    let pair_doc = fd_get(p, FD_AP_PAIR_DOC) as i32;
    let mut nn = fd_get(fd_get(p, FD_AP_REL), FD_REL_NOTNULL);
    if att > 0 || pair_doc > 0 {
        nn = pred(94, nn, 0, 0)?;
    }
    if att > 0 {
        nn = p_bms_add(nn, att)?;
    }
    if pair_doc > 0 {
        nn = p_bms_add(nn, pair_doc)?;
    }
    Ok(nn)
}

pub(crate) fn plan_opfamily_rs(p: u64, att: i32) -> u32 {
    if fd_get(p, FD_AP_IS_TABLE) != 0 {
        let of = fd_get(fd_addr(p, FD_AP_SCH), FD_SCH_ATT_OPFAM);
        arr_get(of, 4, att as u64, false) as u32
    } else {
        let of = fd_get(fd_get(p, FD_AP_INDEX), FD_IDXOPT_OPFAM);
        arr_get(of, 4, (att - 1) as u64, false) as u32
    }
}

pub(crate) fn plan_table_rs(p: u64, relid: u32) -> Result<bool, SiftError> {
    let ops = pred(148, u64::from(relid), 1, 0)?;
    fd_set(p, FD_AP_OPS, ops)?;
    let is_tab = ops != 0 && pred(158, p, u64::from(relid), 1)? != 0;
    fd_set(p, FD_AP_IS_TABLE, u64::from(is_tab))?;
    let sch = fd_addr(p, FD_AP_SCH);
    let tab_att = fd_get(p, FD_AP_TAB_ATT);
    if is_tab && tab_att != 0 {
        let own_natts = fd_get(sch, FD_SCH_NATTS) as i32;
        let own_atts = fd_get(sch, FD_SCH_ATTS);
        let own_first = fd_get(sch, FD_SCH_ATT_FIRST);
        let own_nleaves = fd_get(sch, FD_SCH_ATT_NLEAVES);
        let own_opfam = fd_get(sch, FD_SCH_ATT_OPFAM);
        let na = fd_get(fd_get(p, FD_AP_REL), FD_REL_MAXATT) as i32;
        let att_sz = pred(152, 0, 0, 0)? & 0xffff;
        let as_ptr = if own_atts != 0 {
            pred(64, (na.max(1) as u64) * att_sz, 0, 0)?
        } else {
            0
        };
        let (mut pf, mut pnl, mut pof) = (
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        );
        // SAFETY: `tab_att` and schema arrays cover `na` and `own_natts + 1` elements.
        unsafe {
            remap_parent_schema_rs(
                na,
                own_natts,
                tab_att as usize as *const i16,
                own_first as usize as *const c_int,
                own_nleaves as usize as *const c_int,
                own_opfam as usize as *const u32,
                &mut pf,
                &mut pnl,
                &mut pof,
            );
        }
        fd_set(sch, FD_SCH_ATT_FIRST, pf as usize as u64)?;
        fd_set(sch, FD_SCH_ATT_NLEAVES, pnl as usize as u64)?;
        fd_set(sch, FD_SCH_ATT_OPFAM, pof as usize as u64)?;
        if as_ptr != 0 {
            for i in 1..=na {
                let ta = arr_get(tab_att, 2, (i - 1) as u64, true) as i32;
                if ta > 0 {
                    leaf(
                        14,
                        &[8, p, 2, as_ptr, own_atts, (i - 1) as u64, (ta - 1) as u64],
                    )?;
                }
            }
        }
        fd_set(sch, FD_SCH_NATTS, na as i64 as u64)?;
        fd_set(sch, FD_SCH_ATTS, as_ptr)?;
    } else if is_tab && fd_get(sch, FD_SCH_LEAVES) != 0 && (pred(157, p, 0, 0)? & 32) != 0 {
        let natts = fd_get(sch, FD_SCH_NATTS) as usize;
        let js = pred(64, (natts + 1) as u64, 0, 0)?;
        for a in 1..=natts {
            let ty = leaf(12, &[2, u64::from(relid), a as u64])?[2] as u32;
            arr_set(js, 1, a as u64, u64::from(ty == JSONBOID))?;
        }
        leaf(
            14,
            &[
                8,
                p,
                1,
                fd_get(sch, FD_SCH_LEAVES),
                fd_get(sch, FD_SCH_ATT_FIRST),
                fd_get(sch, FD_SCH_ATT_NLEAVES),
                js,
            ],
        )?;
    }
    leaf(14, &[8, p, 4, u64::from(relid)])?;
    Ok(is_tab)
}

pub(crate) fn plan_index_rs(p: u64, irel: u64) -> Result<(), SiftError> {
    let colrel = pred(147, irel, 0, 0)?;
    fd_set(p, FD_AP_COLREL, colrel)?;
    if colrel != 0 {
        leaf(
            14,
            &[
                8,
                p,
                1,
                fd_get(colrel, FD_COLREL_SCHEMA),
                fd_get(colrel, FD_COLREL_FIRST),
                fd_get(colrel, FD_COLREL_NLEAVES),
                fd_get(colrel, FD_COLREL_JSON),
            ],
        )?;
    }
    let irid = pred(149, irel, 0, 0)?;
    let ops = if colrel != 0 && fd_get(colrel, FD_COLREL_STALE) != 0 {
        0
    } else {
        pred(148, irid, 0, 0)?
    };
    fd_set(p, FD_AP_OPS, ops)?;
    if ops != 0 && pred(158, p, irid, 0)? == 0 {
        fd_set(p, FD_AP_OPS, 0)?;
    }
    leaf(14, &[8, p, 5, irel])?;
    Ok(())
}

pub(crate) fn read_numeric_path_rs(p: u64, e: u64, co: u64) -> Result<bool, SiftError> {
    let np = fd_get(p, FD_AP_NUM_PATHS) != 0 && (pred(157, p, 0, 0)? & 8) != 0;
    if !np || e == 0 || pred(71, e, 0, 0)? as u32 != NUMERICOID {
        return Ok(false);
    }
    let ex = if fd_get(p, FD_AP_COLREL) == 0 {
        e
    } else {
        col_mut_rs(p, e, 0)?
    };
    if leaf(14, &[4, p, co, ex, 2, 1])?[0] != 0 {
        return Ok(true);
    }
    Ok(leaf(14, &[4, p, co, e, 4, 1])?[0] != 0)
}
