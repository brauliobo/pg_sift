use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::hooks::{pg_children_iter, pg_node_list};
use crate::plan::consts::{
    BOOL_IS_TRUE, PARAM_EXEC_WORD as PARAM_EXEC, TAG_BOOLTEST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_SAOP,
};
use crate::plan::consts::{PVC_RECURSE_PLACEHOLDERS, TAG_AGGREF, TAG_PARAM, TAG_VAR};
use crate::plan::join::pg::u64_p;
use crate::plan::s1::ast;
use crate::plan::s1::exec::star_leaves;
use crate::plan::s1::host::pg_make_const;
use crate::plan::s1::hybrid;
use crate::plan::s1::hybrid::custom_scan;
use crate::plan::s1::qual::jsonb;
use core::ffi::c_int;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::PgNode;
use sift_abi::pg::INT8OID;
use sift_col_am::hybrid_quals::HybridQualsHost;
use sift_col_am::hybrid_semi::SemiPlanHost;
use sift_host::SiftError;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_planner::hybrid_scan::{hybrid_filter_type, hybrid_type_usable};
const BOOL_IS_NOT_UNKNOWN: u64 = 5;
use crate::plan::consts::{
    ANY_SUBLINK_WORD as ANY_SUBLINK, EXISTS_SUBLINK_WORD as EXISTS_SUBLINK,
    IS_NOT_NULL_WORD as IS_NOT_NULL,
};
const KEYSET_LOC: i64 = -2;
use crate::abi::consts::F_LOWER_TEXT;
pub fn has_param_tree(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(n) = st.pop() {
        if pg_fields::tag(n as *const _) == TAG_PARAM {
            return Ok(true);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            st.push(ch);
        }
    }
    Ok(false)
}
pub fn score_outside(root: *mut sift_abi::PgNode, relid: u64) -> Result<bool, SiftError> {
    if root.is_null() {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(n) = st.pop() {
        if pg_fields::tag(n as *const _) == TAG_AGGREF {
            continue;
        }
        if (custom_scan::is_score_expr(n.cast(), relid)? & 1) != 0 {
            return Ok(true);
        }
        for ch in pg_children_iter(u64_p(n), 0, 0, false)? {
            st.push(ch as usize as *mut sift_abi::PgNode);
        }
    }
    Ok(false)
}
pub fn is_exists_clause(mut n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if pg_fields::tag(n as *const _) == TAG_BOOLTEST {
        let bt = ast::booleantest_arg_fields(n as usize as *mut sift_abi::PgNode)?;
        if bt.0 == BOOL_IS_TRUE {
            n = bt.1;
        }
    }
    loop {
        let sp = custom_scan::hyb_plan_list_ptr(n as usize as *mut sift_abi::PgNode)?;
        if sp.0 == 1 {
            n = sp.1;
        } else {
            return Ok(sp.0 == 2 && (sp.1 == EXISTS_SUBLINK || sp.1 == ANY_SUBLINK));
        }
    }
}
pub fn hybrid_key_set(clause: *mut PgNode) -> Result<(bool, *mut sift_abi::PgNode), SiftError> {
    if clause.is_null() || custom_scan::path_settings()?.2 == 0 {
        return Ok((false, ptr::null_mut::<sift_abi::PgNode>().cast()));
    }
    if pg_fields::tag(clause.cast_const()) != TAG_BOOLTEST {
        return Ok((false, ptr::null_mut::<sift_abi::PgNode>().cast()));
    }
    let bti = custom_scan::booleantest_location_fields(clause.cast())?;
    if bti.0 != BOOL_IS_NOT_UNKNOWN || (bti.1 as i64) != KEYSET_LOC {
        return Ok((false, ptr::null_mut::<sift_abi::PgNode>().cast()));
    }
    let arg = ast::booleantest_arg_fields(clause.cast())?.1 as usize as *mut PgNode;
    if arg.is_null() || pg_fields::tag(arg.cast_const()) != TAG_SAOP {
        return Ok((false, ptr::null_mut::<sift_abi::PgNode>().cast()));
    }
    let args = native_ast::scalar_args(arg.cast_const()) as usize as *mut PgList;
    let set = pg_fields::nth(args.cast_const(), 1).cast::<PgNode>();
    let ok = !set.is_null()
        && pg_fields::tag(set.cast_const()) == TAG_PARAM
        && (native_ast::param(set.cast_const()) & 0xff) == PARAM_EXEC;
    Ok((
        ok,
        if ok {
            arg.cast::<c_void>().cast()
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        },
    ))
}
pub fn commuted_op(op: *mut PgNode) -> Result<u64, SiftError> {
    let args = pg_fields::op_args(op.cast_const());
    let a0 = pg_fields::strip((pg_fields::nth(args.cast_const(), 0)).cast()).cast::<PgNode>();
    let cp = native_ast::copy(op.cast_const())?;
    if !a0.is_null() && pg_fields::tag(a0.cast_const()) == TAG_VAR {
        return Ok(cp);
    }
    let a1 = pg_fields::strip((pg_fields::nth(args.cast_const(), 1)).cast()).cast::<PgNode>();
    let opno = (pg_fields::operator(op.cast_const()) & 0xffff_ffff) as u32;
    if !a1.is_null() && pg_fields::tag(a1.cast_const()) == TAG_VAR {
        let comm = native_ast::commutator(u32::from(opno))? as u32;
        if comm != 0 {
            let _ = jsonb::set_op(cp as usize as *mut sift_abi::PgNode, u64::from(comm))?;
            let swapped = ast::list2(
                native_ast::nth(args.cast_const(), 1),
                pg_fields::nth(args.cast_const(), 0),
            )?;
            let _ = jsonb::set_opexpr_args(cp, swapped)?;
        }
    }
    Ok(cp)
}
pub fn commuted_fold_collation(op: *mut sift_abi::PgNode) -> Result<u32, SiftError> {
    let q = commuted_op(op.cast())? as usize as *mut PgNode;
    let l = pg_fields::nth((pg_fields::op_args(q.cast_const())).cast_const(), 0).cast::<PgNode>();
    if pg_fields::tag(l.cast_const()) == TAG_FUNCEXPR
        && (pg_fields::function(l.cast_const()) as u32) == F_LOWER_TEXT
    {
        Ok(pg_fields::func_collation(l.cast_const()) as u32)
    } else {
        Ok(pg_fields::op_collation(q.cast_const()) as u32)
    }
}
pub fn int_op_strat(opno: u32) -> Result<c_int, SiftError> {
    Ok(hybrid::integer_operator_strategy(u64::from(opno))? as i32)
}
#[derive(Debug)]
pub struct S1HybQualsHost {
    pub ix: u64,
    pub indexrel: u64,
}
impl HybridQualsHost for S1HybQualsHost {
    fn node_tag(&self, n: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::tag(n as *const _))
    }
    fn peel(&self, n: u64) -> Result<u64, SiftError> {
        Ok(native_ast::strip(n as *const _))
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(pg_fields::length(l as *const _) as usize)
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
            (pg_fields::operator(op as *const _) & 0xffff_ffff) as u32,
            native_ast::op_args(op as *const _),
            pg_fields::op_collation(op as *const _) as u32,
        ))
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64, u32), SiftError> {
        Ok((
            (pg_fields::function(f as *const _) & 0xffff_ffff) as u32,
            native_ast::func_args(f as *const _),
            pg_fields::func_collation(f as *const _) as u32,
        ))
    }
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
        let p = pg_fields::var_info(v as *const _);
        Ok((((p >> 32) & 0xffff) == 0).then_some(((p >> 16) & 0xffff) as i16))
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
        Ok(u64_p(hybrid::store_bool_qual(
            clause as usize as *mut sift_abi::PgNode,
        )?))
    }
    fn commuted_op(&self, op: u64) -> Result<u64, SiftError> {
        commuted_op(op as usize as *mut PgNode)
    }
    fn store_column(&self, attno: i16) -> Result<i32, SiftError> {
        let ix = hybrid::store_ops_may_own(self.ix as usize as *mut sift_abi::PgNode)?;
        let nkey = (ix.1 >> 32) as usize;
        let keys = unsafe { opt_slice(ix.2 as usize as *const c_int, nkey) };
        for (i, &k) in keys.iter().enumerate() {
            if k == c_int::from(attno) {
                return Ok(i as i32);
            }
        }
        Ok(-1)
    }
    fn op_strat_for_col(&self, opno: u32, col: i32) -> Result<i32, SiftError> {
        let opf = hybrid::store_ops_may_own(self.ix as usize as *mut sift_abi::PgNode)?.3 as usize
            as *mut sift_abi::PgNode;
        Ok(hybrid::operator_strategy(opf, u64::from(opno), col as u32 as u64)? as i32)
    }
    fn op_strat_int(&self, opno: u32) -> Result<i32, SiftError> {
        Ok(hybrid::integer_operator_strategy(u64::from(opno))? as i32)
    }
    fn runtime_value(&self, node: u64) -> Result<bool, SiftError> {
        Ok(hybrid::const_isnull(node as usize as *mut sift_abi::PgNode)? != 0)
    }
    fn numeric_stored_and_fits(&self, col: i32, rhs: u64) -> Result<bool, SiftError> {
        Ok(hybrid::numeric_const_fits(
            self.indexrel as usize as *mut sift_abi::PgNode,
            rhs as usize as *mut sift_abi::PgNode,
            col as u32 as u64,
        )? != 0)
    }
    fn float_rhs_ok(&self, rhs: u64) -> Result<bool, SiftError> {
        Ok(hybrid::widen(rhs as usize as *mut sift_abi::PgNode)? != 0)
    }
    fn leaf_array_image(&self, col: i32) -> Result<bool, SiftError> {
        Ok(
            (hybrid::index_column_facts(ptr::null_mut(), self.indexrel, 0, col as u32 as u64)? & 8)
                != 0,
        )
    }
    fn leaf_arrlen_head(&self, col: i32) -> Result<bool, SiftError> {
        Ok(
            (hybrid::index_column_facts(ptr::null_mut(), self.indexrel, 0, col as u32 as u64)?
                & 16)
                != 0,
        )
    }
}
#[derive(Debug)]
pub struct S1SemiHost;
impl SemiPlanHost for S1SemiHost {
    fn and_list(&self, quals: u64) -> Result<u64, SiftError> {
        native_ast::clauses(quals as *const _)
    }
    fn list_len(&self, list: u64) -> Result<usize, SiftError> {
        Ok(pg_fields::length(list as *const _) as usize)
    }
    fn list_nth(&self, list: u64, idx: usize) -> Result<u64, SiftError> {
        Ok(native_ast::nth(list as *const _, idx as i64))
    }
    fn node_tag(&self, node: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::tag(node as *const _))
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
    fn has_group_sort_distinct_or_limit(&self, q: u64) -> bool {
        let query = q as *const PgNode;
        !pg_fields::groups(query).is_null()
            || !pg_fields::sort(query).is_null()
            || !pg_fields::distinct(query).is_null()
            || !pg_fields::limit(query).is_null()
    }
    fn rtr_index(&self, rtr: u64) -> Result<u32, SiftError> {
        Ok(native_ast::rtindex(rtr as *const _) as u32)
    }
    fn rte_at(&self, q: u64, rti: u32) -> Result<u64, SiftError> {
        Ok(native_ast::rte(q as *const _, u32::from(rti)))
    }
    fn rte_info(&self, rte: u64) -> Result<(u8, u8, bool, bool, bool, u32), SiftError> {
        let fl = native_ast::rte_flags(rte as *const _)?;
        let relid = pg_fields::relid(rte as *const _) as u32;
        Ok((
            (fl & 0xff) as u8,
            ((fl >> 8) & 0xff) as u8,
            ((fl >> 20) & 1) != 0,
            ((fl >> 17) & 1) != 0,
            ((fl >> 18) & 1) != 0,
            relid,
        ))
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
            (pg_fields::operator(op as *const _) & 0xffff_ffff) as u32,
            native_ast::op_args(op as *const _),
        ))
    }
    fn var_info(&self, v: u64) -> Result<(u16, i16, u16, u32), SiftError> {
        let p = pg_fields::var_info(v as *const _);
        Ok((
            (p & 0xffff) as u16,
            ((p >> 16) & 0xffff) as i16,
            ((p >> 32) & 0xffff) as u16,
            pg_fields::var_type(v as *const _) as u32,
        ))
    }
    fn param_info(&self, p: u64) -> Result<(u8, u16), SiftError> {
        let v = native_ast::param(p as *const _);
        Ok(((v & 0xff) as u8, ((v >> 8) & 0xffff) as u16))
    }
    fn te_info(&self, te: u64) -> Result<(u64, bool), SiftError> {
        Ok((
            native_ast::target_expr(te as *const _),
            (pg_fields::target_info(te as *const _) & 1) != 0,
        ))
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
            let tag = pg_fields::tag(n as *const _);
            if tag == TAG_OPEXPR && (pg_fields::operator(n as *const _) as u32) == match_op {
                return Ok(true);
            }
            if tag == TAG_FUNCEXPR {
                let fid = pg_fields::function(n as *const _) as u32;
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
    fn acl_push_max(&self, nquals: i32, width: i32) -> Result<i32, SiftError> {
        Ok(custom_scan::hyb_acl_push_max(nquals as u32 as u64, width as u32 as u64)? as i64 as i32)
    }
    fn rest_outer_refs_and_quiet(&self, rest_nodes: &[u64]) -> Result<bool, SiftError> {
        let list = pg_node_list(rest_nodes, false)?;
        let mut st = vec![list];
        while let Some(n) = st.pop() {
            if pg_fields::tag(n as *const _) == TAG_VAR
                && ((pg_fields::var_info(n as *const _) >> 32) & 0xffff) > 0
            {
                return Ok(false);
            }
            for ch in pg_children_iter(n, 0, 0, false)? {
                st.push(ch);
            }
        }
        native_ast::quiet(list as *const _).map(|value| value != 0)
    }
    fn col_key_indexed(&self, relid: u32, attno: i16) -> Result<bool, SiftError> {
        let rel = custom_scan::relation_open(u64::from(relid))?;
        let ixl = star_leaves::relation_indexes(rel)?.cast::<PgList>();
        let nix = pg_fields::length(ixl.cast_const()) as i64;
        let mut found = false;
        for i in 0..nix {
            let ixid = star_leaves::index_oid_at(ixl.cast(), i)?;
            if star_leaves::store_ops_for_oid(ixid, 0)?.0 == 0 {
                continue;
            }
            let ix = star_leaves::index_open(ixid)?.0;
            let hdr = crate::plan::s1::qual::index_key_columns(ix)?;
            let keys = unsafe { opt_slice(hdr.0 as usize as *const i16, hdr.1 as usize) };
            if keys.contains(&attno) {
                found = true;
            }
            let _ = star_leaves::index_close(ix)?;
        }
        let _ = custom_scan::relation_close(rel)?;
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
            copied.push(
                ast::make_boolean_test(native_ast::copy(inner_var as *const _)?, IS_NOT_NULL)?[0],
            );
        }
        let rest_list = if copied.is_empty() {
            ptr::null_mut::<sift_abi::PgNode>()
        } else {
            (pg_node_list(&copied, false)? as usize as *mut sift_abi::PgNode).cast()
        };
        let te = ast::make_target(
            native_ast::copy(inner_var as *const _)? as usize as *mut sift_abi::PgNode,
            1,
        )?;
        let lim = pg_make_const(crate::plan::s1::host::PgMakeConstArgs {
            ty: INT8OID,
            val: i64::from(cap + 1) as u64,
            typmod: -1,
            len: 8,
            isnull: false,
            byval: true,
            collid: 0,
            num_from_i64: false,
        })?;
        Ok(u64_p(custom_scan::hyb_plan_copy(
            sub as usize as *mut sift_abi::PgNode,
            join_op as usize as *mut sift_abi::PgNode,
            te,
            outer_var as usize as *mut sift_abi::PgNode,
            rest_list.cast(),
            lim,
        )?))
    }
    fn install_alt_quals(
        &self,
        alt: u64,
        orig_quals: &[u64],
        keysets: &[u64],
    ) -> Result<(), SiftError> {
        let mut qs = Vec::with_capacity(orig_quals.len() * 2);
        for (&q, &set) in orig_quals.iter().zip(keysets.iter()) {
            if set == 0 {
                qs.push(q);
            } else {
                qs.push(ast::make_null_test(q, BOOL_IS_TRUE, -1)?);
                qs.push(ast::make_null_test(set, BOOL_IS_NOT_UNKNOWN, KEYSET_LOC)?);
            }
        }
        let ql = pg_node_list(&qs, false)? as usize as *mut sift_abi::PgNode;
        let _ = custom_scan::ands_explicit(alt as usize as *mut sift_abi::PgNode, ql)?;
        Ok(())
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
pub fn build_scan_plan(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
    best: *mut sift_abi::PgNode,
    tlist: *mut sift_abi::PgNode,
    clauses: *mut PgList,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = custom_scan::custompath_custom_private(best)?.cast::<PgList>();
    let ints = native_ast::nth(cp.cast_const(), 0);
    let exprs = pg_fields::nth(cp.cast_const(), 2);
    let all = pg_fields::nth(cp.cast_const(), 3);
    let mut kept = ptr::null_mut::<sift_abi::PgNode>();
    for i in 0..(pg_fields::length(clauses.cast_const()) as i64) {
        let ri = pg_fields::nth(clauses.cast_const(), i);
        let cl = custom_scan::restrictinfo_clause(ri)?;
        if custom_scan::list_member(all, cl)? != 0 {
            kept = ast::append(kept.cast(), cl)?.cast();
        }
    }
    let info = hybrid::plannerinfo_processed_tlist_fields(root, rel, 0)?;
    let relid = hybrid::plan_shape(root, rel, ptr::null_mut(), ptr::null_mut(), 0)?.2 & 0xffff_ffff;
    let all_ex = ast::concat(ast::copy_list(all)?, exprs)?;
    let comb = ast::concat(ast::copy_list(info.0.cast())?, all_ex)?;
    let vars = ast::var_clause(comb, PVC_RECURSE_PLACEHOLDERS)?.cast::<PgList>();
    let mut tlexprs = ptr::null_mut::<PgList>();
    for i in 0..(pg_fields::length(vars.cast_const()) as i64) {
        let v = pg_fields::nth(vars.cast_const(), i).cast::<PgNode>();
        if (pg_fields::var_info(v.cast_const()) & 0xffff) == relid {
            tlexprs = custom_scan::append_unique(tlexprs.cast(), v.cast())?.cast();
        }
    }
    let ses = hybrid::plan_shape(root, rel, ptr::null_mut(), ptr::null_mut(), 0)?.1 as usize
        as *mut sift_abi::PgNode;
    tlexprs = ast::concat(tlexprs.cast(), ast::copy_list(ses)?)?.cast();
    let mut stlist = ptr::null_mut::<sift_abi::PgNode>();
    for i in 0..(pg_fields::length(tlexprs.cast_const()) as i64) {
        let te = ast::make_target(pg_fields::nth(tlexprs.cast_const(), i), i + 1)?;
        stlist = ast::append(stlist.cast(), te)?.cast();
    }
    let out_tl = custom_scan::score_outputs(root, rel, tlist)?;
    let priv_l = pg_node_list(
        &[
            ints,
            native_ast::nth(cp.cast_const(), 1),
            native_ast::nth(cp.cast_const(), 4),
        ],
        false,
    )?;
    let pack = pg_node_list(
        &[
            ints,
            u64_p(out_tl),
            u64_p(kept),
            u64_p(stlist),
            u64_p(exprs),
            priv_l,
        ],
        false,
    )? as usize as *mut sift_abi::PgNode;
    Ok(custom_scan::make_or_copy(root, best, pack, relid)?)
}
pub fn build_agg_plan(
    root: *mut sift_abi::PgNode,
    best: *mut sift_abi::PgNode,
    tlist: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let cp = custom_scan::custompath_custom_private(best)?.cast::<PgList>();
    let priv0 = pg_fields::nth(cp.cast_const(), 0).cast::<PgList>();
    let ints = native_ast::nth(priv0.cast_const(), 0);
    let p4 = pg_fields::nth(cp.cast_const(), 4).cast::<PgList>();
    let qual = pg_fields::nth(p4.cast_const(), 0);
    let exprs = pg_fields::nth(cp.cast_const(), 1);
    let stlist = pg_fields::nth(cp.cast_const(), 3);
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
    let pack = pg_node_list(
        &[
            ints,
            tlist,
            u64_p(qual),
            u64_p(stlist),
            u64_p(exprs),
            priv_l,
        ],
        false,
    )? as usize as *mut sift_abi::PgNode;
    Ok(custom_scan::hyb_plan_make_or_copy(root, best, pack)?)
}
