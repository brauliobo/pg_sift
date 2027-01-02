use super::first_path::sgc_meta;
use crate::hooks::{pg_children_iter, pg_fields};
use crate::pg::{node_ptr, opt_abi, planner_list, planner_node, u64_ptr};
use crate::plan::consts::{F_ARRAY_AGG_ANYNONARRAY, PG_CATALOG_NAMESPACE};
use crate::plan::join::pg::u64_p;
use crate::plan::node::ca::{self, GroupTargetOp, WindowClauseOp};
use sift_pg_base::pg::{build::PgListBuf, context};

use crate::plan::node::{INT2OID, INT4OID, INT8OID, TEXTOID, VARCHAROID, pg_list_len};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::{PgList, PgNode};
use sift_agg_vexpr::agg_root::order_row_bound;
use sift_col_am::order_latest::{
    LatestHost, SIFT_CUT_DENSE, SIFT_CUT_NONE, SIFT_CUT_RANK, SIFT_CUT_ROWS, run_first_value_distinct,
    run_grouped_topk, run_topk_limit, run_window_cut,
};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{Const, Node, OpExpr, Query, RangeTblEntry, RowExpr, SortGroupClause, TargetEntry, Var};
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
fn row_bound_res(qual: PgRef<'_, Node>, rti: u32) -> Result<Option<(i16, i64)>, SiftError> {
    let Some(op) = qual.cast::<OpExpr>() else {
        return Ok(None);
    };
    let args = op.args();
    if args.len() != 2 {
        return Ok(None);
    }
    let ns_a = ca::column_op(1, 0, op.opno(), 0, op.opfuncid(), 0)?;
    if ns_a.oid2 != PG_CATALOG_NAMESPACE || ns_a.arg2.is_null() {
        return Ok(None);
    }
    let op_name = unsafe { sift_pg_base::cstr::cstr_lossy(ns_a.arg2.cast::<c_char>()) }.into_owned();
    let (Some(a0), Some(a1)) = (args.get(0), args.get(1)) else {
        return Ok(None);
    };
    let (var, cn, swapped) = match (a0.cast::<Var>(), a1.cast::<Const>(), a0.cast::<Const>(), a1.cast::<Var>()) {
        (Some(v), Some(c), _, _) => (v, c, false),
        (_, _, Some(c), Some(v)) => (v, c, true),
        _ => return Ok(None),
    };
    if var.varno() as u32 != rti || var.varlevelsup() != 0 || var.vartype() != INT8OID || cn.constisnull() {
        return Ok(None);
    }
    let n = match cn.consttype() {
        INT4OID => i64::from(cn.constvalue() as i32),
        INT8OID => cn.constvalue() as i64,
        _ => return Ok(None),
    };
    let b = order_row_bound(&op_name, swapped, n);
    Ok((b > 0).then_some((var.varattno(), b)))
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
        if pg_fields::tag(planner_node(&node_ptr(cur))) == LATEST_TAG_WINDOW_FUNC {
            cnt += 1;
        }
        for ch in pg_children_iter(cur, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(cnt)
}
fn field_count_res(expr: PgRef<'_, Node>) -> i32 {
    expr.cast::<RowExpr>().map_or(1, |r| r.args().len() as i32)
}
impl LatestHost for RsLatestHost {
    fn q_quals_implicit(&mut self, q: u64) -> Result<u64, SiftError> {
        let raw = node_ptr(native_ast::quals(q as *const _));
        if raw.is_null() {
            return Ok(0);
        }
        native_ast::implicit(raw.cast_const())
    }
    fn node_is_rtr(&mut self, node: u64) -> Result<Option<u32>, SiftError> {
        if pg_fields::tag(planner_node(&node_ptr(node))) != LATEST_TAG_RTR {
            return Ok(None);
        }
        Ok(Some(native_ast::rtindex(node as *const _) as u32))
    }
    fn node_is_inner_join(&mut self, node: u64) -> Result<Option<(u64, u64)>, SiftError> {
        if pg_fields::tag(planner_node(&node_ptr(node))) != LATEST_TAG_JOIN_EXPR
            || native_ast::join_type(node as *const _) != JOIN_INNER
        {
            return Ok(None);
        }
        Ok(Some((native_ast::join_left(node as *const _), native_ast::join_right(node as *const _))))
    }
    fn rte_subquery_non_lateral(&mut self, q: u64, rti: u32) -> Result<Option<(u64, u64)>, SiftError> {
        let rte = pg_fields::rte(planner_node(&node_ptr(q)), u32::from(rti)).as_ptr().cast::<PgNode>();
        let fl = native_ast::rte_flags(rte.cast_const())?;
        if (fl & 0xff) != RTE_SUBQUERY || ((fl >> 19) & 1) != 0 {
            return Ok(None);
        }
        let sub = pg_fields::subquery(planner_node(&rte.cast())).as_ptr();
        Ok((!sub.is_null()).then_some(((rte) as usize as u64, (sub) as usize as u64)))
    }
    fn te_info(&mut self, te: u64) -> Result<(u64, bool, u32), SiftError> {
        let expr = pg_fields::target_expr(planner_node(&node_ptr(te))).as_ptr().cast::<c_void>();
        let fl = pg_fields::target_info(planner_node(&node_ptr(te)));
        Ok(((expr) as usize as u64, (fl & 1) != 0, ((fl >> 1) & 0xffff_ffff) as u32))
    }
    fn wf_cut_kind(&mut self, expr: u64) -> Result<i32, SiftError> {
        if pg_fields::tag(planner_node(&node_ptr(expr))) != LATEST_TAG_WINDOW_FUNC {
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
    fn sub_single_window_clause(&mut self, sub_or_wc: u64) -> Result<Option<(u64, u64, u64)>, SiftError> {
        let wc = if pg_fields::tag(planner_node(&node_ptr(sub_or_wc))) == 17 {
            let wlist = pg_fields::windows(planner_node(&node_ptr(sub_or_wc))).as_ptr().cast::<sift_abi::PgList>();
            if (planner_list(&wlist.cast()).len() as u64) != 1 {
                return Ok(None);
            }
            opt_abi(planner_list(&wlist.cast()).get(0)).as_ptr().cast::<PgNode>()
        } else {
            node_ptr(sub_or_wc)
        };
        Ok(Some(((wc) as usize as u64, native_ast::partition(wc.cast_const()), native_ast::order(wc.cast_const()))))
    }
    fn beyond_window_node(&mut self, sub: u64, wc: u64) -> Result<bool, SiftError> {
        let fl = u64_ptr::<PgList>(native_ast::fromlist(sub as *const _));
        if (planner_list(&fl.cast()).len() as u64) != 1
            || pg_fields::tag(planner_node(&(opt_abi(planner_list(&fl.cast()).get(0)).as_ptr()).cast()))
                != LATEST_TAG_RTR
        {
            return Ok(true);
        }
        let tlist = pg_fields::targets(planner_node(&node_ptr(sub))).as_ptr().cast::<PgList>();
        for list in [
            u64_ptr::<PgList>(native_ast::partition(wc as *const _)),
            u64_ptr::<PgList>(native_ast::order(wc as *const _)),
        ] {
            let n = planner_list(&list.cast()).len();
            for i in 0..n {
                let sgc = opt_abi(planner_list(&list.cast()).get((i as i64) as usize)).as_ptr().cast::<PgNode>();
                let ex = node_ptr(native_ast::sort_expr(sgc.cast_const(), tlist.cast_const())?);
                if pg_fields::tag(planner_node(&ex.cast())) != TAG_VAR {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    fn sub_cut_eligible(&mut self, sub: u64) -> Result<bool, SiftError> {
        let fl = native_ast::query_flags(sub as *const _);
        let bad_bits =
            (1 << 3) | (1 << 4) | (1 << 5) | (1 << 7) | (1 << 9) | (1 << 10) | (1 << 13) | (1 << 14) | (1 << 15);
        Ok((fl & 1) != 0
            && (fl & bad_bits) == 0
            && pg_fields::groups(planner_node(&node_ptr(sub))).as_ptr().cast::<sift_abi::PgList>().is_null()
            && pg_fields::distinct(planner_node(&node_ptr(sub))).as_ptr().is_null()
            && pg_fields::sort(planner_node(&node_ptr(sub))).as_ptr().cast::<sift_abi::PgList>().is_null()
            && pg_fields::limit(planner_node(&node_ptr(sub))).as_ptr().is_null()
            && !(native_ast::volatile(sub as *const _)? != 0))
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
    fn expr_col_shape(&mut self, expr: u64) -> Result<(bool, bool, bool, i32), SiftError> {
        let t = native_ast::expr_type(expr as *const _)?;
        let arr_t = native_ast::array_type((t) as u32)?;
        let tf = native_ast::type_flags((t) as u32)?;
        let arr_ok = arr_t != 0 && (tf & 1) == 0;
        let is_rt = (tf & 2) != 0;
        let is_re = pg_fields::tag(planner_node(&node_ptr(expr))) == LATEST_TAG_ROW_EXPR;
        let fc = if is_re {
            unsafe { PgRef::<Node>::from_raw(node_ptr(expr).cast()) }.map_or(1, field_count_res)
        } else {
            1
        };
        Ok((arr_ok, is_rt, is_re, fc))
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
        unsafe {
            let cx = context(ptr::null_mut());
            let need = |p: *mut Node| PgRef::<Node>::from_raw(p).ok_or_else(|| SiftError::invariant("missing node"));
            let row_args = |node: u64| {
                PgRef::<Node>::from_raw(node_ptr(node).cast())
                    .and_then(PgRef::cast::<RowExpr>)
                    .map_or(PgListRef::NIL, |r| r.args())
            };
            let sub_r = PgRef::<Query>::from_raw(node_ptr(sub).cast())
                .ok_or_else(|| SiftError::invariant("missing subquery"))?;
            let elem = if cols.len() == 1 {
                node_ptr(cols[0])
            } else {
                let mut rargs = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
                for &c in cols {
                    if pg_fields::tag(planner_node(&node_ptr(c))) == LATEST_TAG_ROW_EXPR {
                        for arg in row_args(c).iter() {
                            rargs.push(arg)?;
                        }
                    } else {
                        rargs.push(PgRef::from_raw(node_ptr(c).cast()))?;
                    };
                }
                ca::row_expr(rargs.into_list())?.as_ptr().cast()
            };
            let elem_r = need(elem.cast())?;
            let et = native_ast::expr_type(elem as *const _)? as u32;
            let ec = native_ast::collation(elem as *const _)? as u32;
            let arr_t = native_ast::array_type(et)? as u32;
            let part = PgListRef::<Node>::from_raw(node_ptr(native_ast::partition(wc as *const _)).cast());
            let ord = PgListRef::<Node>::from_raw(node_ptr(native_ast::order(wc as *const _)).cast());
            let mut gtlist = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            let mut gnames = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            for (i, key) in part.iter().flatten().enumerate() {
                let (a3, a4) = ca::group_target(GroupTargetOp::Key(sub_r, key, (i + 1) as i32))?;
                gtlist.push(a3)?;
                gnames.push(a4)?;
            }
            let (initial_args, _) = ca::group_target(GroupTargetOp::ArgList(elem_r))?;
            let mut agg_args = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            for arg in PgListRef::from_raw(initial_args.as_ptr().cast()).iter() {
                agg_args.push(arg)?;
            }
            let mut agg_order = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            let mut ridx = 0u32;
            for o in ord.iter().flatten() {
                let sc = node_ptr(native_ast::copy(o.as_ptr().cast())?);
                let sc_r = PgRef::<SortGroupClause>::from_raw(sc.cast())
                    .ok_or_else(|| SiftError::invariant("missing sort clause"))?;
                ridx += 1;
                let (a3, _) =
                    ca::group_target(GroupTargetOp::Order(sub_r, o, sc_r, (agg_args.list().len() + 1) as i32, ridx))?;
                agg_args.push(a3)?;
                agg_order.push(PgRef::from_raw(sc.cast()))?;
            }
            let arg_types = PgListBuf::<sift_pg_sys::pg::Oid>::list_in(cx, &[et])?;
            let (al, tl, ol) = (agg_args.into_list(), arg_types, agg_order.into_list());
            let aggref_r = ca::aggref(false, None, al, tl, ol, -1, F_ARRAY_AGG_ANYNONARRAY, arr_t, ec, ec)?;
            let arr_col_r = if cut_kind != SIFT_CUT_ROWS {
                ca::group_target(GroupTargetOp::MarkCut(aggref_r, cut_n, cut_kind as u32))?;
                aggref_r
            } else {
                ca::subscript(aggref_r, cut_n, arr_t, et, ec)?.node()
            };
            let g_query_r = ca::build_group_subquery(sub_r, gtlist.into_list(), arr_col_r, part)?;
            let mut top_tlist = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            let expr_tmc = |p: *const PgNode| -> Result<(u32, i32, u32), SiftError> {
                Ok((
                    native_ast::expr_type(p)? as u32,
                    (native_ast::typmod(p)? as i64) as i32,
                    native_ast::collation(p)? as u32,
                ))
            };
            let make_var = |vno, att, typ, tm, col, rel: Option<i32>| {
                ca::entry_op(rel.is_some(), false, false, None, None, att, tm, rel.unwrap_or(0), vno, typ, col)
            };
            let find_eq = |slice: &[u64], target: u64| -> Result<Option<usize>, SiftError> {
                for (i, &x) in slice.iter().enumerate() {
                    if native_ast::equal(x as *const _, target as *const _)? != 0 {
                        return Ok(Some(i));
                    }
                }
                Ok(None)
            };
            for te_r in PgListRef::<Node>::from_raw(pg_fields::targets(planner_node(&node_ptr(sub))).as_ptr().cast())
                .of::<TargetEntry>()
            {
                let te = te_r.as_ptr().cast::<PgNode>();
                let (e_u64, resjunk, _) = self.te_info(te as usize as u64)?;
                if resjunk && cut_kind == SIFT_CUT_ROWS {
                    continue;
                }
                let new_expr = if te == node_ptr(rn) {
                    if cut_kind != SIFT_CUT_ROWS {
                        sift_pg_base::pg::planner::live(node_ptr(native_ast::copy(e_u64 as *const _)?))?
                    } else {
                        make_var(2, nfields + 1, INT8OID, -1, 0, None)?
                    }
                } else if let Some(ki) = find_eq(keys, e_u64)? {
                    let (t, m, co) = expr_tmc(e_u64 as *const _)?;
                    make_var(1, (ki + 1) as i32, t, m, co, None)?
                } else {
                    let col_idx = find_eq(cols, e_u64)?.unwrap_or(0);
                    let mut field = 1i32;
                    for &cv in &cols[..col_idx] {
                        field += field_count_res(need(node_ptr(cv).cast())?);
                    }
                    if pg_fields::tag(planner_node(&node_ptr(e_u64))) == LATEST_TAG_ROW_EXPR {
                        let mut nargs = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
                        for arg in row_args(e_u64).iter().flatten() {
                            let (t, m, co) = expr_tmc(arg.as_ptr().cast())?;
                            nargs.push(Some(make_var(2, field, t, m, co, None)?))?;
                            field += 1;
                        }
                        ca::row_expr(nargs.into_list())?.node()
                    } else {
                        let (t, m, co) = expr_tmc(e_u64 as *const _)?;
                        if cols.len() > 1 {
                            make_var(2, field, t, m, co, None)?
                        } else {
                            make_var(2, field, t, -1, co, (m != -1).then_some(m))?
                        }
                    }
                };
                let new_te = ca::entry_op(
                    false,
                    cut_kind == SIFT_CUT_ROWS,
                    false,
                    Some(te_r),
                    Some(new_expr),
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                )?;
                top_tlist.push(Some(new_te))?;
            }
            let (gl, tl, wc_r) = (gnames.into_list(), top_tlist.into_list(), need(node_ptr(wc).cast())?);
            let tq = ca::build_unnest_projection(
                g_query_r,
                cut_kind == SIFT_CUT_ROWS,
                gl,
                elem_r,
                tl,
                wc_r,
                keys.len() as i32,
            )?;
            Ok(tq.as_ptr() as usize as u64)
        }
    }
    fn install_cut(
        &mut self,
        q: u64,
        rte: u64,
        new_sub: u64,
        drop_bounds: bool,
        keep_quals: &[u64],
    ) -> Result<(), SiftError> {
        unsafe {
            let cx = context(ptr::null_mut());
            let mut keep = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            if drop_bounds {
                for &kq in keep_quals {
                    keep.push(PgRef::from_raw(node_ptr(kq).cast()))?;
                }
            }
            let (Some(q_r), Some(rte_r), Some(sub_r)) = (
                PgRef::<Query>::from_raw(node_ptr(q).cast()),
                PgRef::<RangeTblEntry>::from_raw(node_ptr(rte).cast()),
                PgRef::<Query>::from_raw(node_ptr(new_sub).cast()),
            ) else {
                return Err(SiftError::invariant("missing subquery install target"));
            };
            ca::subquery(drop_bounds, q_r, rte_r, sub_r, keep.into_list())
        }
    }
    fn int4_const_zero(&mut self) -> Result<u64, SiftError> {
        crate::plan::bridge::pg::make_int4_const(0)
    }
    fn fvd_precheck(&mut self, q: u64) -> Result<Option<(u64, u64, u64, u64, u64, u32)>, SiftError> {
        let fl = native_ast::query_flags(q as *const _);
        let dist = pg_fields::distinct(planner_node(&node_ptr(q))).as_ptr();
        let wlist = pg_fields::windows(planner_node(&node_ptr(q))).as_ptr().cast::<sift_abi::PgList>();
        if (fl & 1) == 0
            || (fl & ((1 << 7) | (1 << 6) | (1 << 8))) != 0
            || ((fl >> 2) & 1) == 0
            || dist.is_null()
            || (planner_list(&wlist.cast()).len() as u64) != 1
        {
            return Ok(None);
        }
        let wc = opt_abi(planner_list(&wlist.cast()).get(0)).as_ptr().cast::<PgNode>();
        let part = native_ast::partition(wc.cast_const());
        let ord = native_ast::order(wc.cast_const());
        let wmeta = native_ast::frame(wc.cast_const());
        let tlist = pg_fields::targets(planner_node(&node_ptr(q))).as_ptr().cast::<PgNode>();
        if part == 0 || ord == 0 || (wmeta >> 32) == 0 || (native_ast::volatile(tlist.cast_const())? != 0) {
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
        if pg_fields::tag(planner_node(&node_ptr(expr))) != LATEST_TAG_WINDOW_FUNC {
            return Ok(false);
        }
        let p = native_ast::window(expr as *const _);
        let args = u64_ptr::<PgList>(native_ast::window_args(expr as *const _));
        Ok((p & 0xffff_ffff) as u32 == F_FIRST_VALUE
            && (p >> 33) as u32 == winref
            && (planner_list(&args.cast()).len() as u64) == 1
            && pg_fields::tag(planner_node(&(opt_abi(planner_list(&args.cast()).get(0)).as_ptr()).cast())) == TAG_VAR)
    }
    fn apply_fvd(&mut self, q: u64, wc: u64, outputs: &[u64]) -> Result<(), SiftError> {
        unsafe {
            for &te in outputs {
                if let Some(te_r) = PgRef::<TargetEntry>::from_raw(node_ptr(te).cast()) {
                    ca::unwrap_te(te_r)?;
                }
            }
            let part = node_ptr(native_ast::partition(wc as *const _));
            let ord = node_ptr(native_ast::order(wc as *const _));
            let cx = context(ptr::null_mut());
            let mut sort = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            for entry in PgListRef::from_raw(pg_fields::sort(planner_node(&node_ptr(q))).as_ptr().cast()).iter() {
                sort.push(entry)?;
            }
            let npart = pg_list_len(planner_node(&part.cast()))?;
            for list in [part, ord] {
                for key in planner_list(&list.cast()).iter().map(|node| node.as_ptr().cast::<sift_abi::PgNode>()) {
                    let sref = self.sgc_ref(key as usize as u64)?;
                    if !self.has_sgref(sref, sort.list().as_ptr() as usize as u64)? {
                        sort.push(PgRef::from_raw(key.cast()))?;
                    }
                }
            }
            let q_r =
                PgRef::<Query>::from_raw(node_ptr(q).cast()).ok_or_else(|| SiftError::invariant("missing query"))?;
            ca::set_distinct(q_r, sort.into_list(), npart as i32)
        }
    }
    fn topk_precheck(&mut self, q: u64) -> Result<Option<(i32, u64, u64)>, SiftError> {
        let Some(q_r) = (unsafe { PgRef::<Query>::from_raw(node_ptr(q).cast()) }) else {
            return Ok(None);
        };
        let k = ca::query_limit(q_r)? as i32;
        if k <= 0 {
            return Ok(None);
        }
        Ok(Some((k, native_ast::targets(q as *const _), native_ast::sort(q as *const _))))
    }
    fn expr_is_plain_var(&mut self, expr: u64) -> Result<bool, SiftError> {
        if pg_fields::tag(planner_node(&node_ptr(expr))) != TAG_VAR {
            return Ok(false);
        }
        let v = pg_fields::var_info(planner_node(&node_ptr(expr)));
        let attno = ((v >> 16) & 0xffff) as i16;
        let lsup = ((v >> 32) & 0xffff) as u16;
        Ok(lsup == 0 && attno > 0)
    }
    fn topk_unique_check(&mut self, q: u64, sort_clause: u64, tlist: u64) -> Result<Option<bool>, SiftError> {
        let clauses = unsafe { PgListRef::<Node>::from_raw(node_ptr(sort_clause).cast()) };
        let mut keys = Vec::with_capacity(clauses.len());
        for sc in clauses.of::<SortGroupClause>() {
            let (_, eqop, _, _) = sgc_meta(sc);
            let v = node_ptr(native_ast::sort_expr(sc.as_ptr().cast(), tlist as *const _)?);
            let vt = native_ast::expr_type(v.cast_const())? as u32;
            let vc = native_ast::collation(v.cast_const())? as u32;
            let tc = ca::type_info(vt, None)?;
            if eqop != tc.oid1 {
                return Ok(None);
            }
            if matches!(vt, INT2OID | INT4OID | INT8OID) {
                keys.push(CSiftAggKey { expr: v.cast(), opno: eqop, collid: vc, null_safe: false });
            }
        }
        if keys.is_empty() {
            return Ok(Some(false));
        }
        let rte = pg_fields::rte(planner_node(&node_ptr(q)), 1).as_ptr().cast::<PgNode>();
        let relid = pg_fields::relid(planner_node(&rte.cast())) as u32;
        Ok(Some(ca::is_unique(&keys, relid)?))
    }
    fn grouped_topk_prepare(&mut self, sub: u64, unique: bool) -> Result<u64, SiftError> {
        unsafe {
            let sub_r = PgRef::<Query>::from_raw(node_ptr(sub).cast())
                .ok_or_else(|| SiftError::invariant("missing subquery"))?;
            let part = pg_fields::groups(planner_node(&node_ptr(sub))).as_ptr().cast::<sift_abi::PgList>();
            let cx = context(ptr::null_mut());
            let mut order = PgListBuf::<PgRef<'_, sift_pg_sys::Node>>::new_in(cx);
            for entry in PgListRef::from_raw(pg_fields::sort(planner_node(&node_ptr(sub))).as_ptr().cast()).iter() {
                order.push(entry)?;
            }
            if !unique {
                let tlist =
                    PgListRef::<Node>::from_raw(pg_fields::targets(planner_node(&node_ptr(sub))).as_ptr().cast());
                for te_r in tlist.of::<TargetEntry>() {
                    let (expr, resjunk, sref) = self.te_info(te_r.as_ptr() as usize as u64)?;
                    if resjunk || native_ast::has_sortref(sref, part) != 0 {
                        continue;
                    }
                    let et = native_ast::expr_type(expr as *const _)? as u32;
                    let (w_node, eq) = ca::window_clause(WindowClauseOp::Find(order.list(), et, sref))?;
                    if let Some(w_sgc) = w_node.and_then(PgRef::cast::<SortGroupClause>)
                        && sgc_meta(w_sgc).1 == eq
                    {
                        continue;
                    }
                    let (aa, _) = ca::window_clause(WindowClauseOp::Item(sub_r, te_r, et))?;
                    order.push(aa)?;
                }
            }
            let (wa, _) = ca::window_clause(WindowClauseOp::Build(sub_r, order.into_list()))?;
            Ok(u64_p(wa.as_ptr()))
        }
    }
    fn q_is_select_with_jointree(&mut self, q: u64) -> Result<bool, SiftError> {
        Ok((native_ast::query_flags(q as *const _) & 3) == 3)
    }
    fn q_fromlist(&mut self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::fromlist(q as *const _))
    }
    fn list_len(&mut self, list: u64) -> Result<usize, SiftError> {
        Ok(crate::plan::host::client::list_length(node_ptr(list).cast()) as usize)
    }
    fn list_nth(&mut self, list: u64, idx: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(list as *const _, idx as i64))
    }
    fn sub_has_window_funcs(&mut self, sub: u64) -> Result<bool, SiftError> {
        Ok(((native_ast::query_flags(sub as *const _) >> 2) & 1) != 0)
    }
    fn row_bound(&mut self, qual: u64, rti: u32) -> Result<Option<(i16, i64)>, SiftError> {
        let Some(q_r) = (unsafe { PgRef::<Node>::from_raw(node_ptr(qual).cast()) }) else {
            return Ok(None);
        };
        row_bound_res(q_r, rti)
    }
    fn sub_tlist(&mut self, sub: u64) -> Result<u64, SiftError> {
        Ok(native_ast::targets(sub as *const _))
    }
    fn count_window_funcs(&mut self, tlist: u64) -> Result<i32, SiftError> {
        count_wf_res(tlist)
    }
    fn sgc_expr(&mut self, sgc: u64, tlist: u64) -> Result<u64, SiftError> {
        native_ast::sort_expr(sgc as *const _, tlist as *const _)
    }
    fn expr_equal(&mut self, a: u64, b: u64) -> Result<bool, SiftError> {
        native_ast::equal(a as *const _, b as *const _).map(|value| value != 0)
    }
    fn has_sgref(&mut self, sgref: u32, clause_list: u64) -> Result<bool, SiftError> {
        Ok(native_ast::has_sortref(u32::from(sgref), clause_list as *const _) != 0)
    }
    fn sgc_ref(&mut self, sgc: u64) -> Result<u32, SiftError> {
        Ok(native_ast::sortref(sgc as *const _) as u32)
    }
}
pub(crate) fn window_cut_impl(q: Option<PgRef<'_, sift_pg_sys::pg::Query>>) -> Result<bool, SiftError> {
    run_window_cut(&mut RsLatestHost, u64_p(q.as_ptr()))
}
pub(crate) fn first_value_distinct_impl(q: Option<PgRef<'_, sift_pg_sys::pg::Query>>) -> Result<bool, SiftError> {
    run_first_value_distinct(&mut RsLatestHost, u64_p(q.as_ptr()))
}
pub(crate) fn topk_limit_impl(s: crate::pg::NodeOpt<'_>) -> Result<(i32, Option<bool>), SiftError> {
    run_topk_limit(&mut RsLatestHost, u64_p(s.as_ptr()))
}
pub(crate) fn grouped_topk_impl(
    sub: crate::pg::NodeOpt<'_>,
    k: i32,
    unique: bool,
) -> Result<crate::pg::NodeOpt<'_>, SiftError> {
    let query = run_grouped_topk(&mut RsLatestHost, u64_p(sub.as_ptr()), k, unique)?;
    Ok(unsafe { PgRef::from_raw(node_ptr(query)) })
}
