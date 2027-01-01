#![cfg(feature = "host-pg")]
use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::abi::rewrite::{
    BOOLEAN_EQUAL_OP, CAggPlan, CSiftAggCompileSnap, REWRITE_TAG_BOOL_TEST as TAG_BOOL_TEST,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SIFT_LIKE_INFIX_MIN, agg_vatt_is_json,
    agg_vatt_is_presence, agg_vatt_raises, zero_col,
};
use crate::plan::bridge::ast_helpers::{collect_union_arms_impl, single_rel_query_impl, sort_clause_impl};
use crate::plan::bridge::pg::{
    bms_is_empty, bms_is_member, bms_make_singleton, copy_object, expr_type_mod_coll, lappend, lappend_int,
    lappend_oid, lcons, list_first, list_len, list_make1, list_make1_int, list_make1_oid, list_make2, list_nth,
    list_ptrs, make_alias, make_and_qual, make_ands_explicit, make_bool_const, make_const, make_int4_const,
    make_int8_const, make_null_test, make_opclause, make_rtr, make_string_node, make_tlist_entry, make_var,
    pstrdup_bytes, rt_fetch, run_pg, tag_of, tlist_add,
};

use crate::plan::bridge::pg_ast::PgCteHost;
use crate::plan::bridge::pt::PtRestHost;
use crate::plan::bridge::rewrite::u2p;
use crate::plan::consts::INDEX_VAR;
use crate::plan::cte::leaf::{self, child, node_list};
use crate::plan::cte::{cols, cols_api};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::join::pg::u64_p;
use crate::plan::qual::filter::index_qual_impl;
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use crate::plan::tail::plan::upsert_fcol_rs;
use crate::plan::tail::rows_out::placeholder_values_impl;
use crate::plan::unnest::exists::plan::unnest_test_qual_impl;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, INT8OID, TEXTOID};
use sift_cost::plan_tail::mark_join::{MarkEquality, MarkHost, MarkJoin, run_mark_join_unnest};
use sift_cost::plan_tail::{prednorm::escape_like_infix, run_plan_tail_entry};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgOidList, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_sys::pg::RTEKind;
use sift_plan_ir::flat_rewrite_driver::run_key_equality;

use sift_planner::plan_tail::{freg_commit_slot, is_xflag_vatt, plan_presence_qual};
fn add_mark_group_key(g: NodeOpt<'_>, rti: u32, inner: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut tl = read::query_target_list(crate::pg::tagged(g).and_then(|node| node.cast())).cast::<c_void>();
    let resno = (list_len(crate::pg::planner_node(&tl.cast())) + 1) as i16;
    let nm = pstrdup_bytes(format!("mk{resno}").as_bytes())?;
    let key = crate::pg::node_ptr(make_tlist_entry(copy_object(inner)?, resno, nm, false)?);
    tl = (lappend(
        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((tl.cast::<sift_abi::PgList>()).cast()) },
        key as usize as u64,
    )?)
    .as_ptr()
    .cast();
    set::target_list(crate::pg::required_node(&g.as_ptr())?, tl.cast());
    let sgc = crate::plan::host::pg::make_or_copy(7, ptr::null_mut())?;
    let ops = catalog::sort_operators(u64::from(expr_type_mod_coll(inner)?.0), 1)?;
    let sref = throwing::assign_group_ref(key, tl.cast())? as u32;
    set::sort_operators(crate::pg::required_node(&sgc)?, u64::from(sref), (ops[1] & 0xFFFF_FFFF) | (ops[0] << 32));
    set::hashable(crate::pg::required_node(&sgc)?, ops[2]);
    let gc = lappend(
        unsafe {
            sift_pg_base::pg::borrow::PgListRef::from_raw(
                read::query_group_clause(crate::pg::tagged(g).and_then(|node| node.cast())).cast(),
            )
        },
        sgc as usize as u64,
    )?;
    set::group_clause(crate::pg::required_node(&g.as_ptr())?, (gc).as_ptr());
    Ok(throwing::var_from_entry(u64::from(rti), key)?)
}
fn mark_operands(eq: NodeOpt<'_>) -> Result<(NodeOpt<'_>, NodeOpt<'_>, bool), SiftError> {
    let inv = run_key_equality(&mut PgCteHost::default(), eq)?.and_then(|(inner, _)| inner);
    let args = node_list(child(eq, leaf::FD_OPER_ARGS));
    let (left, right) = (args.get(0), args.get(1));
    Ok(if crate::plan::host::pg::ast_strip_relabel(left.as_ptr()) == inv.as_ptr() {
        (left, right, true)
    } else {
        (right, left, false)
    })
}
fn build_grouped_sub(
    g: NodeOpt<'_>,
    rte: NodeOpt<'_>,
    rti: u32,
    MarkJoin { eqs, rest, extra }: MarkJoin<NodeOpt<'_>>,
) -> Result<(u64, u64), SiftError> {
    let (mut names, mut on, mut mark_col) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>(), 0u64);
    set::query_quals(
        crate::pg::required_node(&g.as_ptr().cast())?,
        if rest.is_none() { 0 } else { make_ands_explicit(rest)? },
    );
    for eq in node_list(eqs).iter() {
        let (inner, outer, inner_left) = mark_operands(eq)?;
        let eo = nodes::operator(crate::pg::tagged(eq).and_then(|node| node.cast()));
        let outer = copy_object(outer)?;
        let _ = crate::plan::host::pg::ast_increment_levels(crate::pg::node_ptr(outer), -1, 1)?;
        let v = add_mark_group_key(g, rti, inner)?;
        let (l, r) = if inner_left { (v, outer) } else { (outer, v) };
        on = (lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((on.cast::<sift_abi::PgList>()).cast()) },
            make_opclause(eo[0] as u32, BOOLOID, l, r, (eo[2] >> 32) as u32)?,
        )?)
        .as_ptr()
        .cast();
        if mark_col == 0 {
            mark_col = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(v)) })?;
        }
    }
    if let Some(MarkEquality { inner: extra_in, outer: extra_out, opno: extra_op, coll: extra_coll }) = extra {
        let q0 = read::from_quals(crate::pg::planner_node(
            &read::query_jointree(crate::pg::tagged(g).and_then(|node| node.cast())).cast(),
        ));
        let nq = make_and_qual(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(q0.cast()) }, unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(make_null_test(
                copy_object(sift_pg_base::pg::borrow::PgRef::from_raw(extra_in.as_ptr()))?,
                true,
                -1,
            )?))
        })?;
        set::query_quals(crate::pg::required_node(&g.as_ptr().cast())?, nq);
        let v = add_mark_group_key(g, rti, extra_in)?;
        on = lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(on.cast()) },
            make_opclause(extra_op, BOOLOID, copy_object(extra_out)?, v, extra_coll)?,
        )?
        .as_ptr()
        .cast();
        mark_col = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(v)) })?;
    }
    for te in list_ptrs(read::query_target_list(crate::pg::tagged(g).and_then(|node| node.cast())).cast()) {
        let t = nodes::target_entry(crate::plan::join::pg::u64_p(te));
        let nm = if t[3] != 0 {
            crate::pg::node_ptr(t[3])
        } else {
            (pstrdup_bytes(format!("c{}", t[1] as i64).as_bytes())?).as_ptr()
        };
        names = lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(names.cast()) },
            throwing::make_string(nm)?,
        )?
        .as_ptr()
        .cast();
    }
    let rte_entry = unsafe { live(rte.as_ptr())? };
    set::rte_kind(rte_entry, RTEKind::RTE_SUBQUERY);
    set::subquery(crate::pg::required_node(&rte.as_ptr())?, g.as_ptr());
    set::from_entry(rte_entry);
    set::eref(
        crate::pg::required_node(&rte.as_ptr())?,
        make_alias(b"sift_mark", unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(names.cast()) })?,
    );
    Ok(((on) as usize as u64, mark_col))
}
impl<'pg> MarkHost for PgCteHost<'pg> {
    fn tag(&self, n: NodeOpt<'pg>) -> u64 {
        tag_of(crate::pg::planner_node(&n.as_ptr()))
    }
    fn sublink(&self, n: NodeOpt<'pg>) -> (u64, NodeOpt<'pg>, NodeOpt<'pg>) {
        (
            nodes::pl_sc(read::sublink_type(crate::pg::tagged(n).and_then(|node| node.cast()))),
            child(n, leaf::FD_SL_TESTEXPR),
            child(n, leaf::FD_SL_SUBSELECT),
        )
    }
    fn operator(&self, n: NodeOpt<'pg>) -> (u64, u64, NodeOpt<'pg>) {
        let op = nodes::operator(crate::pg::tagged(n).and_then(|node| node.cast()));
        (op[0], op[2] >> 32, child(n, leaf::FD_OPER_ARGS))
    }
    fn target(&self, n: NodeOpt<'pg>) -> (bool, NodeOpt<'pg>) {
        (read::tle_resjunk(crate::pg::tagged(n).and_then(|node| node.cast())) != 0, child(n, leaf::FD_TE_EXPR))
    }
    fn bool_kind(&self, n: NodeOpt<'pg>) -> u64 {
        nodes::boolean(crate::pg::tagged(n).and_then(|node| node.cast()))[0]
    }
    fn agg(&self, n: NodeOpt<'pg>) -> (u64, u64) {
        (
            read::agg_fnoid(crate::pg::tagged(n).and_then(|node| node.cast())),
            nodes::aggregate_options(crate::pg::tagged(n).and_then(|node| node.cast()))[3],
        )
    }
    fn type_info(&self, n: NodeOpt<'pg>) -> Result<(u64, u64), SiftError> {
        let (ty, _, coll) = expr_type_mod_coll(n)?;
        Ok((ty.into(), coll.into()))
    }
    fn inner_key(&mut self, n: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        Ok(mark_operands(n)?.0)
    }
    fn has_sublink(&self, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(throwing::sublink(n.as_ptr())? != 0)
    }
    fn has_local_vars(&self, n: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(crate::plan::host::pg::ast_vars_at_level(n.as_ptr(), 0)? != 0)
    }
    fn reads_rls(&self, q: NodeOpt<'pg>) -> Result<bool, SiftError> {
        crate::ile::safety::query_reads_rls_impl(crate::pg::planner_node(&q.as_ptr().cast()))
    }
    fn implicit_ands(&self, n: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::implicit_and_list(n)
    }
    fn copy_node(&self, n: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
        expressions::copy_node(n)
    }
    fn replace_children(
        &mut self,
        n: NodeOpt<'pg>,
        mut f: impl FnMut(&mut Self, NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError>,
    ) -> Result<NodeOpt<'pg>, SiftError> {
        let kids = crate::plan::cte::tree::tree_children(n.as_ptr(), false, true, 0)?;
        super::replace_kids(n, kids, &mut |k| f(self, k))
    }
    fn children(
        &self,
        n: NodeOpt<'pg>,
        query: bool,
    ) -> Result<impl Iterator<Item = NodeOpt<'pg>> + use<'pg>, SiftError> {
        let skip = !query && leaf::node_tags(n.as_ptr()).1 == 46 && throwing::is_const_list(n.as_ptr());
        crate::plan::cte::tree::walk_children(if skip { None } else { n }, query, if query { 0 } else { 0x10 })
    }
    fn set_quals(&self, q: NodeOpt<'pg>, n: NodeOpt<'pg>) {
        if let Some(query) = crate::pg::tagged(q).and_then(|node| node.cast()) {
            set::query_quals(query, crate::plan::join::pg::u64_p(n.as_ptr()))
        }
    }
    fn set_targets(&self, q: NodeOpt<'pg>, n: NodeOpt<'pg>) {
        if let Some(query) = crate::pg::tagged(q).and_then(|node| node.cast()) {
            set::target_list(query, n.as_ptr())
        }
    }
    fn unnest(
        &self,
        q: NodeOpt<'pg>,
        sl: NodeOpt<'pg>,
        is_count: bool,
        params: MarkJoin<NodeOpt<'pg>>,
    ) -> Result<(NodeOpt<'pg>, bool), SiftError> {
        let g = expressions::copy_node(child(sl, leaf::FD_SL_SUBSELECT))?;
        let rte = unsafe { borrow_node(crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?) };
        let jrte = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
        let rref = crate::plan::host::pg::make_or_copy(3, ptr::null_mut())?;
        let j = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
        let rti = (list_len(crate::pg::planner_node(
            &read::query_rtable(crate::pg::tagged(q).and_then(|node| node.cast())).cast(),
        )) + 1) as u32;
        if !is_count {
            set::target_list(crate::pg::required_node(&g.as_ptr())?, ptr::null_mut());
        }
        set::alias(
            crate::pg::required_node(&rte.as_ptr())?,
            make_alias(if is_count { b"sift_cnt" } else { b"sift_mark" }, None)?,
        );
        let mut rt = lappend(
            unsafe {
                sift_pg_base::pg::borrow::PgListRef::from_raw(
                    (read::query_rtable(crate::pg::tagged(q).and_then(|node| node.cast())).cast::<sift_abi::PgList>())
                        .cast(),
                )
            },
            rte.as_ptr() as usize as u64,
        )?;
        let jrte_entry = unsafe { live(jrte)? };
        set::rte_kind(jrte_entry, RTEKind::RTE_JOIN);
        set::join_type(jrte_entry, 1);
        set::eref(crate::pg::required_node(&jrte)?, make_alias(b"unnamed_join", None)?);
        set::from_entry(jrte_entry);
        rt = lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(crate::pg::node_raw(rt).cast()) },
            jrte as usize as u64,
        )?;
        set::rtable(crate::pg::required_node(&q.as_ptr())?, crate::pg::node_raw(rt).cast());
        let jrti = list_len(crate::pg::planner_node(&crate::pg::node_raw(rt)));
        set::range_index(crate::pg::required_node(&rref)?, u64::from(rti));
        let fl = read::from_list(crate::pg::planner_node(
            &read::query_jointree(crate::pg::tagged(q).and_then(|node| node.cast())).cast(),
        ))
        .cast::<c_void>();
        let larg = if list_len(crate::pg::planner_node(&fl.cast())) == 1 {
            list_first(crate::pg::planner_list(&fl.cast())).as_ptr().cast::<c_void>()
        } else {
            crate::plan::bridge::pg::make_from_expr(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(fl.cast()) }, 0)?
                .as_ptr()
                .cast()
        };
        let node = crate::pg::required_node(&j)?;
        set::join_identity(node, 1, jrti as u64);
        set::join_args(node, larg as usize as u64, rref as usize as u64);
        let (on, mark) = build_grouped_sub(g, rte, rti, params)?;
        set::join_quals(
            crate::pg::required_node(&j)?,
            make_ands_explicit(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(on)) })?,
        );
        set::from_list(crate::pg::required_node(&q.as_ptr().cast())?, list_make1(j)?);
        if is_count {
            let gtl = read::query_target_list(crate::pg::tagged(g).and_then(|node| node.cast())).cast::<c_void>();
            if gtl.is_null() {
                return Ok((sl, false));
            }
            let cnt = throwing::var_from_entry(
                u64::from(rti),
                list_first(crate::pg::planner_list(&gtl.cast())).as_ptr().cast(),
            )?;
            set::var_nulling(cnt, (bms_make_singleton(jrti)?).as_ptr());
            let ce = crate::plan::host::pg::make_or_copy(13, ptr::null_mut())?;
            let node = crate::pg::required_node(&ce)?;
            set::coalesce_type(node, u64::from(INT8OID), 0);
            set::coalesce_args(node, (list_make2(cnt, make_int8_const(0)?)?).as_ptr());
            return Ok((unsafe { borrow_node(ce) }, true));
        }
        set::var_nulling(mark, (bms_make_singleton(jrti)?).as_ptr());
        let test = make_null_test(mark, true, -1)?;
        Ok((unsafe { borrow_node(crate::pg::node_ptr(test)) }, true))
    }
}
fn presence_qual<'pg>(ap: &CAggPlan, c: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let p = ptr::from_ref(ap).cast_mut();
    let is_bt = tag_of(crate::pg::planner_node(&c.as_ptr())) == TAG_BOOL_TEST;
    let bt_type = if is_bt { read::boolean_test(crate::pg::tagged(c).and_then(|node| node.cast())) as i32 } else { 0 };
    let uk = cols::plan_unnest_keys_rs(p.cast())?;
    let Some(has) = plan_presence_qual(!ap.xseed.is_null(), uk, is_bt, bt_type) else {
        return Ok(None);
    };
    let arg =
        if is_bt { read::boolean_arg(crate::pg::tagged(c).and_then(|node| node.cast())) } else { c.as_ptr().cast() };
    let attno = if tag_of(crate::pg::planner_node(&arg.cast())) == TAG_VAR
        && agg_vatt_is_presence(read::var_attno(arg) as i64 as i32)
    {
        read::var_attno(arg) as i64 as i32
    } else {
        let rel = plan_rel_impl(ap)?;
        crate::plan::qual::jsonb::eval::json_presence(Some(&rel), unsafe { PgRef::from_raw(arg.cast()) })?
    };
    if attno == 0 {
        return Ok(None);
    }
    let relid = (nodes::relation(ap.inputs().base)[0] & 0xFFFF) as u32;
    let op = make_opclause(
        BOOLEAN_EQUAL_OP,
        BOOLOID,
        make_var(relid, attno as i16, BOOLOID, -1, 0, 0)?,
        make_bool_const(has, false)?,
        0,
    )?;
    Ok(unsafe { borrow_node(index_qual_impl(ap, op)?.as_ptr()) })
}
fn filter_qual<'pg>(ap: &mut CAggPlan, c: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    let p = ptr::from_mut(ap);
    let on_elem = if !ap.elem_rel.is_null() {
        let erelid = (nodes::relation(ap.inputs().element)[0] & 0xFFFF) as i32;
        let vnos = throwing::varnos(ap.root.cast(), c.as_ptr(), u64::MAX)?;
        bms_is_member(erelid, unsafe { sift_pg_base::pg::borrow::PgSet::from_raw(vnos.cast()) })?
    } else {
        false
    };
    if on_elem {
        return Ok(unsafe {
            borrow_node(crate::plan::unnest::elements_quals::elem_qual_inner(ap, c, false)?.as_ptr())
        });
    }
    let pq = presence_qual(ap, c)?;
    if pq.is_some() {
        return Ok(pq);
    }
    let jt = cols_api::plan_json_vars_or_test_rs(p.cast(), c.as_ptr() as usize as u64, true, true)?;
    Ok(unsafe { borrow_node(index_qual_impl(ap, jt)?.as_ptr()) })
}
fn derived_qual<'pg>(ap: &mut CAggPlan, e: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    if expr_type_mod_coll(e)?.0 != BOOLOID {
        return Ok(None);
    }
    let mut col = zero_col();
    if !cols_api::pg_derived_col_rs(ptr::from_mut(ap).cast(), e.as_ptr(), false, &mut col)? {
        return Ok(None);
    }
    let slot = upsert_fcol_rs(&mut ap.spec, &col);
    if slot == 0 {
        return Ok(None);
    }
    let bt = crate::plan::host::pg::make_or_copy(10, ptr::null_mut())?;
    set::boolean_arg(crate::pg::required_node(&bt)?, make_int4_const(slot)?);
    set::boolean_test(crate::pg::required_node(&bt)?, 0);
    Ok(unsafe { borrow_node(bt) })
}
fn run_filter_pt<'pg>(entry: u32, ap: &'pg mut CAggPlan, clause: u64) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    let ap_cell = core::cell::RefCell::new(ap);
    let snap_cell = core::cell::RefCell::new(<CSiftAggCompileSnap as sift_pg_base::zero::FromZeros>::new_zeroed());
    let _ext = PtRestHost::bind(|_op, a, b, _c, d, _u, _i| {
        let mut out = [0u64; 4];
        let mut ap_guard = ap_cell.borrow_mut();
        let ap: &mut CAggPlan = *ap_guard;
        let p = ptr::from_mut(ap);
        match d {
            2 => out[0] = filter_qual(ap, unsafe { borrow_node(crate::pg::node_ptr(a)) })?.as_ptr() as usize as u64,
            3 => out[0] = cols_api::plan_json_vars_or_test_rs(p.cast(), a, true, false)?,
            4 => {
                out[0] = unsafe { unnest_test_qual_impl(&*p, PgRef::from_raw(crate::pg::node_ptr(a)))? }
                    .map_or(0, |q| q.as_ptr() as usize as u64)
            }
            5 => {
                let rel = plan_rel_impl(ap)?;
                let mut rest = None;
                let quals = unsafe {
                    crate::plan::pb::join_star::tests_contains_quals_rs(
                        PgRef::from_raw(p.cast()),
                        PgRef::from_raw(crate::pg::node_ptr(a)),
                        &mut rest,
                    )
                }?
                .map_or(ptr::null_mut(), PgRef::as_ptr);
                let rest = rest.map_or(ptr::null_mut(), PgRef::as_ptr);
                let tests = if !quals.is_null() && !rest.is_null() {
                    crate::plan::qual::contains::contains_quals(Some(&rel), crate::pg::planner_node(&rest))?.as_ptr()
                } else {
                    ptr::null_mut()
                };
                out = [(quals) as usize as u64, (rest) as usize as u64, (tests) as usize as u64, 0];
            }
            6 => out[0] = derived_qual(ap, unsafe { borrow_node(crate::pg::node_ptr(a)) })?.as_ptr() as usize as u64,
            7 => out[0] = (index_qual_impl(ap, a)?.as_ptr()) as usize as u64,
            8 => ap.in_filter = a != 0,
            9 => {
                let att = a as i64 as i32;
                out = [
                    u64::from(agg_vatt_is_json(att)),
                    u64::from(agg_vatt_raises(att)),
                    u64::from(is_xflag_vatt(b as u32 == INDEX_VAR, att)),
                    0,
                ];
            }
            10 => out[0] = u64::from(!ap.tests.is_null()),
            11 => {
                *snap_cell.borrow_mut() = CSiftAggCompileSnap::take(ap);
            }
            12 => {
                snap_cell.borrow().restore(ap)?;
            }
            _ => {}
        }
        Ok(out)
    });
    let host = PtRestHost::new(&_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(entry, &host, &[clause], &mut out)?;
    Ok(unsafe { crate::pg::borrow_node(crate::pg::node_ptr(out[0])) })
}
pub fn tests_bool_qual_impl<'pg>(ap: &'pg mut CAggPlan, clause: u64) -> Result<crate::pg::NodeOpt<'pg>, SiftError> {
    run_filter_pt(18, ap, clause)
}
pub fn compile_filter_impl(ap: &mut CAggPlan, mut filter: u64) -> Result<Option<i32>, SiftError> {
    let (ok, nf) = placeholder_values_impl(Some(ap), filter)?;
    if !ok {
        return Ok(None);
    }
    filter = nf;
    let snap = CSiftAggCompileSnap::take(ap);
    let orig = filter;
    filter = cols_api::plan_json_vars_or_test_rs(ptr::from_mut(ap).cast(), orig, false, true)?;
    let mut quals = run_filter_pt(19, ap, filter)?.as_ptr();
    let mut reg_res = if !quals.is_null() {
        crate::plan::host::pg::register_qual(ptr::from_mut(ap).cast(), quals)?
    } else {
        Default::default()
    };
    if quals.is_null() || reg_res.ok == 0 {
        snap.restore(ap)?;
        filter = cols_api::plan_json_vars_or_test_rs(ptr::from_mut(ap).cast(), orig, false, true)?;
        let dq = derived_qual(ap, unsafe { borrow_node(crate::pg::node_ptr(filter)) })?;
        quals = if dq.is_some() { list_make1(dq.as_ptr())? } else { ptr::null_mut() };
        reg_res = if !quals.is_null() {
            crate::plan::host::pg::register_qual(ptr::from_mut(ap).cast(), quals)?
        } else {
            Default::default()
        };
        if quals.is_null() || reg_res.ok == 0 {
            snap.restore(ap)?;
            return Ok(None);
        }
    }
    let Some((append_new, fclause)) = freg_commit_slot(reg_res.id as i64 as i32, ap.spec.nfilters) else {
        snap.restore(ap)?;
        return Ok(None);
    };
    if append_new {
        ap.spec.filter = (lappend(
            unsafe {
                sift_pg_base::pg::borrow::PgListRef::from_raw((ap.spec.filter.cast::<sift_abi::PgList>()).cast())
            },
            (quals) as usize as u64,
        )?)
        .as_ptr()
        .cast();
        ap.spec.nfilters += 1;
    }
    Ok(Some(fclause))
}
fn build_or_saop_from_vals(
    key: u64,
    opno: u32,
    inputcollid: u32,
    arrtype: u32,
    vals: &[u64],
) -> Result<u64, SiftError> {
    let first = nodes::constant(crate::pg::planner_node(&crate::pg::node_ptr(vals[0])));
    let ctype = first[0] as u32;
    let ctm = first[1] as i64 as i32;
    let ccoll = first[2] as u32;
    let ti = catalog::type_layout(u64::from(ctype))?;
    let (typlen, typbyval, typalign) = (ti.0 as i64 as i32, ti.1 != 0, ti.2 as u8);
    let mut elems = sift_host::StackVec::<usize, 32>::with_capacity(vals.len());
    let mut nulls = sift_host::StackVec::<bool, 32>::with_capacity(vals.len());
    let mut has_null = false;
    let use_map = vals.len() > 16;
    let mut buckets: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for &vp in vals {
        let k = nodes::constant(crate::pg::planner_node(&crate::pg::node_ptr(vp)));
        if ((k[2] >> 32) & 1) != 0 {
            if !has_null {
                has_null = true;
                elems.push(0);
                nulls.push(true);
            }
            continue;
        }
        let mut dup = false;
        if !use_map {
            for (idx, &el) in elems.iter().enumerate() {
                if !nulls[idx] && catalog::datum_equal(el as u64, k[3], u64::from(typbyval), typlen as i64 as u64)? != 0
                {
                    dup = true;
                    break;
                }
            }
            if !dup {
                elems.push(k[3] as usize);
                nulls.push(false);
            }
        } else {
            let h = catalog::datum_hash(k[3], u64::from(typbyval), typlen as i64 as u64)? as u32;
            let entry = buckets.entry(h).or_default();
            for &idx in entry.iter() {
                if catalog::datum_equal(elems[idx] as u64, k[3], u64::from(typbyval), typlen as i64 as u64)? != 0 {
                    dup = true;
                    break;
                }
            }
            if !dup {
                entry.push(elems.len());
                elems.push(k[3] as usize);
                nulls.push(false);
            }
        }
    }
    let arr = crate::plan::host::pg::construct_array(
        elems.as_ptr() as *mut PgNode,
        nulls.as_ptr() as *mut PgNode,
        u64::from(ctype),
        u64::from(typbyval) | (u64::from(typalign) << 8),
        elems.len() as u64 as i64,
        typlen as i64 as u64 as i64,
    )?;
    let arrconst = make_const(arrtype, ctm, ccoll, -1, (arr) as usize as u64, false, false)?;
    crate::plan::bridge::pg::make_saop_node(opno, inputcollid, key, arrconst)
}
fn prednorm_ext(op: u32, a: u64, b: u64, c: u64, _d: i32, in_u64: &[u64], _i: &[i32]) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    match op {
        1 => {
            let v0 = nodes::var(crate::pg::planner_node(&crate::pg::node_ptr(b)));
            let v1 = nodes::var_source(crate::pg::planner_node(&crate::pg::node_ptr(b)));
            let att = v0[1] as i64 as i32;
            if (v0[2] as u32) == 0 && att > 0 {
                // SAFETY: this predicate operation receives the live planner as its first input.
                let root = unsafe { PgRef::<sift_pg_sys::pg::PlannerInfo>::from_raw(crate::pg::u64_ptr(a)) };
                if let Some(rel) = root.and_then(|r| r.rel(v0[0] as u32)) {
                    out[0] = u64::from(bms_is_empty(v1[1]) && rel.notnullattnums().contains(att as u32));
                }
            }
        }
        2 => {
            let eo = nodes::operator(crate::pg::planner_operator(&crate::pg::node_ptr(a)));
            let k = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(eo[3])), 1).as_ptr().cast::<c_void>();
            if tag_of(crate::pg::planner_node(&k.cast())) == TAG_CONST
                && ((nodes::constant(crate::pg::planner_node(&k.cast()))[2] >> 32) & 1) == 0
            {
                let k0 = nodes::constant(crate::pg::planner_node(&k.cast()));
                let tx = catalog::packed_bytes(k0[3])?;
                let input = unsafe { sift_pg_base::guard::opt_slice(u2p::<u8>(tx.0), tx.1 as usize) };
                let (_, run) = sift_shred::like::parse_like_shape(input, Some(b'\\'));
                if run.len() >= SIFT_LIKE_INFIX_MIN as usize {
                    let pat = escape_like_infix(&run);
                    let txt =
                        crate::plan::host::pg::text_with_len(pat.as_ptr() as *mut PgNode, (pat.len() as u64) as i64)?;
                    let mc = make_const(TEXTOID, -1, k0[2] as u32, -1, (txt) as usize as u64, false, false)?;
                    out[0] = make_opclause(
                        eo[0] as u32,
                        BOOLOID,
                        copy_object(unsafe {
                            sift_pg_base::pg::borrow::PgRef::from_raw(
                                list_first(crate::pg::planner_list(&crate::pg::node_ptr(eo[3]))).as_ptr().cast(),
                            )
                        })?,
                        mc,
                        (eo[2] >> 32) as u32,
                    )?;
                }
            }
        }
        3 => {
            out[0] = build_or_saop_from_vals(a, (b & 0xFFFF_FFFF) as u32, (b >> 32) as u32, c as u32, in_u64)?;
        }
        _ => {}
    }
    Ok(out)
}
pub fn implied_qual_impl(root: NodeOpt<'_>, clause: u64) -> Result<u64, SiftError> {
    let host = PtRestHost::new(&prednorm_ext);
    let mut out = [0u64; 2];
    run_plan_tail_entry(11, &host, &[u64_p(root.as_ptr()), clause], &mut out)?;
    Ok(out[0])
}
fn build_key_filter_rs(
    key_var: NodeOpt<'_>,
    key_type: u32,
    eq_op: u32,
    key_coll: u32,
    array_type: u32,
    key_consts: &[u64],
) -> Result<u64, SiftError> {
    let mut uniq = sift_host::StackVec::<NodeOpt<'_>, 32>::with_capacity(key_consts.len());
    let use_map = key_consts.len() > 16;
    let mut buckets: std::collections::HashMap<u32, Vec<usize>> = std::collections::HashMap::new();
    for &cp in key_consts {
        let k = nodes::constant(crate::pg::planner_node(&crate::pg::node_ptr(cp)));
        if ((k[2] >> 32) & 1) != 0 {
            continue;
        }
        let bv = ((k[2] >> 33) & 1) != 0;
        let len = ((k[2] >> 40) & 0xFFFF) as u16 as i16 as i64 as u64;
        let mut dup = false;
        if !use_map {
            for &ucp in uniq.iter() {
                let uk = nodes::constant(crate::pg::tagged(ucp).and_then(|node| node.cast()));
                if catalog::image_equal(uk[3], k[3], u64::from(bv), len)? != 0 {
                    dup = true;
                    break;
                }
            }
            if !dup {
                uniq.push(unsafe { borrow_node(crate::pg::node_ptr(cp)) });
            }
        } else {
            let h = catalog::image_hash(k[3], u64::from(bv), len)? as u32;
            let ent = buckets.entry(h).or_default();
            for &idx in ent.iter() {
                let uk = nodes::constant(crate::pg::tagged(uniq[idx]).and_then(|node| node.cast()));
                if catalog::image_equal(uk[3], k[3], u64::from(bv), len)? != 0 {
                    dup = true;
                    break;
                }
            }
            if !dup {
                ent.push(uniq.len());
                uniq.push(unsafe { borrow_node(crate::pg::node_ptr(cp)) });
            }
        }
    }
    if uniq.is_empty() {
        return make_bool_const(false, false);
    }
    if uniq.len() == 1 {
        let op = make_opclause(
            eq_op,
            BOOLOID,
            copy_object(key_var)?,
            copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(uniq[0].as_ptr()) })?,
            key_coll,
        )?;
        set::operator_function(op, catalog::operator_info(u64::from(eq_op))?[0]);
        return Ok(op);
    }
    let ti = catalog::type_layout(u64::from(key_type))?;
    let elems: Vec<usize> =
        uniq.iter().map(|&c| read::const_value(crate::pg::tagged(c).and_then(|node| node.cast())) as usize).collect();
    let arr = crate::plan::host::pg::construct_array(
        elems.as_ptr() as *mut PgNode,
        core::ptr::null_mut(),
        u64::from(key_type),
        ti.1 | (ti.2 << 8),
        elems.len() as u64 as i64,
        ti.0 as i64,
    )?;
    let arr_const = make_const(array_type, -1, key_coll, -1, (arr) as usize as u64, false, false)?;
    crate::plan::bridge::pg::make_saop_node(eq_op, key_coll, copy_object(key_var)?, arr_const)
}
fn build_values_and_join_rs(
    q: NodeOpt<'_>,
    set: NodeOpt<'_>,
    narms: i32,
    ncols: i32,
    meta: &[u64],
    col_is_const: &[i32],
) -> Result<[u64; 4], SiftError> {
    let (arm0, key_var, key_filter, common_quals, inner_aggs) = (
        crate::pg::node_ptr(meta[0]),
        crate::pg::node_ptr(meta[1]),
        crate::pg::node_ptr(meta[2]),
        crate::pg::node_ptr(meta[3]),
        crate::pg::node_ptr(meta[4]),
    );
    let (key_type, eq_op) = ((meta[5] & 0xFFFF_FFFF) as u32, (meta[5] >> 32) as u32);
    let (key_coll, key_typmod) = ((meta[6] & 0xFFFF_FFFF) as u32, (meta[6] >> 32) as i32);
    let inner_quals = lcons(
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(key_filter) },
        copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(common_quals) })?,
    )?;
    let mut inner_tlist = ptr::null_mut::<sift_abi::PgList>();
    let mut sub_names = list_make1(crate::pg::node_ptr(make_string_node(b"_key")?))?;
    let mut val_names = list_make1(crate::pg::node_ptr(make_string_node(b"_key")?))?;
    let kn = pstrdup_bytes(b"_key\0")?;
    let mut inner_list = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(inner_tlist.cast()) };
    let key_tle = tlist_add(
        &mut inner_list,
        copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(key_var) })?,
        kn,
        false,
    )?;
    inner_tlist = inner_list.as_ptr().cast();
    for (idx, agg) in list_ptrs(inner_aggs.cast()).enumerate() {
        let s = format!("_a{}", idx + 1);
        let nm = pstrdup_bytes(s.as_bytes())?;
        let mut inner_list = unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(inner_tlist.cast()) };
        tlist_add(&mut inner_list, copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(agg) })?, nm, false)?;
        inner_tlist = inner_list.as_ptr().cast();
        sub_names = (lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((sub_names).cast()) },
            make_string_node(s.as_bytes())?,
        )?)
        .as_ptr();
    }
    let inner = single_rel_query_impl(
        crate::plan::bridge::pg::copy_node(crate::pg::opt_abi(rt_fetch(
            1,
            crate::pg::required_node::<sift_pg_sys::pg::Query>(&arm0)?.rtable(),
        )))?,
        crate::plan::bridge::pg::copy_node(crate::pg::opt_abi(
            crate::pg::required_node::<sift_pg_sys::pg::Query>(&arm0)?.rteperminfos().node(),
        ))?,
        make_ands_explicit(inner_quals)?,
        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(inner_tlist.cast()) },
    )?;
    set::has_aggs(inner, 1);
    let sgc = sort_clause_impl(inner, key_tle)?;
    if sgc.is_none() {
        return Ok([0; 4]);
    }
    set::group_clause(inner, list_make1(sgc.as_ptr())?);
    let rte_val = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let rte_val_entry = unsafe { live(rte_val)? };
    set::rte_kind(rte_val_entry, RTEKind::RTE_VALUES);
    set::from_entry(rte_val_entry);
    let (mut ct, mut ctm, mut cc) = (list_make1_oid(key_type)?, list_make1_int(key_typmod)?, list_make1_oid(key_coll)?);
    let s0 = nodes::set_operation(crate::pg::tagged(set).and_then(|node| node.cast()));
    let s1 = nodes::set_columns(crate::pg::tagged(set).and_then(|node| node.cast()));
    for (c, ((col_t, col_tm), col_c)) in unsafe {
        sift_pg_base::pg::ast::list_iter_oid(crate::pg::u64_const(s0[3]))
            .zip(sift_pg_base::pg::ast::list_iter_int(crate::pg::u64_const(s1[0])))
            .zip(sift_pg_base::pg::ast::list_iter_oid(crate::pg::u64_const(s1[1])))
    }
    .take(ncols as usize)
    .enumerate()
    {
        if col_is_const[c] == 0 {
            continue;
        }
        val_names = (lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((val_names).cast()) },
            make_string_node(format!("_c{}", c + 1).as_bytes())?,
        )?)
        .as_ptr();
        ct = lappend_oid(ct, col_t)?;
        ctm = lappend_int(ctm, col_tm)?;
        cc = lappend_oid(cc, col_c)?;
    }
    unsafe {
        set::column_types(rte_val_entry, PgOidList::from_raw(crate::pg::node_ptr(ct).cast()), ctm);
    }
    set::eref(
        crate::pg::required_node(&rte_val)?,
        make_alias(b"_sift_ub", unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(val_names) })?,
    );
    let mut refs = sift_pg_base::pg::borrow::PgListRef::NIL;
    let _ = collect_union_arms_impl(
        q,
        unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(
                read::query_set_operations(crate::pg::tagged(q).and_then(|node| node.cast())).cast(),
            )
        },
        true,
        narms,
        &mut refs,
    )?;
    let mut vlists = ptr::null_mut::<PgNode>();
    for (arm_i, rf) in list_ptrs(refs.as_ptr().cast()).enumerate() {
        let aq = crate::pg::node_ptr(
            nodes::rte_source(unsafe {
                PgRef::from_raw(
                    rt_fetch(
                        read::range_index(crate::pg::planner_node(&rf)) as u32,
                        crate::pg::planner_list(
                            &read::query_rtable(crate::pg::tagged(q).and_then(|node| node.cast())).cast(),
                        ),
                    )
                    .as_ptr()
                    .cast::<sift_abi::PgList>()
                    .cast(),
                )
            })[0],
        );
        let mut row = list_make1(crate::pg::node_ptr(copy_object(unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(meta[7 + arm_i]))
        })?))?;
        let atl = read::query_target_list(crate::pg::planner_node(&aq)).cast::<c_void>();
        for (c, te) in crate::plan::host::client::list_ptrs(atl.cast())
            .map(|p| p.cast::<c_void>())
            .take(ncols as usize)
            .enumerate()
        {
            if col_is_const[c] != 0 {
                row = (lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((row).cast()) },
                    copy_object(unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(
                            (read::tle_expr(crate::pg::planner_node(&te.cast()))).cast(),
                        )
                    })?,
                )?)
                .as_ptr();
            }
        }
        vlists =
            (lappend(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(vlists.cast()) }, (row) as usize as u64)?)
                .as_ptr()
                .cast();
    }
    unsafe {
        set::column_values(
            rte_val_entry,
            PgOidList::from_raw(crate::pg::node_ptr(cc).cast()),
            PgListRef::from_raw(vlists.cast()),
        );
    }
    let rte_sub = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let rte_sub_entry = unsafe { live(rte_sub)? };
    set::rte_kind(rte_sub_entry, RTEKind::RTE_SUBQUERY);
    set::subquery(crate::pg::required_node(&rte_sub)?, inner.as_ptr().cast());
    set::eref(
        crate::pg::required_node(&rte_sub)?,
        make_alias(b"_sift_ua", unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(sub_names) })?,
    );
    set::from_entry(rte_sub_entry);
    let rte_join = crate::plan::host::pg::make_or_copy(2, ptr::null_mut())?;
    let rte_join_entry = unsafe { live(rte_join)? };
    set::rte_kind(rte_join_entry, RTEKind::RTE_JOIN);
    set::join_type(rte_join_entry, 1);
    set::eref(crate::pg::required_node(&rte_join)?, make_alias(b"unnamed_join", None)?);
    set::from_entry(rte_join_entry);
    let on_eq = make_opclause(
        eq_op,
        BOOLOID,
        make_var(1, 1, key_type, key_typmod, key_coll, 0)?,
        make_var(2, 1, key_type, key_typmod, key_coll, 0)?,
        key_coll,
    )?;
    set::operator_function(on_eq, catalog::operator_info(u64::from(eq_op))?[0]);
    let join = crate::plan::host::pg::make_or_copy(5, ptr::null_mut())?;
    let node = crate::pg::required_node(&join)?;
    set::join_identity(node, 1, 3);
    set::join_args(node, make_rtr(1)?, make_rtr(2)?);
    set::join_quals(crate::pg::required_node(&join)?, on_eq);
    Ok([rte_val as usize as u64, rte_sub as usize as u64, rte_join as usize as u64, join as usize as u64])
}
pub fn sift_agg_mark_join_unnest(q: NodeOpt<'_>, apply: bool) -> Result<bool, SiftError> {
    let catalog = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    run_mark_join_unnest(&mut PgCteHost::default(), &catalog, q, apply)
}
pub fn sift_agg_distinct_tests(d: NodeOpt<'_>) -> Result<NodeOpt<'_>, sift_host::SiftError> {
    let host = PtRestHost::new(&|_, _, _, _, _, _, _| Ok([0; 4]));
    let mut out = [0u64; 2];
    run_plan_tail_entry(12, &host, &[u64_p(d.as_ptr())], &mut out)?;
    Ok(unsafe { borrow_node(crate::pg::node_ptr(out[0])) })
}
pub unsafe fn sift_agg_normalize_or_membership(query: PgRef<'_, PgNode>) {
    if !crate::plan::bridge::ast_helpers::sift_agg_query_has_or(query) {
        return;
    }
    unsafe {
        run_pg((), || {
            let host = PtRestHost::new(&prednorm_ext);
            let mut out = [0u64; 2];
            run_plan_tail_entry(13, &host, &[u64_p(query.as_ptr())], &mut out)?;
            Ok(())
        });
    }
}
pub fn sift_agg_union_buckets_rewrite(q: NodeOpt<'_>) -> Result<(bool, i32), sift_host::SiftError> {
    let host = PtRestHost::new(&|op, a, b, c, d, in_u64, in_i32| unsafe {
        if op == 1 {
            Ok([
                build_key_filter_rs(
                    borrow_node(crate::pg::node_ptr(a)),
                    (b & 0xFFFF_FFFF) as u32,
                    (b >> 32) as u32,
                    (c & 0xFFFF_FFFF) as u32,
                    (c >> 32) as u32,
                    in_u64,
                )?,
                0,
                0,
                0,
            ])
        } else if op == 2 {
            build_values_and_join_rs(
                borrow_node(crate::pg::node_ptr(a)),
                borrow_node(crate::pg::node_ptr(b)),
                c as i32,
                d,
                in_u64,
                in_i32,
            )
        } else {
            Ok([0; 4])
        }
    });
    let mut out = [0u64; 2];
    run_plan_tail_entry(14, &host, &[crate::pg::p2u(q.as_ptr())], &mut out)?;
    Ok((out[0] != 0, out[1] as i32))
}
