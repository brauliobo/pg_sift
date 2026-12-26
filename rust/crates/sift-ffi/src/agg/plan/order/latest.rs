//! Direct Rust `LatestHost` for window cut, first_value distinct, and grouped top-K.

use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_agg_vexpr::agg_root::order_row_bound;
use sift_col_am::order_latest::{
    LatestHost, SIFT_CUT_DENSE, SIFT_CUT_NONE, SIFT_CUT_RANK, SIFT_CUT_ROWS,
    run_first_value_distinct, run_grouped_topk, run_topk_limit, run_window_cut,
};
use sift_host::SiftError;

use crate::r3_core_ffi::host_cb::{pg_bool, pg_children, pg_i64, pg_op};

use super::first_path::sgc_meta;
use crate::agg::plan::node::{
    CoreAArgs, INT2OID, INT4OID, INT8OID, PG_CATALOG_NAMESPACE, TEXTOID, VARCHAROID, ca_op,
    pg_lappend, pg_lappend_oid, pg_list_concat, pg_list_copy, pg_list_len, pg_list_nth, rs_out,
};

const F_ARRAY_AGG_ANYNONARRAY: u32 = 2335;
const F_ROW_NUMBER: u32 = 3100;
const F_RANK: u32 = 3101;
const F_DENSE_RANK: u32 = 3102;
const F_FIRST_VALUE: u32 = 3112;
use crate::agg::plan::consts::TAG_VAR;
const TAG_WINDOW_FUNC: u64 = 13;
const TAG_RTR: u64 = 15;
const TAG_JOIN_EXPR: u64 = 16;
const TAG_ROW_EXPR: u64 = 18;
const RTE_SUBQUERY: u64 = 1;
use crate::agg::plan::consts::JOIN_INNER;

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
    let mut ns_a = CoreAArgs::default();
    ns_a.w[0] = 1;
    ns_a.w[4] = opfuncid;
    ns_a.w[2] = opno;
    ca_op(17, &mut ns_a)?;
    if ns_a.w[2] != PG_CATALOG_NAMESPACE || ns_a.p[2].is_null() {
        return Ok(None);
    }
    // SAFETY: `get_opname` returns a valid C string.
    let op_name = unsafe { CStr::from_ptr(ns_a.p[2].cast::<c_char>()) }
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
    let cv = crate::agg::plan::node::ca_call(22, 5, 0, r as usize as *mut c_void, ptr::null_mut())?;
    let n = if ctype == INT4OID {
        i64::from(cv.u[0] as i32)
    } else {
        cv.u[0] as i64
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
        if pg_op(9, cur, 0, 0)? == TAG_WINDOW_FUNC {
            cnt += 1;
        }
        for ch in pg_children(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(cnt)
}

fn field_count_res(expr: u64) -> Result<i32, SiftError> {
    if pg_op(9, expr, 0, 0)? != TAG_ROW_EXPR {
        return Ok(1);
    }
    let a =
        crate::agg::plan::node::ca_call(33, 4, 5, ptr::null_mut(), expr as usize as *mut c_void)?;
    Ok(pg_list_len(a.p[3])? as i32)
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
    let mut a = CoreAArgs::default();
    a.w[0] = 4;
    a.s[0] = 2;
    a.w[1] = varno;
    a.s[1] = attno;
    a.w[2] = typid;
    a.s[2] = typmod;
    a.w[3] = coll;
    if let Some(rm) = relabel_mod {
        a.b[0] = true;
        a.s[3] = rm;
    }
    a.p[1] = template_te;
    a.p[2] = override_expr;
    a.b[1] = zero_sgref;
    ca_op(33, &mut a)?;
    Ok(a.p[3])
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
        if pg_op(9, node, 0, 0)? != TAG_RTR {
            return Ok(None);
        }
        Ok(Some(pg_op(23, node, 0, 0)? as u32))
    }
    fn node_is_inner_join(&mut self, node: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if pg_op(9, node, 0, 0)? != TAG_JOIN_EXPR || pg_op(23, node, 0, 1)? != JOIN_INNER {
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
        if pg_op(9, expr, 0, 0)? != TAG_WINDOW_FUNC {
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
        if pg_op(1, fl, 0, 0)? != 1 || pg_op(9, pg_op(2, fl, 0, 0)?, 0, 0)? != TAG_RTR {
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
        let is_re = pg_op(9, expr, 0, 0)? == TAG_ROW_EXPR;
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
                if pg_op(9, c, 0, 0)? == TAG_ROW_EXPR {
                    let ra = crate::agg::plan::node::ca_call(
                        33,
                        4,
                        5,
                        ptr::null_mut(),
                        c as usize as *mut c_void,
                    )?;
                    rargs = pg_list_concat(rargs, pg_list_copy(ra.p[3])?)?;
                } else {
                    rargs = pg_lappend(rargs, c as usize as *mut c_void)?;
                }
            }
            let re = crate::agg::plan::node::ca_call(33, 4, 0, ptr::null_mut(), rargs)?;
            re.p[2]
        };
        let et = pg_op(6, elem as usize as u64, 0, 0)? as u32;
        let ec = pg_op(6, elem as usize as u64, 0, 2)? as u32;
        let arr_t = pg_op(25, u64::from(et), 0, 6)? as u32;
        let part = pg_op(24, wc, 0, 0)? as usize as *mut c_void;
        let ord = pg_op(24, wc, 0, 1)? as usize as *mut c_void;

        let mut gtlist = ptr::null_mut();
        let mut gnames = ptr::null_mut();
        for i in 0..pg_list_len(part)? {
            let mut ta = CoreAArgs::default();
            ta.w[0] = 4;
            ta.s[0] = 5;
            ta.b[1] = true;
            ta.p[0] = sub_ptr;
            ta.p[1] = pg_list_nth(part, i)?;
            ta.s[1] = (i + 1) as i32;
            ca_op(33, &mut ta)?;
            gtlist = pg_lappend(gtlist, ta.p[3])?;
            gnames = pg_lappend(gnames, ta.p[4])?;
        }
        let mut arg_l = CoreAArgs::default();
        arg_l.w[0] = 4;
        arg_l.s[0] = 5;
        arg_l.b[2] = true;
        arg_l.p[1] = elem;
        ca_op(33, &mut arg_l)?;
        let mut agg_args = arg_l.p[3];
        let mut agg_order = ptr::null_mut();
        let mut ridx = 0u32;
        for i in 0..pg_list_len(ord)? {
            let o = pg_list_nth(ord, i)?;
            let sc = pg_op(4, o as usize as u64, 0, 0)? as usize as *mut c_void;
            ridx += 1;
            let mut ta = CoreAArgs::default();
            ta.w[0] = 4;
            ta.s[0] = 5;
            ta.b[1] = true;
            ta.b[2] = true;
            ta.p[0] = sub_ptr;
            ta.p[1] = o;
            ta.p[2] = sc;
            ta.s[1] = (pg_list_len(agg_args)? + 1) as i32;
            ta.w[1] = ridx;
            ca_op(33, &mut ta)?;
            agg_args = pg_lappend(agg_args, ta.p[3])?;
            agg_order = pg_lappend(agg_order, sc)?;
        }
        let mut ag = CoreAArgs::default();
        ag.w[0] = 1;
        ag.w[1] = F_ARRAY_AGG_ANYNONARRAY;
        ag.w[2] = arr_t;
        ag.w[3] = ec;
        ag.w[4] = ec;
        ag.p[1] = agg_args;
        ag.p[2] = pg_lappend_oid(ptr::null_mut(), et)?;
        ag.p[3] = agg_order;
        ag.s[0] = -1;
        ca_op(25, &mut ag)?;
        let aggref = ag.p[4];
        let arr_col = if cut_kind != SIFT_CUT_ROWS {
            let mut cm = CoreAArgs::default();
            cm.w[0] = 4;
            cm.s[0] = 5;
            cm.b[0] = true;
            cm.p[1] = aggref;
            cm.w[1] = cut_kind as u32;
            cm.s[1] = cut_n;
            ca_op(33, &mut cm)?;
            aggref
        } else {
            let mut sr = CoreAArgs::default();
            sr.w[0] = 4;
            sr.s[0] = 1;
            sr.w[1] = arr_t;
            sr.w[2] = et;
            sr.w[3] = ec;
            sr.s[1] = cut_n;
            sr.p[1] = aggref;
            ca_op(33, &mut sr)?;
            sr.p[2]
        };
        let mut gq = CoreAArgs::default();
        gq.w[0] = 4;
        gq.s[0] = 3;
        gq.p[0] = sub_ptr;
        gq.p[1] = gtlist;
        gq.p[2] = arr_col;
        gq.p[3] = part;
        ca_op(33, &mut gq)?;
        let g_query = gq.p[4];

        let sub_tlist = pg_op(21, sub, 0, 1)? as usize as *const c_void;
        let mut top_tlist = ptr::null_mut();
        for i in 0..pg_list_len(sub_tlist)? {
            let te = pg_list_nth(sub_tlist, i)?;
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
                    if pg_op(9, e_u64, 0, 0)? == TAG_ROW_EXPR {
                        let ra = crate::agg::plan::node::ca_call(
                            33,
                            4,
                            5,
                            ptr::null_mut(),
                            e_u64 as usize as *mut c_void,
                        )?;
                        let orig_args = ra.p[3];
                        let mut nargs = ptr::null_mut();
                        for j in 0..pg_list_len(orig_args)? {
                            let arg = pg_list_nth(orig_args, j)? as usize as u64;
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
                            nargs = pg_lappend(nargs, v)?;
                        }
                        let re = crate::agg::plan::node::ca_call(33, 4, 0, ptr::null_mut(), nargs)?;
                        re.p[2]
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
            top_tlist = pg_lappend(top_tlist, new_te)?;
        }
        let mut tq = CoreAArgs::default();
        tq.w[0] = 4;
        tq.s[0] = 4;
        tq.p[0] = g_query;
        tq.p[1] = gnames;
        tq.p[2] = elem;
        tq.p[3] = top_tlist;
        tq.p[4] = wc as usize as *mut c_void;
        tq.s[1] = keys.len() as i32;
        tq.b[0] = cut_kind == SIFT_CUT_ROWS;
        ca_op(33, &mut tq)?;
        Ok(tq.p[5] as usize as u64)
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
                keep = pg_lappend(keep, kq as usize as *mut c_void)?;
            }
        }
        let mut a = CoreAArgs::default();
        a.w[0] = 5;
        a.p[0] = q as usize as *mut c_void;
        a.p[1] = rte as usize as *mut c_void;
        a.p[2] = new_sub as usize as *mut c_void;
        a.p[3] = keep;
        a.b[0] = drop_bounds;
        ca_op(33, &mut a)
    }
    fn int4_const_zero(&mut self) -> Result<u64, SiftError> {
        let a = crate::agg::plan::node::ca_call(33, 3, 0, ptr::null_mut(), ptr::null_mut())?;
        Ok(a.p[1] as usize as u64)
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
        if pg_op(9, expr, 0, 0)? != TAG_WINDOW_FUNC {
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
            let _ = crate::agg::plan::node::ca_call(
                33,
                6,
                0,
                ptr::null_mut(),
                te as usize as *mut c_void,
            )?;
        }
        let part = pg_op(24, wc, 0, 0)? as usize as *mut c_void;
        let ord = pg_op(24, wc, 0, 1)? as usize as *mut c_void;
        let mut sort = pg_op(21, q, 0, 6)? as usize as *mut c_void;
        let npart = pg_list_len(part)?;
        for list in [part, ord] {
            for i in 0..pg_list_len(list)? {
                let key = pg_list_nth(list, i)?;
                let (sref, _, _, _) = sgc_meta(key)?;
                let mut ca = CoreAArgs::default();
                ca.w[0] = 2;
                ca.b[0] = true;
                ca.w[3] = sref;
                ca.p[1] = sort;
                ca_op(33, &mut ca)?;
                if ca.p[2].is_null() {
                    sort = pg_lappend(sort, key)?;
                }
            }
        }
        let mut fa = CoreAArgs::default();
        fa.w[0] = 7;
        fa.p[0] = q as usize as *mut c_void;
        fa.p[1] = sort;
        fa.s[0] = npart as i32;
        ca_op(33, &mut fa)
    }
    fn topk_precheck(&mut self, q: u64) -> Result<Option<(i32, u64, u64)>, SiftError> {
        let a =
            crate::agg::plan::node::ca_call(33, 0, 0, q as usize as *mut c_void, ptr::null_mut())?;
        let k = a.u[0] as i32;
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
        let nsc = pg_list_len(sc_list)?;
        let mut keys = Vec::with_capacity(nsc);
        for i in 0..nsc {
            let sc = pg_list_nth(sc_list, i)?;
            let (_, eqop, _, _) = sgc_meta(sc)?;
            let v = pg_op(24, sc as usize as u64, tlist, 3)?;
            let vt = pg_op(6, v, 0, 0)? as u32;
            let vc = pg_op(6, v, 0, 2)? as u32;
            let tc = crate::agg::plan::node::ca_call(7, vt, 0, ptr::null_mut(), ptr::null_mut())?;
            if eqop != tc.w[1] {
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
        let mut ua = CoreAArgs::default();
        ua.w[0] = 1;
        ua.w[1] = relid;
        ua.s[0] = keys.len() as i32;
        ua.p[1] = keys.as_ptr().cast_mut().cast();
        ca_op(33, &mut ua)?;
        Ok(Some(ua.b[0]))
    }
    fn grouped_topk_prepare(&mut self, sub: u64, unique: bool) -> Result<u64, SiftError> {
        let sub_ptr = sub as usize as *mut c_void;
        let part = pg_op(21, sub, 0, 7)? as usize as *mut c_void;
        let mut order = pg_op(21, sub, 0, 6)? as usize as *mut c_void;
        if !unique {
            let tlist = pg_op(21, sub, 0, 1)? as usize as *const c_void;
            for i in 0..pg_list_len(tlist)? {
                let te = pg_list_nth(tlist, i)?;
                let (expr, resjunk, sref) = self.te_info(te as usize as u64)?;
                if resjunk || self.has_sgref(sref, part as usize as u64)? {
                    continue;
                }
                let et = pg_op(6, expr, 0, 0)? as u32;
                let mut ca = CoreAArgs::default();
                ca.w[0] = 2;
                ca.b[0] = true;
                ca.w[1] = et;
                ca.w[3] = sref;
                ca.p[1] = order;
                ca_op(33, &mut ca)?;
                let eq = ca.w[2];
                if !ca.p[2].is_null() {
                    let (_, keq, _, _) = sgc_meta(ca.p[2])?;
                    if keq == eq {
                        continue;
                    }
                }
                let mut aa = CoreAArgs::default();
                aa.w[0] = 2;
                aa.b[0] = true;
                aa.b[1] = true;
                aa.w[1] = et;
                aa.p[0] = sub_ptr;
                aa.p[1] = te;
                ca_op(33, &mut aa)?;
                order = pg_lappend(order, aa.p[2])?;
            }
        }
        let wa = crate::agg::plan::node::ca_call(33, 2, 0, sub_ptr, order)?;
        Ok(wa.p[2] as usize as u64)
    }
}

/// Rewrites top-K window cut query (`sift_agg_window_cut`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_cut(q: *mut c_void) -> bool {
    rs_out(|| run_window_cut(&mut RsLatestHost, q as usize as u64))
}

/// Rewrites `SELECT DISTINCT first_value(...)` into `DISTINCT ON` (`sift_agg_first_value_distinct`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_first_value_distinct(q: *mut c_void) -> bool {
    rs_out(|| run_first_value_distinct(&mut RsLatestHost, q as usize as u64))
}

/// Checks lateral subquery LIMIT K for grouped top-K (`sift_agg_topk_limit`).
///
/// # Safety
/// `unique` may be null or a valid writable pointer.
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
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
