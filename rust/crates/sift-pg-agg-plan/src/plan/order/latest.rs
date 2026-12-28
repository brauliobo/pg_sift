use super::first_path::sgc_meta;
use crate::hooks::pg_children_iter;
use crate::hooks::pg_fields;
use crate::plan::consts::F_ARRAY_AGG_ANYNONARRAY;
use crate::plan::consts::PG_CATALOG_NAMESPACE;
use crate::plan::join::pg::u64_p;
use crate::plan::node::ca::{self, Request};
use crate::plan::node::snapshot;
use crate::plan::node::{
    INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID, pg_lappend, pg_lappend_oid, pg_list_concat,
    pg_list_copy, pg_list_len, pg_list_nth, rs_out,
};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_agg_vexpr::agg_root::order_row_bound;
use sift_col_am::order_latest::{
    LatestHost, SIFT_CUT_DENSE, SIFT_CUT_NONE, SIFT_CUT_RANK, SIFT_CUT_ROWS,
    run_first_value_distinct, run_grouped_topk, run_topk_limit, run_window_cut,
};
use sift_host::SiftError;
use sift_pg_core::sys::crt::host_cb as native_ast;
const F_ROW_NUMBER: u32 = 3100;
const F_RANK: u32 = 3101;
const F_DENSE_RANK: u32 = 3102;
const F_FIRST_VALUE: u32 = 3112;
use crate::plan::consts::TAG_VAR;
const LATEST_TAG_WINDOW_FUNC: u64 = 13;
const LATEST_TAG_RTR: u64 = 15;
const LATEST_TAG_JOIN_EXPR: u64 = 16;
const LATEST_TAG_ROW_EXPR: u64 = 18;
use crate::abi::sift_types::CSiftAggKey;
use crate::plan::consts::{JOIN_INNER, RTE_SUBQUERY_WORD as RTE_SUBQUERY};
/* ---- 2. src/agg/order/latest.c direct LatestHost implementation ---- */
struct RsLatestHost;
fn row_bound_res(qual: *mut PgNode, rti: u32) -> Result<Option<(i16, i64)>, SiftError> {
    if pg_fields::tag(qual.cast_const()) != 4 {
        return Ok(None);
    }
    let opno = (pg_fields::operator(qual.cast_const()) & 0xffff_ffff) as u32;
    let opfuncid = (pg_fields::operator(qual.cast_const()) >> 32) as u32;
    let args = pg_fields::op_args(qual.cast_const());
    if pg_fields::length(args.cast_const()) != 2 {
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
    let op_name = unsafe { CStr::from_ptr(ns_a.arg2.cast::<c_char>()) }
        .to_str()
        .unwrap_or("");
    let a0 = pg_fields::nth(args.cast_const(), 0).cast::<PgNode>();
    let a1 = pg_fields::nth(args.cast_const(), 1);
    let swapped = pg_fields::tag(a0.cast_const()) == 2;
    let (l, r) = if swapped {
        (a1.cast::<PgNode>(), a0)
    } else {
        (a0, a1.cast::<PgNode>())
    };
    if pg_fields::tag(l.cast_const()) != 1 || pg_fields::tag(r.cast_const()) != 2 {
        return Ok(None);
    }
    let vp = pg_fields::var_info(l.cast_const());
    let varno = (vp & 0xffff) as u32;
    let varattno = ((vp >> 16) & 0xffff) as i16;
    let lsup = ((vp >> 32) & 0xffff) as u32;
    let vt = native_ast::expr_type(l.cast_const())? as u32;
    if varno != rti || lsup != 0 || vt != INT8OID {
        return Ok(None);
    }
    let cp = pg_fields::const_info(r.cast_const());
    let ctype = (cp & 0xffff_ffff) as u32;
    let cnull = (cp >> 32) != 0;
    if cnull || (ctype != INT4OID && ctype != INT8OID) {
        return Ok(None);
    }
    let cv = snapshot::expression(r.cast())?;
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
        if pg_fields::tag(cur as *const _) == LATEST_TAG_WINDOW_FUNC {
            cnt += 1;
        }
        for ch in pg_children_iter(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(cnt)
}
fn field_count_res(expr: *mut PgNode) -> Result<i32, SiftError> {
    if pg_fields::tag(expr.cast_const()) != LATEST_TAG_ROW_EXPR {
        return Ok(1);
    }
    let a = ca::GroupTarget {
        arg1: expr.cast(),
        ..Default::default()
    }
    .run()?;
    Ok(pg_list_len(a.arg3.cast())? as i32)
}
struct MakeVarOrTeArgs {
    varno: u32,
    attno: i32,
    typid: u32,
    typmod: i32,
    coll: u32,
    relabel_mod: Option<i32>,
    template_te: *mut sift_abi::PgNode,
    override_expr: *mut sift_abi::PgNode,
    zero_sgref: bool,
}
fn make_var_or_te(
    MakeVarOrTeArgs {
        varno,
        attno,
        typid,
        typmod,
        coll,
        relabel_mod,
        template_te,
        override_expr,
        zero_sgref,
    }: MakeVarOrTeArgs,
) -> Result<*mut sift_abi::PgNode, SiftError> {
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
        Ok((native_ast::query_flags(q as *const _) & 3) == 3)
    }
    fn q_fromlist(&mut self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::fromlist(q as *const _))
    }
    fn q_quals_implicit(&mut self, q: u64) -> Result<u64, SiftError> {
        let raw = native_ast::quals(q as *const _) as usize as *mut PgNode;
        if raw.is_null() {
            return Ok(0);
        }
        native_ast::implicit(raw.cast_const())
    }
    fn list_len(&mut self, list: u64) -> Result<usize, SiftError> {
        Ok(pg_fields::length(list as *const _) as usize)
    }
    fn list_nth(&mut self, list: u64, idx: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(list as *const _, idx as i64))
    }
    fn node_is_rtr(&mut self, node: u64) -> Result<Option<u32>, SiftError> {
        if pg_fields::tag(node as *const _) != LATEST_TAG_RTR {
            return Ok(None);
        }
        Ok(Some(native_ast::rtindex(node as *const _) as u32))
    }
    fn node_is_inner_join(&mut self, node: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if pg_fields::tag(node as *const _) != LATEST_TAG_JOIN_EXPR
            || native_ast::join_type(node as *const _) != JOIN_INNER
        {
            return Ok(None);
        }
        Ok(Some((
            native_ast::join_left(node as *const _),
            native_ast::join_right(node as *const _),
        )))
    }
    fn rte_subquery_non_lateral(
        &mut self,
        q: u64,
        rti: u32,
    ) -> Result<Option<(u64, u64)>, SiftError> {
        let rte = pg_fields::rte(q as *const _, u32::from(rti)).cast::<PgNode>();
        let fl = native_ast::rte_flags(rte.cast_const())?;
        if (fl & 0xff) != RTE_SUBQUERY || ((fl >> 19) & 1) != 0 {
            return Ok(None);
        }
        let sub = pg_fields::subquery(rte.cast_const());
        Ok((!sub.is_null()).then_some(((rte) as usize as u64, (sub) as usize as u64)))
    }
    fn sub_has_window_funcs(&mut self, sub: u64) -> Result<bool, SiftError> {
        Ok(((native_ast::query_flags(sub as *const _) >> 2) & 1) != 0)
    }
    fn row_bound(&mut self, qual: u64, rti: u32) -> Result<Option<(i16, i64)>, SiftError> {
        row_bound_res(qual as usize as *mut PgNode, rti)
    }
    fn sub_tlist(&mut self, sub: u64) -> Result<u64, SiftError> {
        Ok(native_ast::targets(sub as *const _))
    }
    fn te_info(&mut self, te: u64) -> Result<(u64, bool, u32), SiftError> {
        let expr = pg_fields::target_expr(te as *const _).cast::<c_void>();
        let fl = pg_fields::target_info(te as *const _);
        Ok((
            (expr) as usize as u64,
            (fl & 1) != 0,
            ((fl >> 1) & 0xffff_ffff) as u32,
        ))
    }
    fn wf_cut_kind(&mut self, expr: u64) -> Result<i32, SiftError> {
        if pg_fields::tag(expr as *const _) != LATEST_TAG_WINDOW_FUNC {
            return Ok(SIFT_CUT_NONE);
        }
        let p = native_ast::window(expr as *const _);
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
        let wc = if pg_fields::tag(sub_or_wc as *const _) == 17 {
            let wlist = pg_fields::windows(sub_or_wc as *const _);
            if pg_fields::length(wlist) != 1 {
                return Ok(None);
            }
            pg_fields::nth(wlist, 0).cast::<PgNode>()
        } else {
            sub_or_wc as usize as *mut PgNode
        };
        Ok(Some((
            (wc) as usize as u64,
            native_ast::partition(wc.cast_const()),
            native_ast::order(wc.cast_const()),
        )))
    }
    fn beyond_window_node(&mut self, sub: u64, wc: u64) -> Result<bool, SiftError> {
        let fl = native_ast::fromlist(sub as *const _) as usize as *mut PgList;
        if pg_fields::length(fl.cast_const()) != 1
            || pg_fields::tag((pg_fields::nth(fl.cast_const(), 0)).cast()) != LATEST_TAG_RTR
        {
            return Ok(true);
        }
        let tlist = pg_fields::targets(sub as *const _).cast::<PgList>();
        for list in [
            native_ast::partition(wc as *const _) as usize as *mut PgList,
            native_ast::order(wc as *const _) as usize as *mut PgList,
        ] {
            let n = pg_fields::length(list.cast_const()) as usize;
            for i in 0..n {
                let sgc = pg_fields::nth(list.cast_const(), i as i64).cast::<PgNode>();
                let ex = native_ast::sort_expr(sgc.cast_const(), tlist.cast_const())? as usize
                    as *mut PgNode;
                if pg_fields::tag(ex.cast_const()) != TAG_VAR {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn sub_cut_eligible(&mut self, sub: u64) -> Result<bool, SiftError> {
        let fl = native_ast::query_flags(sub as *const _);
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
            && pg_fields::groups(sub as *const _).is_null()
            && pg_fields::distinct(sub as *const _).is_null()
            && pg_fields::sort(sub as *const _).is_null()
            && pg_fields::limit(sub as *const _).is_null()
            && !(native_ast::volatile(sub as *const _)? != 0))
    }
    fn sgc_expr(&mut self, sgc: u64, tlist: u64) -> Result<u64, SiftError> {
        native_ast::sort_expr(sgc as *const _, tlist as *const _)
    }
    fn expr_type_mod_texteq(&mut self, expr: u64) -> Result<(u32, i32, bool), SiftError> {
        let t = native_ast::expr_type(expr as *const _)? as u32;
        let m = (native_ast::typmod(expr as *const _)? as i64) as i32;
        let teq = (t == TEXTOID || t == VARCHAROID)
            && (native_ast::byte_equal((native_ast::collation(expr as *const _)?) as u32)? != 0);
        Ok((t, m, teq))
    }
    fn expr_equal_image(&mut self, expr: u64) -> Result<bool, SiftError> {
        let t = native_ast::expr_type(expr as *const _)?;
        let c = native_ast::collation(expr as *const _)?;
        native_ast::image_equal((t) as u32, (c) as u32).map(|value| value != 0)
    }
    fn expr_equal(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        native_ast::equal(a as *const _, b as *const _).map(|value| value != 0)
    }
    fn expr_col_shape(&mut self, expr: u64) -> Result<(bool, bool, bool, i32), SiftError> {
        let t = native_ast::expr_type(expr as *const _)?;
        let arr_t = native_ast::array_type((t) as u32)?;
        let tf = native_ast::type_flags((t) as u32)?;
        let arr_ok = arr_t != 0 && (tf & 1) == 0;
        let is_rt = (tf & 2) != 0;
        let is_re = pg_fields::tag(expr as *const _) == LATEST_TAG_ROW_EXPR;
        let fc = if is_re {
            field_count_res(expr as usize as *mut PgNode)?
        } else {
            1
        };
        Ok((arr_ok, is_rt, is_re, fc))
    }
    fn has_sgref(&mut self, sgref: u32, clause_list: u64) -> Result<bool, SiftError> {
        Ok(native_ast::has_sortref(u32::from(sgref), clause_list as *const _) != 0)
    }
    fn sgc_ref(&mut self, sgc: u64) -> Result<u32, SiftError> {
        Ok(native_ast::sortref(sgc as *const _) as u32)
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
        let sub_ptr = sub as usize as *mut sift_abi::PgNode;
        let elem = if cols.len() == 1 {
            cols[0] as usize as *mut sift_abi::PgNode
        } else {
            let mut rargs = ptr::null_mut();
            for &c in cols {
                if pg_fields::tag(c as *const _) == LATEST_TAG_ROW_EXPR {
                    let ra = ca::GroupTarget {
                        arg1: c as usize as *mut sift_abi::PgNode,
                        ..Default::default()
                    }
                    .run()?;
                    rargs = pg_list_concat(rargs, pg_list_copy(ra.arg3.cast())?)?;
                } else {
                    rargs = (pg_lappend(rargs, c as usize as *mut sift_abi::PgNode)?).cast();
                }
            }
            let re = ca::Row {
                arg1: rargs.cast(),
                ..Default::default()
            }
            .run()?;
            re.arg2
        };
        let et = native_ast::expr_type(elem as *const _)? as u32;
        let ec = native_ast::collation(elem as *const _)? as u32;
        let arr_t = native_ast::array_type(u32::from(et))? as u32;
        let part = native_ast::partition(wc as *const _) as usize as *mut sift_abi::PgNode;
        let ord = native_ast::order(wc as *const _) as usize as *mut sift_abi::PgNode;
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
            let sc = native_ast::copy(o as *const _)? as usize as *mut sift_abi::PgNode;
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
        let sub_tlist = pg_fields::targets(sub as *const _).cast_const();
        let mut top_tlist = ptr::null_mut();
        for i in 0..pg_list_len(sub_tlist.cast())? {
            let te = pg_list_nth(sub_tlist.cast(), i)?;
            let (e_u64, resjunk, _) = self.te_info((te) as usize as u64)?;
            if resjunk && cut_kind == SIFT_CUT_ROWS {
                continue;
            }
            let new_expr = if te == rn as usize as *mut sift_abi::PgNode {
                if cut_kind != SIFT_CUT_ROWS {
                    native_ast::copy(e_u64 as *const _)? as usize as *mut sift_abi::PgNode
                } else {
                    make_var_or_te(MakeVarOrTeArgs {
                        varno: 2,
                        attno: nfields + 1,
                        typid: INT8OID,
                        typmod: -1,
                        coll: 0,
                        relabel_mod: None,
                        template_te: ptr::null_mut(),
                        override_expr: ptr::null_mut(),
                        zero_sgref: false,
                    })?
                }
            } else {
                let mut key_idx = None;
                for (ki, &kv) in keys.iter().enumerate() {
                    if native_ast::equal(kv as *const _, e_u64 as *const _)? != 0 {
                        key_idx = Some(ki);
                        break;
                    }
                }
                if let Some(ki) = key_idx {
                    let t = native_ast::expr_type(e_u64 as *const _)? as u32;
                    let m = (native_ast::typmod(e_u64 as *const _)? as i64) as i32;
                    let co = native_ast::collation(e_u64 as *const _)? as u32;
                    make_var_or_te(MakeVarOrTeArgs {
                        varno: 1,
                        attno: (ki + 1) as i32,
                        typid: t,
                        typmod: m,
                        coll: co,
                        relabel_mod: None,
                        template_te: ptr::null_mut(),
                        override_expr: ptr::null_mut(),
                        zero_sgref: false,
                    })?
                } else {
                    let mut col_idx = 0usize;
                    for (ci, &cv) in cols.iter().enumerate() {
                        if native_ast::equal(cv as *const _, e_u64 as *const _)? != 0 {
                            col_idx = ci;
                            break;
                        }
                    }
                    let mut field = 1i32;
                    for &cv in &cols[..col_idx] {
                        field += field_count_res(cv as usize as *mut PgNode)?;
                    }
                    if pg_fields::tag(e_u64 as *const _) == LATEST_TAG_ROW_EXPR {
                        let ra = ca::GroupTarget {
                            arg1: e_u64 as usize as *mut sift_abi::PgNode,
                            ..Default::default()
                        }
                        .run()?;
                        let orig_args = ra.arg3;
                        let mut nargs = ptr::null_mut();
                        for j in 0..pg_list_len(orig_args.cast())? {
                            let arg = (pg_list_nth(orig_args.cast(), j)?).cast::<PgNode>();
                            let t = native_ast::expr_type(arg.cast_const())? as u32;
                            let m = (native_ast::typmod(arg.cast_const())? as i64) as i32;
                            let co = native_ast::collation(arg.cast_const())? as u32;
                            let v = make_var_or_te(MakeVarOrTeArgs {
                                varno: 2,
                                attno: field,
                                typid: t,
                                typmod: m,
                                coll: co,
                                relabel_mod: None,
                                template_te: ptr::null_mut(),
                                override_expr: ptr::null_mut(),
                                zero_sgref: false,
                            })?;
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
                        let t = native_ast::expr_type(e_u64 as *const _)? as u32;
                        let m = (native_ast::typmod(e_u64 as *const _)? as i64) as i32;
                        let co = native_ast::collation(e_u64 as *const _)? as u32;
                        if cols.len() > 1 {
                            make_var_or_te(MakeVarOrTeArgs {
                                varno: 2,
                                attno: field,
                                typid: t,
                                typmod: m,
                                coll: co,
                                relabel_mod: None,
                                template_te: ptr::null_mut(),
                                override_expr: ptr::null_mut(),
                                zero_sgref: false,
                            })?
                        } else {
                            make_var_or_te(MakeVarOrTeArgs {
                                varno: 2,
                                attno: field,
                                typid: t,
                                typmod: -1,
                                coll: co,
                                relabel_mod: (m != -1).then_some(m),
                                template_te: ptr::null_mut(),
                                override_expr: ptr::null_mut(),
                                zero_sgref: false,
                            })?
                        }
                    }
                }
            };
            let new_te = make_var_or_te(MakeVarOrTeArgs {
                varno: 0,
                attno: 0,
                typid: 0,
                typmod: 0,
                coll: 0,
                relabel_mod: None,
                template_te: te,
                override_expr: new_expr,
                zero_sgref: cut_kind == SIFT_CUT_ROWS,
            })?;
            top_tlist = pg_lappend(top_tlist, new_te)?.cast();
        }
        let mut tq = ca::BuildUnnestProjection::default();
        tq.arg0 = g_query;
        tq.arg1 = gnames.cast();
        tq.arg2 = elem;
        tq.arg3 = top_tlist.cast();
        tq.arg4 = wc as usize as *mut sift_abi::PgNode;
        tq.index1 = keys.len() as i32;
        tq.flag0 = cut_kind == SIFT_CUT_ROWS;
        tq.execute()?;
        Ok((tq.arg5) as usize as u64)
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
                keep = (pg_lappend(keep, kq as usize as *mut sift_abi::PgNode)?).cast();
            }
        }
        let mut a = ca::Subquery::default();
        a.arg0 = q as usize as *mut sift_abi::PgNode;
        a.arg1 = rte as usize as *mut sift_abi::PgNode;
        a.arg2 = new_sub as usize as *mut sift_abi::PgNode;
        a.arg3 = keep.cast();
        a.flag0 = drop_bounds;
        a.execute()
    }
    fn int4_const_zero(&mut self) -> Result<u64, SiftError> {
        let a = ca::IntConst::default().run()?;
        Ok((a.arg1) as usize as u64)
    }
    fn fvd_precheck(
        &mut self,
        q: u64,
    ) -> Result<Option<(u64, u64, u64, u64, u64, u32)>, SiftError> {
        let fl = native_ast::query_flags(q as *const _);
        let dist = pg_fields::distinct(q as *const _);
        let wlist = pg_fields::windows(q as *const _);
        if (fl & 1) == 0
            || (fl & ((1 << 7) | (1 << 6) | (1 << 8))) != 0
            || ((fl >> 2) & 1) == 0
            || dist.is_null()
            || pg_fields::length(wlist) != 1
        {
            return Ok(None);
        }
        let wc = pg_fields::nth(wlist, 0).cast::<PgNode>();
        let part = native_ast::partition(wc.cast_const());
        let ord = native_ast::order(wc.cast_const());
        let wmeta = native_ast::frame(wc.cast_const());
        let tlist = pg_fields::targets(q as *const _).cast::<PgNode>();
        if part == 0
            || ord == 0
            || (wmeta >> 32) == 0
            || (native_ast::volatile(tlist.cast_const())? != 0)
        {
            return Ok(None);
        }
        Ok(Some((
            (wc) as usize as u64,
            part,
            (dist) as usize as u64,
            native_ast::sort(q as *const _),
            (tlist) as usize as u64,
            (wmeta & 0xffff_ffff) as u32,
        )))
    }
    fn te_is_first_value_var(&mut self, expr: u64, winref: u32) -> Result<bool, SiftError> {
        if pg_fields::tag(expr as *const _) != LATEST_TAG_WINDOW_FUNC {
            return Ok(false);
        }
        let p = native_ast::window(expr as *const _);
        let args = native_ast::window_args(expr as *const _) as usize as *mut PgList;
        Ok((p & 0xffff_ffff) as u32 == F_FIRST_VALUE
            && (p >> 33) as u32 == winref
            && pg_fields::length(args.cast_const()) == 1
            && pg_fields::tag((pg_fields::nth(args.cast_const(), 0)).cast()) == TAG_VAR)
    }
    fn apply_fvd(&mut self, q: u64, wc: u64, outputs: &[u64]) -> Result<(), SiftError> {
        for &te in outputs {
            let _ = ca::Unwrap {
                arg1: te as usize as *mut sift_abi::PgNode,
                ..Default::default()
            }
            .run()?;
        }
        let part = native_ast::partition(wc as *const _) as usize as *mut sift_abi::PgNode;
        let ord = native_ast::order(wc as *const _) as usize as *mut sift_abi::PgNode;
        let mut sort = pg_fields::sort(q as *const _).cast::<c_void>();
        let npart = pg_list_len(part.cast())?;
        for list in [part, ord] {
            for i in 0..pg_list_len(list.cast())? {
                let key = pg_list_nth(list.cast(), i)?;
                let sref = self.sgc_ref(key as usize as u64)?;
                if !self.has_sgref(sref, sort as usize as u64)? {
                    sort = pg_lappend(sort.cast(), key)?.cast();
                }
            }
        }
        let mut fa = ca::Distinct::default();
        fa.arg0 = q as usize as *mut sift_abi::PgNode;
        fa.arg1 = sort.cast();
        fa.index0 = npart as i32;
        fa.execute()
    }
    fn topk_precheck(&mut self, q: u64) -> Result<Option<(i32, u64, u64)>, SiftError> {
        let a = ca::Limit {
            arg0: q as usize as *mut sift_abi::PgNode,
            ..Default::default()
        }
        .run()?;
        let k = a.value0 as i32;
        if k <= 0 {
            return Ok(None);
        }
        Ok(Some((
            k,
            native_ast::targets(q as *const _),
            native_ast::sort(q as *const _),
        )))
    }
    fn expr_is_plain_var(&mut self, expr: u64) -> Result<bool, SiftError> {
        if pg_fields::tag(expr as *const _) != TAG_VAR {
            return Ok(false);
        }
        let v = pg_fields::var_info(expr as *const _);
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
        let sc_list = sort_clause as usize as *const sift_abi::PgNode;
        let nsc = pg_list_len(sc_list.cast())?;
        let mut keys = Vec::with_capacity(nsc);
        for i in 0..nsc {
            let sc = pg_list_nth(sc_list.cast(), i)?;
            let (_, eqop, _, _) = sgc_meta(sc)?;
            let v =
                native_ast::sort_expr(sc as *const _, tlist as *const _)? as usize as *mut PgNode;
            let vt = native_ast::expr_type(v.cast_const())? as u32;
            let vc = native_ast::collation(v.cast_const())? as u32;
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
                    expr: v.cast(),
                    opno: eqop,
                    collid: vc,
                    null_safe: false,
                });
            }
        }
        if keys.is_empty() {
            return Ok(Some(false));
        }
        let rte = pg_fields::rte(q as *const _, 1).cast::<PgNode>();
        let relid = pg_fields::relid(rte.cast_const()) as u32;
        let mut ua = ca::Unique::default();
        ua.oid1 = relid;
        ua.index0 = keys.len() as i32;
        ua.arg1 = keys.as_ptr().cast_mut().cast();
        ua.execute()?;
        Ok(Some(ua.flag0))
    }
    fn grouped_topk_prepare(&mut self, sub: u64, unique: bool) -> Result<u64, SiftError> {
        let sub_ptr = sub as usize as *mut sift_abi::PgNode;
        let part = pg_fields::groups(sub as *const _);
        let mut order = pg_fields::sort(sub as *const _).cast::<c_void>();
        if !unique {
            let tlist = pg_fields::targets(sub as *const _).cast_const();
            for i in 0..pg_list_len(tlist.cast())? {
                let te = pg_list_nth(tlist.cast(), i)?;
                let (expr, resjunk, sref) = self.te_info((te) as usize as u64)?;
                if resjunk || native_ast::has_sortref(sref, part) != 0 {
                    continue;
                }
                let et = native_ast::expr_type(expr as *const _)? as u32;
                let mut ca = ca::WindowClause::default();
                ca.flag0 = true;
                ca.oid1 = et;
                ca.oid3 = sref;
                ca.arg1 = order.cast();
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
                order = pg_lappend(order.cast(), aa.arg2)?.cast();
            }
        }
        let wa = ca::WindowClause {
            arg0: sub_ptr,
            arg1: order.cast(),
            ..Default::default()
        }
        .run()?;
        Ok(u64_p(wa.arg2))
    }
}
pub unsafe extern "C" fn sift_agg_window_cut(q: *mut c_void) -> bool {
    rs_out(|| run_window_cut(&mut RsLatestHost, u64_p(q)))
}
pub unsafe extern "C" fn sift_agg_first_value_distinct(q: *mut c_void) -> bool {
    rs_out(|| run_first_value_distinct(&mut RsLatestHost, u64_p(q)))
}
pub unsafe extern "C" fn sift_agg_topk_limit(s: *mut c_void, unique: *mut bool) -> i32 {
    rs_out(|| {
        let (k, u) = run_topk_limit(&mut RsLatestHost, u64_p(s))?;
        if let (Some(uv), Some(out)) = (u, unsafe { unique.as_mut() }) {
            *out = uv;
        }
        Ok(k)
    })
}
pub unsafe extern "C" fn sift_agg_grouped_topk(
    sub: *mut c_void,
    k: i32,
    unique: bool,
) -> *mut c_void {
    (rs_out(|| {
        Ok(
            run_grouped_topk(&mut RsLatestHost, u64_p(sub), k, unique)? as usize
                as *mut sift_abi::PgNode,
        )
    }))
    .cast()
}
