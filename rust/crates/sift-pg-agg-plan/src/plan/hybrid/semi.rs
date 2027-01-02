use crate::guard::opt_slice;
use crate::hooks::{pg_children_iter, pg_fields, pg_node_list};
use crate::pg::{NodeOpt, node_ptr, opt_abi, planner_node, planner_oids};
use crate::pg::{planner_list, planner_operator};
use crate::plan::consts::{
    ANY_SUBLINK_WORD as ANY_SUBLINK, BOOL_IS_TRUE, EXISTS_SUBLINK_WORD as EXISTS_SUBLINK,
    IS_NOT_NULL_WORD as IS_NOT_NULL, PARAM_EXEC_WORD as PARAM_EXEC, PVC_RECURSE_PLACEHOLDERS, TAG_AGGREF, TAG_BOOLTEST,
    TAG_FUNCEXPR, TAG_OPEXPR, TAG_PARAM, TAG_SAOP, TAG_VAR,
};
use crate::plan::join::pg::u64_p;
use crate::plan::s1::exec::star_leaves;
use crate::plan::s1::host::pg_make_const;
use crate::plan::s1::hybrid::custom_scan;
use crate::plan::s1::qual::jsonb;
use crate::plan::s1::{ast, hybrid};
use core::ffi::c_int;
use core::ptr;
use sift_abi::pg::INT8OID;
use sift_abi::{PgList, PgNode};
use sift_col_am::hybrid_quals::HybridQualsHost;
use sift_col_am::hybrid_semi::SemiPlanHost;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::pg::mcxt::with_current;
use sift_pg_base::pg::{PgBox, exprs};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
use sift_planner::hybrid_scan::{hybrid_filter_type, hybrid_type_usable};
const BOOL_IS_NOT_UNKNOWN: u64 = 5;
const KEYSET_LOC: i64 = -2;
use crate::abi::consts::F_LOWER_TEXT;
pub fn has_param_tree(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(n) = st.pop() {
        if pg_fields::tag(planner_node(&node_ptr(n))) == TAG_PARAM {
            return Ok(true);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            st.push(ch);
        }
    }
    Ok(false)
}
pub(super) fn score_outside(root: Option<PgRef<'_, sys::Node>>, relid: u64) -> Result<bool, SiftError> {
    let Some(root) = root else { return Ok(false) };
    let mut st = vec![root.as_ptr().cast::<PgNode>()];
    while let Some(n) = st.pop() {
        if pg_fields::tag(planner_node(&n.cast())) == TAG_AGGREF {
            continue;
        }
        if (custom_scan::is_score_expr(crate::plan::join::pg::u64_node(u64_p(n)), relid)? & 1) != 0 {
            return Ok(true);
        }
        for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
            st.push(node_ptr(ch));
        }
    }
    Ok(false)
}
pub fn is_exists_clause(mut n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if pg_fields::tag(planner_node(&node_ptr(n))) == TAG_BOOLTEST {
        let bt = ast::booleantest_arg_fields(crate::plan::join::pg::u64_node(n))?;
        if bt.0 == BOOL_IS_TRUE {
            n = bt.1;
        }
    }
    loop {
        let sp = custom_scan::hyb_plan_list_ptr(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(n))))?;
        if sp.0 == 1 {
            n = sp.1;
        } else {
            return Ok(sp.0 == 2 && (sp.1 == EXISTS_SUBLINK || sp.1 == ANY_SUBLINK));
        }
    }
}
pub(super) fn hybrid_key_set(clause: Option<PgRef<'_, sys::Node>>) -> Result<Option<PgRef<'_, PgNode>>, SiftError> {
    let Some(clause_ref) = clause else { return Ok(None) };
    let clause = clause_ref.as_ptr().cast::<PgNode>();
    if custom_scan::path_settings()?.2 == 0 {
        return Ok(None);
    }
    if pg_fields::tag(planner_node(&clause.cast())) != TAG_BOOLTEST {
        return Ok(None);
    }
    let clause_abi = opt_abi(Some(clause_ref));
    let bti = custom_scan::booleantest_location_fields(clause_abi)?;
    if bti.0 != BOOL_IS_NOT_UNKNOWN || (bti.1 as i64) != KEYSET_LOC {
        return Ok(None);
    }
    let arg = node_ptr(ast::booleantest_arg_fields(clause_abi)?.1);
    if arg.is_null() || pg_fields::tag(planner_node(&arg.cast())) != TAG_SAOP {
        return Ok(None);
    }
    let args = crate::pg::u64_ptr::<PgList>(native_ast::scalar_args(arg.cast_const()));
    let set = opt_abi(planner_list(&args.cast()).get(1)).as_ptr().cast::<PgNode>();
    let ok = !set.is_null()
        && pg_fields::tag(planner_node(&set.cast())) == TAG_PARAM
        && (native_ast::param(set.cast_const()) & 0xff) == PARAM_EXEC;
    Ok(crate::plan::join::pg::u64_node(u64_p(arg)).filter(|_| ok))
}
fn commuted_op(expr: PgRef<'_, sys::Node>) -> Result<u64, SiftError> {
    let (_, call) = expr.operator().ok_or_else(|| SiftError::invariant("only an operator commutes"))?;
    let (a0, a1) = (call.args().get(0), call.args().get(1));
    let is_column = |arg: Option<PgRef<'_, sys::Node>>| {
        arg.and_then(exprs::unrelabeled).is_some_and(|arg| arg.tag() == sys::NodeTag::T_Var)
    };
    let mut own = PgBox::copy_of(call)?;
    if !is_column(a0) && is_column(a1) {
        let comm = native_ast::commutator(call.opno())? as u32;
        if let Some((a0, a1)) = a0.zip(a1).filter(|_| comm != 0) {
            jsonb::set_op(crate::plan::hybrid::state::ref_node(&*own), u64::from(comm))?;
            own.args = exprs::list_of(&[a1, a0])?.as_ptr().cast();
        }
    }
    Ok(u64_p(own.into_raw()))
}
pub(super) fn commuted_fold_collation(op: PgRef<'_, sys::Node>) -> Result<u32, SiftError> {
    let q = node_ptr(commuted_op(op)?);
    let l = opt_abi(
        planner_list(&(pg_fields::op_args(planner_operator(&q.cast())).as_ptr().cast::<sift_abi::PgList>()).cast())
            .get(0),
    )
    .as_ptr()
    .cast::<PgNode>();
    if pg_fields::tag(planner_node(&l.cast())) == TAG_FUNCEXPR
        && (pg_fields::function(planner_node(&l.cast())) as u32) == F_LOWER_TEXT
    {
        Ok(pg_fields::func_collation(planner_node(&l.cast())) as u32)
    } else {
        Ok(pg_fields::op_collation(planner_operator(&q.cast())) as u32)
    }
}
pub fn int_op_strat(opno: u32) -> Result<c_int, SiftError> {
    Ok(hybrid::integer_operator_strategy(u64::from(opno))? as i32)
}
#[derive(Debug)]
pub(super) struct S1HybQualsHost {
    pub ix: u64,
    pub indexrel: u64,
}
impl HybridQualsHost for S1HybQualsHost {
    fn nulltest_info(&self, nt: u64) -> Result<(bool, u64), SiftError> {
        let f = native_ast::null_test(nt as *const _);
        Ok((((f >> 8) & 1) != 0, native_ast::null_arg(nt as *const _)))
    }
    fn saop_info(&self, sa: u64) -> Result<(u32, bool, u64, u32), SiftError> {
        let p = native_ast::scalar_op(sa as *const _);
        Ok((
            (p & 0xffff_ffff) as u32,
            (p >> 32) != 0,
            native_ast::scalar_args(sa as *const _),
            native_ast::scalar_collation(sa as *const _) as u32,
        ))
    }
    fn var_attno_if_local(&self, v: u64) -> Result<Option<i16>, SiftError> {
        let p = pg_fields::var_info(planner_node(&node_ptr(v)));
        Ok((((p >> 32) & 0xffff) == 0).then_some(((p >> 16) & 0xffff) as i16))
    }
    fn store_column(&self, attno: i16) -> Result<i32, SiftError> {
        let keys = unsafe {
            let ix = hybrid::store_ops_may_own(PgRef::from_raw(node_ptr(self.ix)))?;
            opt_slice(crate::pg::u64_const::<c_int>(ix.2), (ix.1 >> 32) as usize)
        };
        for (i, &k) in keys.iter().enumerate() {
            if k == c_int::from(attno) {
                return Ok(i as i32);
            }
        }
        Ok(-1)
    }
    fn op_strat_for_col(&self, opno: u32, col: i32) -> Result<i32, SiftError> {
        unsafe {
            let opf = node_ptr(hybrid::store_ops_may_own(PgRef::from_raw(node_ptr(self.ix)))?.3);
            Ok(hybrid::operator_strategy(PgRef::from_raw(opf), u64::from(opno), col as u32 as u64)? as i32)
        }
    }
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::tag(planner_node(&node_ptr(n))))
    }
    fn peel(&self, n: u64) -> Result<u64, SiftError> {
        Ok(native_ast::strip(n as *const _))
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(crate::plan::host::client::list_length(node_ptr(l).cast()) as usize)
    }
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(l as *const _, i as i64))
    }
    fn expr_type(&self, e: u64) -> Result<u32, SiftError> {
        Ok(native_ast::expr_type(e as *const _)? as u32)
    }
    fn elem_type(&self, t: u32) -> Result<u32, SiftError> {
        Ok(native_ast::element_type(u32::from(t))? as u32)
    }
    fn op_info(&self, op: u64) -> Result<(u32, u64, u32), SiftError> {
        Ok((
            (pg_fields::operator(planner_operator(&node_ptr(op))) & 0xffff_ffff) as u32,
            native_ast::op_args(op as *const _),
            pg_fields::op_collation(planner_operator(&node_ptr(op))) as u32,
        ))
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64, u32), SiftError> {
        Ok((
            (pg_fields::function(planner_node(&node_ptr(f))) & 0xffff_ffff) as u32,
            native_ast::func_args(f as *const _),
            pg_fields::func_collation(planner_node(&node_ptr(f))) as u32,
        ))
    }
    fn negator(&self, opno: u32) -> Result<u32, SiftError> {
        Ok(native_ast::negator(u32::from(opno))? as u32)
    }
    fn coll_det(&self, coll: u32) -> Result<bool, SiftError> {
        native_ast::deterministic(u32::from(coll)).map(|value| value != 0)
    }
    fn collate_is_c(&self, coll: u32) -> Result<bool, SiftError> {
        Ok(hybrid::collate_is_c(u64::from(coll))? != 0)
    }
    fn filter_type_ok(&self, typid: u32) -> bool {
        hybrid_filter_type(typid)
    }
    fn type_usable(&self, typid: u32) -> bool {
        hybrid_type_usable(typid)
    }
    fn bool_qual_to_op(&self, clause: u64) -> Result<u64, SiftError> {
        Ok(u64_p(unsafe { crate::hooks::store_bool_qual(node_ptr(clause)) }?))
    }
    fn commuted_op(&self, op: u64) -> Result<u64, SiftError> {
        // SAFETY: the qualification walker passes a live OpExpr from its current clause.
        commuted_op(crate::plan::join::pg::u64_live(op)?)
    }
    fn op_strat_int(&self, opno: u32) -> Result<i32, SiftError> {
        Ok(hybrid::integer_operator_strategy(u64::from(opno))? as i32)
    }
    fn runtime_value(&self, node: u64) -> Result<bool, SiftError> {
        Ok(hybrid::const_isnull(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(node))))? != 0)
    }
    fn numeric_stored_and_fits(&self, col: i32, rhs: u64) -> Result<bool, SiftError> {
        Ok(hybrid::numeric_const_fits(
            crate::plan::join::pg::u64_node(self.indexrel),
            opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(rhs))),
            col as u32 as u64,
        )? != 0)
    }
    fn float_rhs_ok(&self, rhs: u64) -> Result<bool, SiftError> {
        Ok(hybrid::widen(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(rhs))))? != 0)
    }
    fn leaf_array_image(&self, col: i32) -> Result<bool, SiftError> {
        Ok((hybrid::index_column_facts(None, self.indexrel, 0, col as u32 as u64)? & 8) != 0)
    }
    fn leaf_arrlen_head(&self, col: i32) -> Result<bool, SiftError> {
        Ok((hybrid::index_column_facts(None, self.indexrel, 0, col as u32 as u64)? & 16) != 0)
    }
}
#[derive(Debug)]
pub struct S1SemiHost;
impl SemiPlanHost for S1SemiHost {
    fn has_group_sort_distinct_or_limit(&self, q: u64) -> bool {
        let query = q as *const PgNode;
        !pg_fields::groups(planner_node(&query.cast_mut().cast())).as_ptr().cast::<sift_abi::PgList>().is_null()
            || !pg_fields::sort(planner_node(&query.cast_mut().cast())).as_ptr().cast::<sift_abi::PgList>().is_null()
            || !pg_fields::distinct(planner_node(&query.cast_mut().cast())).as_ptr().is_null()
            || !pg_fields::limit(planner_node(&query.cast_mut().cast())).as_ptr().is_null()
    }
    fn rte_info(&self, rte: u64) -> Result<(u8, u8, bool, bool, bool, u32), SiftError> {
        let fl = native_ast::rte_flags(rte as *const _)?;
        let relid = pg_fields::relid(planner_node(&node_ptr(rte))) as u32;
        Ok((
            (fl & 0xff) as u8,
            ((fl >> 8) & 0xff) as u8,
            ((fl >> 20) & 1) != 0,
            ((fl >> 17) & 1) != 0,
            ((fl >> 18) & 1) != 0,
            relid,
        ))
    }
    fn var_info(&self, v: u64) -> Result<(u16, i16, u16, u32), SiftError> {
        let p = pg_fields::var_info(planner_node(&node_ptr(v)));
        Ok((
            (p & 0xffff) as u16,
            ((p >> 16) & 0xffff) as i16,
            ((p >> 32) & 0xffff) as u16,
            pg_fields::var_type(planner_node(&node_ptr(v))) as u32,
        ))
    }
    fn param_info(&self, p: u64) -> Result<(u8, u16), SiftError> {
        let v = native_ast::param(p as *const _);
        Ok(((v & 0xff) as u8, ((v >> 8) & 0xffff) as u16))
    }
    fn has_match(&self, quals: u64) -> Result<bool, SiftError> {
        if quals == 0 {
            return Ok(false);
        }
        let cat = custom_scan::path_settings()?;
        let match_op = (cat.0 & 0xffff_ffff) as u32;
        let match_func = (cat.0 >> 32) as u32;
        let match_idx = (cat.1 & 0xffff_ffff) as u32;
        let mut st = vec![quals];
        while let Some(n) = st.pop() {
            let tag = pg_fields::tag(planner_node(&node_ptr(n)));
            if tag == TAG_OPEXPR && (pg_fields::operator(planner_operator(&node_ptr(n))) as u32) == match_op {
                return Ok(true);
            }
            if tag == TAG_FUNCEXPR {
                let fid = pg_fields::function(planner_node(&node_ptr(n))) as u32;
                if fid == match_func || fid == match_idx {
                    return Ok(true);
                }
            }
            for ch in pg_children_iter(n, 0, 0, false)? {
                st.push(ch);
            }
        }
        Ok(false)
    }
    fn rest_outer_refs_and_quiet(&self, rest_nodes: &[u64]) -> Result<bool, SiftError> {
        let list = pg_node_list(rest_nodes, false)?;
        let mut st = vec![list];
        while let Some(n) = st.pop() {
            if pg_fields::tag(planner_node(&node_ptr(n))) == TAG_VAR
                && ((pg_fields::var_info(planner_node(&node_ptr(n))) >> 32) & 0xffff) > 0
            {
                return Ok(false);
            }
            for ch in pg_children_iter(n, 0, 0, false)? {
                st.push(ch);
            }
        }
        crate::ile::safety::node_quiet_addr(list)
    }
    fn col_key_indexed(&self, relid: u32, attno: i16) -> Result<bool, SiftError> {
        let rel = custom_scan::relation_open(u64::from(relid))?;
        let ixl = star_leaves::relation_indexes(rel.node().as_ptr())?.cast::<PgList>();
        let mut found = false;
        for ixid in planner_oids(&(ixl as *mut PgNode)).iter() {
            if star_leaves::store_ops_for_oid(u64::from(ixid), 0)?.0 == 0 {
                continue;
            }
            let ix = star_leaves::index_open(u64::from(ixid))?.0;
            let hdr = crate::plan::s1::qual::index_key_columns(ix.node())?;
            let keys = unsafe { opt_slice(crate::pg::u64_const::<i16>(hdr.0), hdr.1 as usize) };
            if keys.contains(&attno) {
                found = true;
            }
            let _ = star_leaves::index_close(ix.node())?;
        }
        let _ = custom_scan::relation_close(rel.node())?;
        Ok(found)
    }
    fn build_keyset_saop(
        &self,
        sub: u64,
        inner_var: u64,
        outer_var: u64,
        join_op: u64,
        inner_relid: u32,
        inner_attno: i16,
        cap: i32,
        rest_nodes: &[u64],
    ) -> Result<u64, SiftError> {
        let mut copied = Vec::with_capacity(rest_nodes.len() + 1);
        for &r in rest_nodes {
            copied.push(native_ast::copy(r as *const _)?);
        }
        if custom_scan::att_not_null(u64::from(inner_relid), inner_attno as u16 as u64)? == 0 {
            copied.push(ast::make_boolean_test(native_ast::copy(inner_var as *const _)?, IS_NOT_NULL)?);
        }
        let rest_list =
            if copied.is_empty() { ptr::null_mut::<PgNode>() } else { node_ptr(pg_node_list(&copied, false)?).cast() };
        let lim = pg_make_const(INT8OID, i64::from(cap + 1) as u64, -1, 8, false, true, 0, false)?;
        Ok(u64_p(with_current(|memory| {
            let (inner_ref, rest_ref) = unsafe {
                (PgRef::from_raw(node_ptr(native_ast::copy(inner_var as *const _)?)), PgRef::from_raw(rest_list.cast()))
            };
            let te = ast::make_target(memory, inner_ref, 1)?;
            custom_scan::hyb_plan_copy(
                memory,
                opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(sub))),
                opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(join_op))),
                Some(te),
                opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(outer_var))),
                rest_ref,
                lim,
            )
            .map(|node| node.as_ptr())
        })?))
    }
    fn install_alt_quals(&self, alt: u64, orig_quals: &[u64], keysets: &[u64]) -> Result<(), SiftError> {
        let mut qs = Vec::with_capacity(orig_quals.len() * 2);
        for (&q, &set) in orig_quals.iter().zip(keysets.iter()) {
            if set == 0 {
                qs.push(q);
            } else {
                qs.push(ast::make_null_test(q, BOOL_IS_TRUE, -1)?);
                qs.push(ast::make_null_test(set, BOOL_IS_NOT_UNKNOWN, KEYSET_LOC)?);
            }
        }
        let ql = node_ptr(pg_node_list(&qs, false)?);
        let _ = custom_scan::ands_explicit(opt_abi(planner_node::<sift_pg_sys::Node>(&node_ptr(alt))), unsafe {
            PgRef::from_raw(ql)
        })?;
        Ok(())
    }
    fn and_list(&self, quals: u64) -> Result<u64, SiftError> {
        native_ast::clauses(quals as *const _)
    }
    fn list_len(&self, list: u64) -> Result<usize, SiftError> {
        Ok(crate::plan::host::client::list_length(node_ptr(list).cast()) as usize)
    }
    fn list_nth(&self, list: u64, idx: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(list as *const _, idx as i64))
    }
    fn node_tag(&self, node: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::tag(planner_node(&node_ptr(node))))
    }
    fn peel(&self, node: u64) -> Result<u64, SiftError> {
        Ok(native_ast::strip(node as *const _))
    }
    fn copy_node(&self, node: u64) -> Result<u64, SiftError> {
        native_ast::copy(node as *const _)
    }
    fn query_flags(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::query_flags(q as *const _))
    }
    fn query_rtable(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::rtable(q as *const _))
    }
    fn query_fromlist(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::fromlist(q as *const _))
    }
    fn query_quals(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::quals(q as *const _))
    }
    fn query_tlist(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::targets(q as *const _))
    }
    fn rtr_index(&self, rtr: u64) -> Result<u32, SiftError> {
        Ok(native_ast::rtindex(rtr as *const _) as u32)
    }
    fn rte_at(&self, q: u64, rti: u32) -> Result<u64, SiftError> {
        Ok(native_ast::rte(q as *const _, u32::from(rti)))
    }
    fn sublink_info(&self, sl: u64) -> Result<(u64, u64, u64), SiftError> {
        Ok((
            native_ast::link_type(sl as *const _),
            native_ast::subselect(sl as *const _),
            native_ast::link_test(sl as *const _),
        ))
    }
    fn op_info(&self, op: u64) -> Result<(u32, u64), SiftError> {
        Ok((
            (pg_fields::operator(planner_operator(&node_ptr(op))) & 0xffff_ffff) as u32,
            native_ast::op_args(op as *const _),
        ))
    }
    fn te_info(&self, te: u64) -> Result<(u64, bool), SiftError> {
        Ok((native_ast::target_expr(te as *const _), (pg_fields::target_info(planner_node(&node_ptr(te))) & 1) != 0))
    }
    fn expr_type(&self, e: u64) -> Result<u32, SiftError> {
        Ok(native_ast::expr_type(e as *const _)? as u32)
    }
    fn op_mergejoinable(&self, opno: u32, typid: u32) -> Result<bool, SiftError> {
        native_ast::mergeable(u32::from(opno), u32::from(typid)).map(|value| value != 0)
    }
    fn op_strict(&self, opno: u32) -> Result<bool, SiftError> {
        native_ast::strict(u32::from(opno)).map(|value| value != 0)
    }
    fn typlen(&self, typid: u32) -> Result<i16, SiftError> {
        Ok((native_ast::typlen(u32::from(typid))? as i64) as i16)
    }
    fn acl_push_max(&self, nquals: i32, width: i32) -> Result<i32, SiftError> {
        Ok(custom_scan::hyb_acl_push_max(nquals as u32 as u64, width as u32 as u64)? as i64 as i32)
    }
}
pub fn is_hybrid_plan_tree(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(pl) = st.pop() {
        let info = custom_scan::s1_cb(pl, &mut [0.0; 4])?;
        if info.0 != 0 {
            return Ok(true);
        }
        if info.1 != 0 {
            st.push(info.1);
        }
        if info.2 != 0 {
            st.push(info.2);
        }
    }
    Ok(false)
}
pub(super) fn score_list<'p>(
    root: PgRef<'p, sys::PlannerInfo>,
    rel: PgRef<'p, sys::RelOptInfo>,
) -> Result<PgListRef<'p, PgNode>, SiftError> {
    // SAFETY: score expressions are allocated in the current planner context.
    unsafe {
        let list = sift_pg_base::pg::pg_try_call(|| {
            crate::hooks::score_exprs(crate::hooks::opt_ref(root.as_ptr()), crate::hooks::opt_ref(rel.as_ptr()))
        })?;
        Ok(PgListRef::from_raw(list.cast()))
    }
}
pub(super) fn build_scan_plan<'pg>(
    memory: sift_pg_base::pg::McxtRef<'pg>,
    root: PgRef<'_, sys::PlannerInfo>,
    rel: PgRef<'_, sys::RelOptInfo>,
    best: NodeOpt<'_>,
    tlist: PgListRef<'_, sys::TargetEntry>,
    clauses: PgListRef<'_, sys::RestrictInfo>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    let cp = custom_scan::custompath_custom_private(best)?.as_ptr().cast::<PgList>();
    let ints = native_ast::nth(cp.cast_const(), 0);
    let exprs = opt_abi(planner_list(&cp.cast()).get(2)).as_ptr();
    let all = opt_abi(planner_list(&cp.cast()).get(3)).as_ptr();
    let mut kept = ptr::null_mut::<PgNode>();
    for ri in clauses.iter().flatten() {
        let cl = ri.clause().as_ptr().cast();
        if custom_scan::list_member(all, cl)? != 0 {
            kept = ast::append(kept.cast(), cl)?.cast();
        }
    }
    let targets = rel.reltarget().map(|t| t.exprs()).unwrap_or_default();
    let relid = u64::from(rel.relid());
    let all_ex = ast::concat(ast::copy_list(all)?, exprs)?;
    let comb = ast::concat(ast::copy_list(targets.as_ptr().cast())?, all_ex)?;
    let vars = ast::var_clause(comb, PVC_RECURSE_PLACEHOLDERS)?.cast::<PgList>();
    let mut tlexprs = ptr::null_mut::<PgList>();
    for i in 0..(planner_list(&vars.cast()).len() as i64) {
        let v = opt_abi(planner_list(&vars.cast()).get((i) as usize)).as_ptr().cast::<PgNode>();
        if (pg_fields::var_info(planner_node(&v.cast())) & 0xffff) == relid {
            tlexprs = custom_scan::append_unique(tlexprs.cast(), v.cast())?.cast();
        }
    }
    let ses = score_list(root, rel)?.as_ptr().cast();
    tlexprs = ast::concat(tlexprs.cast(), ast::copy_list(ses)?)?.cast();
    let mut stlist = ptr::null_mut::<PgNode>();
    for i in 0..(planner_list(&tlexprs.cast()).len() as i64) {
        let te = with_current(|memory| {
            ast::make_target(memory, opt_abi(planner_list(&tlexprs.cast()).get(i as usize)), i + 1)
                .map(|node| node.as_ptr())
        })?;
        stlist = ast::append(stlist.cast(), te)?.cast();
    }
    let out_tl = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::hooks::score_outputs(
                crate::hooks::opt_ref(root.as_ptr()),
                crate::hooks::opt_ref(rel.as_ptr()),
                crate::hooks::opt_ref(tlist.as_ptr()),
            )
        })
    }?;
    let priv_l =
        pg_node_list(&[ints, native_ast::nth(cp.cast_const(), 1), native_ast::nth(cp.cast_const(), 4)], false)?;
    let pack = pg_node_list(&[ints, u64_p(out_tl), u64_p(kept), u64_p(stlist), u64_p(exprs), priv_l], false)?;
    custom_scan::make_or_copy(memory, opt_abi(Some(root)), best, crate::plan::join::pg::u64_node(pack), Some(relid))
}
pub(super) fn build_agg_plan<'pg>(
    memory: sift_pg_base::pg::McxtRef<'pg>,
    root: NodeOpt<'_>,
    best: NodeOpt<'_>,
    tlist: PgListRef<'_, sys::Node>,
) -> Result<PgRef<'pg, PgNode>, SiftError> {
    let tlist = u64_p(tlist.as_ptr());
    let cp = custom_scan::custompath_custom_private(best)?.as_ptr().cast::<PgList>();
    let priv0 = opt_abi(planner_list(&cp.cast()).get(0)).as_ptr().cast::<PgList>();
    let ints = native_ast::nth(priv0.cast_const(), 0);
    let p4 = opt_abi(planner_list(&cp.cast()).get(4)).as_ptr().cast::<PgList>();
    let qual = opt_abi(planner_list(&p4.cast()).get(0)).as_ptr();
    let exprs = opt_abi(planner_list(&cp.cast()).get(1)).as_ptr();
    let stlist = opt_abi(planner_list(&cp.cast()).get(3)).as_ptr();
    let priv_l = pg_node_list(
        &[
            ints,
            native_ast::nth(priv0.cast_const(), 1),
            native_ast::nth(priv0.cast_const(), 2),
            native_ast::nth(cp.cast_const(), 2),
            native_ast::nth(p4.cast_const(), 1),
        ],
        false,
    )?;
    let pack = pg_node_list(&[ints, tlist, u64_p(qual), u64_p(stlist), u64_p(exprs), priv_l], false)?;
    custom_scan::make_or_copy(memory, root, best, crate::plan::join::pg::u64_node(pack), None)
}
