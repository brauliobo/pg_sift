//! Direct Rust `LatestHost` for window cut, first_value distinct, and grouped top-K.

use crate::plan::node::ca::{self, Request};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_agg_vexpr::agg_root::order_row_bound;
use sift_col_am::order_latest::{
    LatestHost, SIFT_CUT_DENSE, SIFT_CUT_NONE, SIFT_CUT_RANK, SIFT_CUT_ROWS,
    run_first_value_distinct, run_grouped_topk, run_topk_limit, run_window_cut,
};
use sift_host::SiftError;

use crate::hooks::{pg_bool, pg_children_iter, pg_i64, pg_op};

use super::first_path::sgc_meta;
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::node::{
    INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID, pg_lappend, pg_lappend_oid, pg_list_concat,
    pg_list_copy, pg_list_len, pg_list_nth, rs_out,
};

use crate::plan::consts::F_ARRAY_AGG_ANYNONARRAY;
const F_ROW_NUMBER: u32 = 3100;
const F_RANK: u32 = 3101;
const F_DENSE_RANK: u32 = 3102;
const F_FIRST_VALUE: u32 = 3112;
use crate::plan::consts::TAG_VAR;
const LATEST_TAG_WINDOW_FUNC: u64 = 13;
const LATEST_TAG_RTR: u64 = 15;
const LATEST_TAG_JOIN_EXPR: u64 = 16;
const LATEST_TAG_ROW_EXPR: u64 = 18;
use crate::plan::consts::JOIN_INNER;
use crate::plan::consts::RTE_SUBQUERY_WORD as RTE_SUBQUERY;

use crate::abi::sift_types::CSiftAggKey;

/* ---- 2. src/agg/order/latest.c direct LatestHost implementation ---- */

struct RsLatestHost;

fn row_bound_res(qual: u64, rti: u32) -> Result<Option<(i16, i64)>, SiftError> {
    if pg_op(9, qual, 0, 0)? != 4 {
        return Ok(None);
    }
    let opno = (pg_op(12, qual, 0, 0)? & 0xffff_ffff) as u32;
    let opfuncid = (pg_op(12, qual, 0, 0)? >> 32) as u32;
    let args = pg_op(12, qual, 0, 1)?;
    if pg_op(1, args, 0, 0)? != 2 {
        return Ok(None);
    }
    let mut ns_a = ca::Column::default();
    ns_a.oid0 = 1;
    ns_a.oid4 = opfuncid;
    ns_a.oid2 = opno;
    ns_a.execute()?;
    if ns_a.oid2 != PG_CATALOG_NAMESPACE || ns_a.arg2.is_null() {
        return Ok(None);
    }
    // SAFETY: `get_opname` returns a valid C string.
    let op_name = unsafe { CStr::from_ptr(ns_a.arg2.cast::<c_char>()) }
        .to_str()
        .unwrap_or("");
    let a0 = pg_op(2, args, 0, 0)?;
    let a1 = pg_op(2, args, 0, 1)?;
    let swapped = pg_op(9, a0, 0, 0)? == 2;
    let (l, r) = if swapped { (a1, a0) } else { (a0, a1) };
    if pg_op(9, l, 0, 0)? != 1 || pg_op(9, r, 0, 0)? != 2 {
        return Ok(None);
    }
    let vp = pg_op(10, l, 0, 0)?;
    let varno = (vp & 0xffff) as u32;
    let varattno = ((vp >> 16) & 0xffff) as i16;
    let lsup = ((vp >> 32) & 0xffff) as u32;
    let vt = pg_op(6, l, 0, 0)? as u32;
    if varno != rti || lsup != 0 || vt != INT8OID {
        return Ok(None);
    }
    let cp = pg_op(11, r, 0, 0)?;
    let ctype = (cp & 0xffff_ffff) as u32;
    let cnull = (cp >> 32) != 0;
    if cnull || (ctype != INT4OID && ctype != INT8OID) {
        return Ok(None);
    }
    let cv = crate::plan::node::snapshot::expression(r as usize as *mut c_void)?;
    let n = if ctype == INT4OID {
        i64::from(cv.value as i32)
    } else {
        cv.value as i64
    };
    let b = order_row_bound(op_name, swapped, n);
    Ok((b > 0).then_some((varattno, b)))
}

fn count_wf_res(node: u64) -> Result<i32, SiftError> {
    if node == 0 {
        return Ok(0);
    }
    let mut cnt = 0i32;
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur == 0 {
            continue;
        }
        if pg_op(9, cur, 0, 0)? == LATEST_TAG_WINDOW_FUNC {
            cnt += 1;
        }
        for ch in pg_children_iter(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(cnt)
}

fn field_count_res(expr: u64) -> Result<i32, SiftError> {
    if pg_op(9, expr, 0, 0)? != LATEST_TAG_ROW_EXPR {
        return Ok(1);
    }
    let a = ca::GroupTarget {
        arg1: expr as usize as *mut c_void,
        ..Default::default()
    }
    .run()?;
    Ok(pg_list_len(a.arg3.cast())? as i32)
}

fn make_var_or_te(
    varno: u32,
    attno: i32,
    typid: u32,
    typmod: i32,
    coll: u32,
    relabel_mod: Option<i32>,
    template_te: *mut c_void,
    override_expr: *mut c_void,
    zero_sgref: bool,
) -> Result<*mut c_void, SiftError> {
    let mut a = ca::Entry::default();

    a.oid1 = varno;
    a.index1 = attno;
    a.oid2 = typid;
    a.index2 = typmod;
    a.oid3 = coll;
    if let Some(rm) = relabel_mod {
        a.flag0 = true;
        a.index3 = rm;
    }
    a.arg1 = template_te;
    a.arg2 = override_expr;
    a.flag1 = zero_sgref;
    a.execute()?;
    Ok(a.arg3)
}

impl LatestHost for RsLatestHost {
    fn q_is_select_with_jointree(&mut self, q: u64) -> Result<bool, SiftError> {
        Ok((pg_op(21, q, 0, 9)? & 3) == 3)
    }
    fn q_fromlist(&mut self, q: u64) -> Result<u64, SiftError> {
        pg_op(21, q, 0, 2)
    }
    fn q_quals_implicit(&mut self, q: u64) -> Result<u64, SiftError> {
        let raw = pg_op(21, q, 0, 3)?;
        if raw == 0 {
            return Ok(0);
        }
        pg_op(7, raw, 0, 0)
    }
    fn list_len(&mut self, list: u64) -> Result<usize, SiftError> {
        Ok(pg_op(1, list, 0, 0)? as usize)
    }
    fn list_nth(&mut self, list: u64, idx: usize) -> Result<u64, SiftError> {
        pg_op(2, list, 0, idx as i64)
    }
    fn node_is_rtr(&mut self, node: u64) -> Result<Option<u32>, SiftError> {
        if pg_op(9, node, 0, 0)? != LATEST_TAG_RTR {
            return Ok(None);
        }
        Ok(Some(pg_op(23, node, 0, 0)? as u32))
    }
    fn node_is_inner_join(&mut self, node: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if pg_op(9, node, 0, 0)? != LATEST_TAG_JOIN_EXPR || pg_op(23, node, 0, 1)? != JOIN_INNER {
            return Ok(None);
        }
        Ok(Some((pg_op(23, node, 0, 2)?, pg_op(23, node, 0, 3)?)))
    }
    fn rte_subquery_non_lateral(
        &mut self,
        q: u64,
        rti: u32,
    ) -> Result<Option<(u64, u64)>, SiftError> {
        let rte = pg_op(22, q, u64::from(rti), 0)?;
        let fl = pg_op(22, rte, 0, 1)?;
        if (fl & 0xff) != RTE_SUBQUERY || ((fl >> 19) & 1) != 0 {
            return Ok(None);
        }
        let sub = pg_op(22, rte, 0, 3)?;
        Ok((sub != 0).then_some((rte, sub)))
    }
    fn sub_has_window_funcs(&mut self, sub: u64) -> Result<bool, SiftError> {
        Ok(((pg_op(21, sub, 0, 9)? >> 2) & 1) != 0)
    }
    fn row_bound(&mut self, qual: u64, rti: u32) -> Result<Option<(i16, i64)>, SiftError> {
        row_bound_res(qual, rti)
    }
    fn sub_tlist(&mut self, sub: u64) -> Result<u64, SiftError> {
        pg_op(21, sub, 0, 1)
    }
    fn te_info(&mut self, te: u64) -> Result<(u64, bool, u32), SiftError> {
        let expr = pg_op(18, te, 0, 0)?;
        let fl = pg_op(18, te, 0, 1)?;
        Ok((expr, (fl & 1) != 0, ((fl >> 1) & 0xffff_ffff) as u32))
    }
    fn wf_cut_kind(&mut self, expr: u64) -> Result<i32, SiftError> {
        if pg_op(9, expr, 0, 0)? != LATEST_TAG_WINDOW_FUNC {
            return Ok(SIFT_CUT_NONE);
        }
        let p = pg_op(24, expr, 0, 6)?;
        if ((p >> 32) & 1) != 0 {
            return Ok(SIFT_CUT_NONE);
        }
        Ok(match (p & 0xffff_ffff) as u32 {
            F_ROW_NUMBER => SIFT_CUT_ROWS,
            F_RANK => SIFT_CUT_RANK,
            F_DENSE_RANK => SIFT_CUT_DENSE,
            _ => SIFT_CUT_NONE,
        })
    }
    fn count_window_funcs(&mut self, tlist: u64) -> Result<i32, SiftError> {
        count_wf_res(tlist)
    }
    fn sub_single_window_clause(
        &mut self,
        sub_or_wc: u64,
    ) -> Result<Option<(u64, u64, u64)>, SiftError> {
        let wc = if pg_op(9, sub_or_wc, 0, 0)? == 17 {
            let wlist = pg_op(21, sub_or_wc, 0, 4)?;
            if pg_op(1, wlist, 0, 0)? != 1 {
                return Ok(None);
            }
            pg_op(2, wlist, 0, 0)?
        } else {
            sub_or_wc
        };
        Ok(Some((wc, pg_op(24, wc, 0, 0)?, pg_op(24, wc, 0, 1)?)))
    }
    fn beyond_window_node(&mut self, sub: u64, wc: u64) -> Result<bool, SiftError> {
        let fl = pg_op(21, sub, 0, 2)?;
        if pg_op(1, fl, 0, 0)? != 1 || pg_op(9, pg_op(2, fl, 0, 0)?, 0, 0)? != LATEST_TAG_RTR {
            return Ok(true);
        }
        let tlist = pg_op(21, sub, 0, 1)?;
        for list in [pg_op(24, wc, 0, 0)?, pg_op(24, wc, 0, 1)?] {
            let n = pg_op(1, list, 0, 0)? as usize;
            for i in 0..n {
                let sgc = pg_op(2, list, 0, i as i64)?;
                let ex = pg_op(24, sgc, tlist, 3)?;
                if pg_op(9, ex, 0, 0)? != TAG_VAR {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn sub_cut_eligible(&mut self, sub: u64) -> Result<bool, SiftError> {
        let fl = pg_op(21, sub, 0, 9)?;
        let bad_bits = (1 << 3)
            | (1 << 4)
            | (1 << 5)
            | (1 << 7)
            | (1 << 9)
            | (1 << 10)
            | (1 << 13)
            | (1 << 14)
            | (1 << 15);
        Ok((fl & 1) != 0
            && (fl & bad_bits) == 0
            && pg_op(21, sub, 0, 7)? == 0
            && pg_op(21, sub, 0, 5)? == 0
            && pg_op(21, sub, 0, 6)? == 0
            && pg_op(21, sub, 0, 8)? == 0
            && !pg_bool(8, sub, 0, 0)?)
    }
    fn sgc_expr(&mut self, sgc: u64, tlist: u64) -> Result<u64, SiftError> {
        pg_op(24, sgc, tlist, 3)
    }
    fn expr_type_mod_texteq(&mut self, expr: u64) -> Result<(u32, i32, bool), SiftError> {
        let t = pg_op(6, expr, 0, 0)? as u32;
        let m = pg_i64(6, expr, 0, 1)? as i32;
        let teq = (t == TEXTOID || t == VARCHAROID) && pg_bool(25, pg_op(6, expr, 0, 2)?, 0, 8)?;
        Ok((t, m, teq))
    }
    fn expr_equal_image(&mut self, expr: u64) -> Result<bool, SiftError> {
        let t = pg_op(6, expr, 0, 0)?;
        let c = pg_op(6, expr, 0, 2)?;
        pg_bool(25, t, c, 9)
    }
    fn expr_equal(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        pg_bool(3, a, b, 0)
    }
    fn expr_col_shape(&mut self, expr: u64) -> Result<(bool, bool, bool, i32), SiftError> {
        let t = pg_op(6, expr, 0, 0)?;
        let arr_t = pg_op(25, t, 0, 6)?;
        let tf = pg_op(25, t, 0, 7)?;
        let arr_ok = arr_t != 0 && (tf & 1) == 0;
        let is_rt = (tf & 2) != 0;
        let is_re = pg_op(9, expr, 0, 0)? == LATEST_TAG_ROW_EXPR;
        let fc = if is_re { field_count_res(expr)? } else { 1 };
        Ok((arr_ok, is_rt, is_re, fc))
    }
    fn has_sgref(&mut self, sgref: u32, clause_list: u64) -> Result<bool, SiftError> {
        pg_bool(24, u64::from(sgref), clause_list, 4)
    }
    fn sgc_ref(&mut self, sgc: u64) -> Result<u32, SiftError> {
        Ok(pg_op(24, sgc, 0, 5)? as u32)
    }
    fn build_cut_query(
        &mut self,
        sub: u64,
        wc: u64,
        rn: u64,
        cut_kind: i32,
        cut_n: i32,
        keys: &[u64],
        cols: &[u64],
        nfields: i32,
    ) -> Result<u64, SiftError> {
        let sub_ptr = sub as usize as *mut c_void;
        let elem = if cols.len() == 1 {
            cols[0] as usize as *mut c_void
        } else {
            let mut rargs = ptr::null_mut();
            for &c in cols {
                if pg_op(9, c, 0, 0)? == LATEST_TAG_ROW_EXPR {
                    let ra = ca::GroupTarget {
                        arg1: c as usize as *mut c_void,
                        ..Default::default()
                    }
                    .run()?;
                    rargs = pg_list_concat(rargs, pg_list_copy(ra.arg3.cast())?)?;
                } else {
                    rargs = (pg_lappend(rargs, c as usize as *mut c_void)?).cast();
                }
            }
            let re = ca::Row {
                arg1: rargs.cast(),
                ..Default::default()
            }
            .run()?;
            re.arg2
        };
        let et = pg_op(6, elem as usize as u64, 0, 0)? as u32;
        let ec = pg_op(6, elem as usize as u64, 0, 2)? as u32;
        let arr_t = pg_op(25, u64::from(et), 0, 6)? as u32;
        let part = pg_op(24, wc, 0, 0)? as usize as *mut c_void;
        let ord = pg_op(24, wc, 0, 1)? as usize as *mut c_void;

        let mut gtlist = ptr::null_mut();
        let mut gnames = ptr::null_mut();
        for i in 0..pg_list_len(part.cast())? {
            let mut ta = ca::GroupTarget::default();

            ta.flag1 = true;
            ta.arg0 = sub_ptr;
            ta.arg1 = pg_list_nth(part.cast(), i)?;
            ta.index1 = (i + 1) as i32;
            ta.execute()?;
            gtlist = pg_lappend(gtlist, ta.arg3)?.cast();
            gnames = pg_lappend(gnames, ta.arg4)?.cast();
        }
        let mut arg_l = ca::GroupTarget::default();

        arg_l.flag2 = true;
        arg_l.arg1 = elem;
        arg_l.execute()?;
        let mut agg_args = arg_l.arg3;
        let mut agg_order = ptr::null_mut();
        let mut ridx = 0u32;
        for i in 0..pg_list_len(ord.cast())? {
            let o = pg_list_nth(ord.cast(), i)?;
            let sc = pg_op(4, o as usize as u64, 0, 0)? as usize as *mut c_void;
            ridx += 1;
            let mut ta = ca::GroupTarget::default();

            ta.flag1 = true;
            ta.flag2 = true;
            ta.arg0 = sub_ptr;
            ta.arg1 = o;
            ta.arg2 = sc;
            ta.index1 = (pg_list_len(agg_args.cast())? + 1) as i32;
            ta.oid1 = ridx;
            ta.execute()?;
            agg_args = pg_lappend(agg_args.cast(), ta.arg3)?;
            agg_order = pg_lappend(agg_order, sc)?.cast();
        }
        let mut ag = ca::Aggref::default();
        ag.oid1 = F_ARRAY_AGG_ANYNONARRAY;
        ag.oid2 = arr_t;
        ag.oid3 = ec;
        ag.oid4 = ec;
        ag.arg1 = agg_args;
        ag.arg2 = pg_lappend_oid(ptr::null_mut(), et)?;
        ag.arg3 = agg_order.cast();
        ag.index0 = -1;
        ag.execute()?;
        let aggref = ag.arg4;
        let arr_col = if cut_kind != SIFT_CUT_ROWS {
            let mut cm = ca::GroupTarget::default();

            cm.flag0 = true;
            cm.arg1 = aggref;
            cm.oid1 = cut_kind as u32;
            cm.index1 = cut_n;
            cm.execute()?;
            aggref
        } else {
            let mut sr = ca::Subscript::default();

            sr.oid1 = arr_t;
            sr.oid2 = et;
            sr.oid3 = ec;
            sr.index1 = cut_n;
            sr.arg1 = aggref;
            sr.execute()?;
            sr.arg2
        };
        let mut gq = ca::BuildGroupSubquery::default();

        gq.arg0 = sub_ptr;
        gq.arg1 = gtlist.cast();
        gq.arg2 = arr_col;
        gq.arg3 = part;
        gq.execute()?;
        let g_query = gq.arg4;

        let sub_tlist = pg_op(21, sub, 0, 1)? as usize as *const c_void;
        let mut top_tlist = ptr::null_mut();
        for i in 0..pg_list_len(sub_tlist.cast())? {
            let te = pg_list_nth(sub_tlist.cast(), i)?;
            let (e_u64, resjunk, _) = self.te_info(te as usize as u64)?;
            if resjunk && cut_kind == SIFT_CUT_ROWS {
                continue;
            }
            let new_expr = if te as usize as u64 == rn {
                if cut_kind != SIFT_CUT_ROWS {
                    pg_op(4, e_u64, 0, 0)? as usize as *mut c_void
                } else {
                    make_var_or_te(
                        2,
                        nfields + 1,
                        INT8OID,
                        -1,
                        0,
                        None,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        false,
                    )?
                }
            } else {
                let mut key_idx = None;
                for (ki, &kv) in keys.iter().enumerate() {
                    if pg_bool(3, kv, e_u64, 0)? {
                        key_idx = Some(ki);
                        break;
                    }
                }
                if let Some(ki) = key_idx {
                    let t = pg_op(6, e_u64, 0, 0)? as u32;
                    let m = pg_i64(6, e_u64, 0, 1)? as i32;
                    let co = pg_op(6, e_u64, 0, 2)? as u32;
                    make_var_or_te(
                        1,
                        (ki + 1) as i32,
                        t,
                        m,
                        co,
                        None,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        false,
                    )?
                } else {
                    let mut col_idx = 0usize;
                    for (ci, &cv) in cols.iter().enumerate() {
                        if pg_bool(3, cv, e_u64, 0)? {
                            col_idx = ci;
                            break;
                        }
                    }
                    let mut field = 1i32;
                    for &cv in &cols[..col_idx] {
                        field += field_count_res(cv)?;
                    }
                    if pg_op(9, e_u64, 0, 0)? == LATEST_TAG_ROW_EXPR {
                        let ra = ca::GroupTarget {
                            arg1: e_u64 as usize as *mut c_void,
                            ..Default::default()
                        }
                        .run()?;
                        let orig_args = ra.arg3;
                        let mut nargs = ptr::null_mut();
                        for j in 0..pg_list_len(orig_args.cast())? {
                            let arg = pg_list_nth(orig_args.cast(), j)? as usize as u64;
                            let t = pg_op(6, arg, 0, 0)? as u32;
                            let m = pg_i64(6, arg, 0, 1)? as i32;
                            let co = pg_op(6, arg, 0, 2)? as u32;
                            let v = make_var_or_te(
                                2,
                                field,
                                t,
                                m,
                                co,
                                None,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                false,
                            )?;
                            field += 1;
                            nargs = pg_lappend(nargs, v)?.cast();
                        }
                        let re = ca::Row {
                            arg1: nargs.cast(),
                            ..Default::default()
                        }
                        .run()?;
                        re.arg2
                    } else {
                        let t = pg_op(6, e_u64, 0, 0)? as u32;
                        let m = pg_i64(6, e_u64, 0, 1)? as i32;
                        let co = pg_op(6, e_u64, 0, 2)? as u32;
                        if cols.len() > 1 {
                            make_var_or_te(
                                2,
                                field,
                                t,
                                m,
                                co,
                                None,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                false,
                            )?
                        } else {
                            make_var_or_te(
                                2,
                                field,
                                t,
                                -1,
                                co,
                                (m != -1).then_some(m),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                false,
                            )?
                        }
                    }
                }
            };
            let new_te =
                make_var_or_te(0, 0, 0, 0, 0, None, te, new_expr, cut_kind == SIFT_CUT_ROWS)?;
            top_tlist = pg_lappend(top_tlist, new_te)?.cast();
        }
        let mut tq = ca::BuildUnnestProjection::default();

        tq.arg0 = g_query;
        tq.arg1 = gnames.cast();
        tq.arg2 = elem;
        tq.arg3 = top_tlist.cast();
        tq.arg4 = wc as usize as *mut c_void;
        tq.index1 = keys.len() as i32;
        tq.flag0 = cut_kind == SIFT_CUT_ROWS;
        tq.execute()?;
        Ok(tq.arg5 as usize as u64)
    }
    fn install_cut(
        &mut self,
        q: u64,
        rte: u64,
        new_sub: u64,
        drop_bounds: bool,
        keep_quals: &[u64],
    ) -> Result<(), SiftError> {
        let mut keep = ptr::null_mut();
        if drop_bounds {
            for &kq in keep_quals {
                keep = (pg_lappend(keep, kq as usize as *mut c_void)?).cast();
            }
        }
        let mut a = ca::Subquery::default();
        a.arg0 = q as usize as *mut c_void;
        a.arg1 = rte as usize as *mut c_void;
        a.arg2 = new_sub as usize as *mut c_void;
        a.arg3 = keep.cast();
        a.flag0 = drop_bounds;
        a.execute()
    }
    fn int4_const_zero(&mut self) -> Result<u64, SiftError> {
        let a = ca::IntConst::default().run()?;
        Ok(a.arg1 as usize as u64)
    }
    fn fvd_precheck(
        &mut self,
        q: u64,
    ) -> Result<Option<(u64, u64, u64, u64, u64, u32)>, SiftError> {
        let fl = pg_op(21, q, 0, 9)?;
        let dist = pg_op(21, q, 0, 5)?;
        let wlist = pg_op(21, q, 0, 4)?;
        if (fl & 1) == 0
            || (fl & ((1 << 7) | (1 << 6) | (1 << 8))) != 0
            || ((fl >> 2) & 1) == 0
            || dist == 0
            || pg_op(1, wlist, 0, 0)? != 1
        {
            return Ok(None);
        }
        let wc = pg_op(2, wlist, 0, 0)?;
        let part = pg_op(24, wc, 0, 0)?;
        let ord = pg_op(24, wc, 0, 1)?;
        let wmeta = pg_op(24, wc, 0, 2)?;
        let tlist = pg_op(21, q, 0, 1)?;
        if part == 0 || ord == 0 || (wmeta >> 32) == 0 || pg_bool(8, tlist, 0, 0)? {
            return Ok(None);
        }
        Ok(Some((
            wc,
            part,
            dist,
            pg_op(21, q, 0, 6)?,
            tlist,
            (wmeta & 0xffff_ffff) as u32,
        )))
    }
    fn te_is_first_value_var(&mut self, expr: u64, winref: u32) -> Result<bool, SiftError> {
        if pg_op(9, expr, 0, 0)? != LATEST_TAG_WINDOW_FUNC {
            return Ok(false);
        }
        let p = pg_op(24, expr, 0, 6)?;
        let args = pg_op(24, expr, 0, 7)?;
        Ok((p & 0xffff_ffff) as u32 == F_FIRST_VALUE
            && (p >> 33) as u32 == winref
            && pg_op(1, args, 0, 0)? == 1
            && pg_op(9, pg_op(2, args, 0, 0)?, 0, 0)? == TAG_VAR)
    }
    fn apply_fvd(&mut self, q: u64, wc: u64, outputs: &[u64]) -> Result<(), SiftError> {
        for &te in outputs {
            let _ = ca::Unwrap {
                arg1: te as usize as *mut c_void,
                ..Default::default()
            }
            .run()?;
        }
        let part = pg_op(24, wc, 0, 0)? as usize as *mut c_void;
        let ord = pg_op(24, wc, 0, 1)? as usize as *mut c_void;
        let mut sort = pg_op(21, q, 0, 6)? as usize as *mut c_void;
        let npart = pg_list_len(part.cast())?;
        for list in [part, ord] {
            for i in 0..pg_list_len(list.cast())? {
                let key = pg_list_nth(list.cast(), i)?;
                let sref = self.sgc_ref(key as usize as u64)?;
                if !self.has_sgref(sref, sort as usize as u64)? {
                    sort = pg_lappend(sort.cast(), key)?;
                }
            }
        }
        let mut fa = ca::Distinct::default();
        fa.arg0 = q as usize as *mut c_void;
        fa.arg1 = sort;
        fa.index0 = npart as i32;
        fa.execute()
    }
    fn topk_precheck(&mut self, q: u64) -> Result<Option<(i32, u64, u64)>, SiftError> {
        let a = ca::Limit {
            arg0: q as usize as *mut c_void,
            ..Default::default()
        }
        .run()?;
        let k = a.value0 as i32;
        if k <= 0 {
            return Ok(None);
        }
        Ok(Some((k, pg_op(21, q, 0, 1)?, pg_op(21, q, 0, 6)?)))
    }
    fn expr_is_plain_var(&mut self, expr: u64) -> Result<bool, SiftError> {
        if pg_op(9, expr, 0, 0)? != TAG_VAR {
            return Ok(false);
        }
        let v = pg_op(10, expr, 0, 0)?;
        let attno = ((v >> 16) & 0xffff) as i16;
        let lsup = ((v >> 32) & 0xffff) as u16;
        Ok(lsup == 0 && attno > 0)
    }
    fn topk_unique_check(
        &mut self,
        q: u64,
        sort_clause: u64,
        tlist: u64,
    ) -> Result<Option<bool>, SiftError> {
        let sc_list = sort_clause as usize as *const c_void;
        let nsc = pg_list_len(sc_list.cast())?;
        let mut keys = Vec::with_capacity(nsc);
        for i in 0..nsc {
            let sc = pg_list_nth(sc_list.cast(), i)?;
            let (_, eqop, _, _) = sgc_meta(sc)?;
            let v = pg_op(24, sc as usize as u64, tlist, 3)?;
            let vt = pg_op(6, v, 0, 0)? as u32;
            let vc = pg_op(6, v, 0, 2)? as u32;
            let tc = ca::Type {
                oid0: vt,
                ..Default::default()
            }
            .run()?;
            if eqop != tc.oid1 {
                return Ok(None);
            }
            if matches!(vt, INT2OID | INT4OID | INT8OID) {
                keys.push(CSiftAggKey {
                    expr: v as usize as *const c_void,
                    opno: eqop,
                    collid: vc,
                    null_safe: false,
                });
            }
        }
        if keys.is_empty() {
            return Ok(Some(false));
        }
        let rte = pg_op(22, q, 1, 0)?;
        let relid = pg_op(22, rte, 0, 2)? as u32;
        let mut ua = ca::Unique::default();
        ua.oid1 = relid;
        ua.index0 = keys.len() as i32;
        ua.arg1 = keys.as_ptr().cast_mut().cast();
        ua.execute()?;
        Ok(Some(ua.flag0))
    }
    fn grouped_topk_prepare(&mut self, sub: u64, unique: bool) -> Result<u64, SiftError> {
        let sub_ptr = sub as usize as *mut c_void;
        let part = pg_op(21, sub, 0, 7)? as usize as *mut c_void;
        let mut order = pg_op(21, sub, 0, 6)? as usize as *mut c_void;
        if !unique {
            let tlist = pg_op(21, sub, 0, 1)? as usize as *const c_void;
            for i in 0..pg_list_len(tlist.cast())? {
                let te = pg_list_nth(tlist.cast(), i)?;
                let (expr, resjunk, sref) = self.te_info(te as usize as u64)?;
                if resjunk || self.has_sgref(sref, part as usize as u64)? {
                    continue;
                }
                let et = pg_op(6, expr, 0, 0)? as u32;
                let mut ca = ca::WindowClause::default();
                ca.flag0 = true;
                ca.oid1 = et;
                ca.oid3 = sref;
                ca.arg1 = order;
                ca.execute()?;
                let eq = ca.oid2;
                if !ca.arg2.is_null() {
                    let (_, keq, _, _) = sgc_meta(ca.arg2)?;
                    if keq == eq {
                        continue;
                    }
                }
                let mut aa = ca::WindowClause::default();
                aa.flag0 = true;
                aa.flag1 = true;
                aa.oid1 = et;
                aa.arg0 = sub_ptr;
                aa.arg1 = te;
                aa.execute()?;
                order = pg_lappend(order.cast(), aa.arg2)?;
            }
        }
        let wa = ca::WindowClause {
            arg0: sub_ptr,
            arg1: order,
            ..Default::default()
        }
        .run()?;
        Ok(wa.arg2 as usize as u64)
    }
}

/// Rewrites top-K window cut query (`sift_agg_window_cut`).
pub unsafe extern "C" fn sift_agg_window_cut(q: *mut c_void) -> bool {
    rs_out(|| run_window_cut(&mut RsLatestHost, q as usize as u64))
}

/// Rewrites `SELECT DISTINCT first_value(...)` into `DISTINCT ON` (`sift_agg_first_value_distinct`).
pub unsafe extern "C" fn sift_agg_first_value_distinct(q: *mut c_void) -> bool {
    rs_out(|| run_first_value_distinct(&mut RsLatestHost, q as usize as u64))
}

/// Checks lateral subquery LIMIT K for grouped top-K (`sift_agg_topk_limit`).
///
/// # Safety
/// `unique` may be null or a valid writable pointer.
pub unsafe extern "C" fn sift_agg_topk_limit(s: *mut c_void, unique: *mut bool) -> i32 {
    rs_out(|| {
        let (k, u) = run_topk_limit(&mut RsLatestHost, s as usize as u64)?;
        if let (Some(uv), Some(out)) = (u, unsafe { unique.as_mut() }) {
            *out = uv;
        }
        Ok(k)
    })
}

/// Builds grouped top-K query (`sift_agg_grouped_topk`).
pub unsafe extern "C" fn sift_agg_grouped_topk(
    sub: *mut c_void,
    k: i32,
    unique: bool,
) -> *mut c_void {
    rs_out(|| {
        Ok(
            run_grouped_topk(&mut RsLatestHost, sub as usize as u64, k, unique)? as usize
                as *mut c_void,
        )
    })
}
