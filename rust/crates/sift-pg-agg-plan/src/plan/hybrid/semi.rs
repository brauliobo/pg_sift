use crate::guard::opt_slice;
use crate::hooks::pg_fields;
use crate::hooks::{pg_children_iter, pg_node_list};
use crate::plan::consts::{
    BOOL_IS_TRUE, PARAM_EXEC_WORD as PARAM_EXEC, TAG_BOOLTEST, TAG_FUNCEXPR, TAG_OPEXPR, TAG_SAOP,
};
use crate::plan::consts::{PVC_RECURSE_PLACEHOLDERS, TAG_AGGREF, TAG_PARAM, TAG_VAR};
use crate::plan::s1::host::{
    pg_list_op, pg_make_const, pg_make_node, s1_ast_6, s1_ast_q, s1_bms, s1_exec_6, s1_exec_q,
};
use core::ffi::c_int;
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
pub fn score_outside(root: u64, relid: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(n) = st.pop() {
        if pg_fields::tag(n as *const _) == TAG_AGGREF {
            continue;
        }
        if (s1_ast_6(50, [n, relid, 0, 0, 0, 0], 16, 5)?[0] & 1) != 0 {
            return Ok(true);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            st.push(ch);
        }
    }
    Ok(false)
}
pub fn is_exists_clause(mut n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if pg_fields::tag(n as *const _) == TAG_BOOLTEST {
        let bt = s1_ast_q(7, n, 0, 0, 0, 0)?;
        if bt[0] == BOOL_IS_TRUE {
            n = bt[1];
        }
    }
    loop {
        let sp = s1_ast_6(50, [n, 0, 0, 0, 0, 0], 16, 15)?;
        if sp[0] == 1 {
            n = sp[1];
        } else {
            return Ok(sp[0] == 2 && (sp[1] == EXISTS_SUBLINK || sp[1] == ANY_SUBLINK));
        }
    }
}
pub fn hybrid_key_set(clause: u64) -> Result<(bool, u64), SiftError> {
    if clause == 0 || s1_ast_6(50, [0; 6], 16, 0)?[2] == 0 {
        return Ok((false, 0));
    }
    if pg_fields::tag(clause as *const _) != TAG_BOOLTEST {
        return Ok((false, 0));
    }
    let bti = s1_ast_6(50, [clause, 0, 0, 0, 0, 0], 16, 16)?;
    if bti[0] != BOOL_IS_NOT_UNKNOWN || (bti[1] as i64) != KEYSET_LOC {
        return Ok((false, 0));
    }
    let arg = s1_ast_q(7, clause, 0, 0, 0, 0)?[1];
    if arg == 0 || pg_fields::tag(arg as *const _) != TAG_SAOP {
        return Ok((false, 0));
    }
    let args = native_ast::scalar_args(arg as *const _);
    let set = pg_fields::nth(args as *const _, 1);
    let ok = set != 0
        && pg_fields::tag(set as *const _) == TAG_PARAM
        && (native_ast::param(set as *const _) & 0xff) == PARAM_EXEC;
    Ok((ok, if ok { arg } else { 0 }))
}
pub fn commuted_op(op: u64) -> Result<u64, SiftError> {
    let args = pg_fields::op_args(op as *const _);
    let a0 = pg_fields::strip((pg_fields::nth(args as *const _, 0)) as *const _);
    let cp = native_ast::copy(op as *const _)?;
    if a0 != 0 && pg_fields::tag(a0 as *const _) == TAG_VAR {
        return Ok(cp);
    }
    let a1 = pg_fields::strip((pg_fields::nth(args as *const _, 1)) as *const _);
    let opno = (pg_fields::operator(op as *const _) & 0xffff_ffff) as u32;
    if a1 != 0 && pg_fields::tag(a1 as *const _) == TAG_VAR {
        let comm = native_ast::commutator(u32::from(opno))? as u32;
        if comm != 0 {
            let _ = s1_ast_q(31, cp, u64::from(comm), 0, 0, 14)?;
            let swapped = pg_list_op(
                2,
                [
                    pg_fields::nth(args as *const _, 1),
                    pg_fields::nth(args as *const _, 0),
                    0,
                    0,
                    0,
                    0,
                ],
            )?;
            let _ = s1_ast_q(31, cp, swapped, 0, 0, 36)?;
        }
    }
    Ok(cp)
}
pub fn commuted_fold_collation(op: u64) -> Result<u32, SiftError> {
    let q = commuted_op(op)?;
    let l = pg_fields::nth((pg_fields::op_args(q as *const _)) as *const _, 0);
    if pg_fields::tag(l as *const _) == TAG_FUNCEXPR
        && (pg_fields::function(l as *const _) as u32) == F_LOWER_TEXT
    {
        Ok(pg_fields::func_collation(l as *const _) as u32)
    } else {
        Ok(pg_fields::op_collation(q as *const _) as u32)
    }
}
pub fn int_op_strat(opno: u32) -> Result<c_int, SiftError> {
    Ok(s1_ast_6(50, [0, 0, u64::from(opno), 0, 0, 0], 6, 4)?[0] as c_int)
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
        Ok(pg_fields::strip(n as *const _))
    }
    fn list_len(&self, l: u64) -> Result<usize, SiftError> {
        Ok(pg_fields::length(l as *const _) as usize)
    }
    fn list_nth(&self, l: u64, i: usize) -> Result<u64, SiftError> {
        Ok(pg_fields::nth(l as *const _, i as i64))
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
            pg_fields::op_args(op as *const _),
            pg_fields::op_collation(op as *const _) as u32,
        ))
    }
    fn func_info(&self, f: u64) -> Result<(u32, u64, u32), SiftError> {
        Ok((
            (pg_fields::function(f as *const _) & 0xffff_ffff) as u32,
            pg_fields::func_args(f as *const _),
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
        Ok(s1_ast_6(50, [0, 0, u64::from(coll), 0, 0, 0], 6, 1)?[0] != 0)
    }
    fn filter_type_ok(&self, typid: u32) -> bool {
        hybrid_filter_type(typid)
    }
    fn type_usable(&self, typid: u32) -> bool {
        hybrid_type_usable(typid)
    }
    fn bool_qual_to_op(&self, clause: u64) -> Result<u64, SiftError> {
        Ok(s1_ast_6(50, [0, 0, clause, 0, 0, 0], 6, 2)?[0])
    }
    fn commuted_op(&self, op: u64) -> Result<u64, SiftError> {
        commuted_op(op)
    }
    fn store_column(&self, attno: i16) -> Result<i32, SiftError> {
        let ix = s1_ast_6(50, [self.ix, 0, 0, 0, 0, 0], 1, 0)?;
        let nkey = (ix[1] >> 32) as usize;
        let keys = unsafe { opt_slice(ix[2] as usize as *const c_int, nkey) };
        for (i, &k) in keys.iter().enumerate() {
            if k == c_int::from(attno) {
                return Ok(i as i32);
            }
        }
        Ok(-1)
    }
    fn op_strat_for_col(&self, opno: u32, col: i32) -> Result<i32, SiftError> {
        let opf = s1_ast_6(50, [self.ix, 0, 0, 0, 0, 0], 1, 0)?[3];
        Ok(s1_ast_6(50, [opf, 0, u64::from(opno), col as u32 as u64, 0, 0], 6, 3)?[0] as i32)
    }
    fn op_strat_int(&self, opno: u32) -> Result<i32, SiftError> {
        Ok(s1_ast_6(50, [0, 0, u64::from(opno), 0, 0, 0], 6, 4)?[0] as i32)
    }
    fn runtime_value(&self, node: u64) -> Result<bool, SiftError> {
        Ok(s1_ast_6(50, [0, 0, node, 0, 0, 0], 6, 10)?[0] != 0)
    }
    fn numeric_stored_and_fits(&self, col: i32, rhs: u64) -> Result<bool, SiftError> {
        Ok(s1_ast_6(50, [0, self.indexrel, rhs, col as u32 as u64, 0, 0], 6, 6)?[0] != 0)
    }
    fn float_rhs_ok(&self, rhs: u64) -> Result<bool, SiftError> {
        Ok(s1_ast_6(50, [0, 0, rhs, 0, 0, 0], 6, 7)?[0] != 0)
    }
    fn leaf_array_image(&self, col: i32) -> Result<bool, SiftError> {
        Ok((s1_ast_6(50, [0, self.indexrel, 0, col as u32 as u64, 0, 0], 6, 0)?[0] & 8) != 0)
    }
    fn leaf_arrlen_head(&self, col: i32) -> Result<bool, SiftError> {
        Ok((s1_ast_6(50, [0, self.indexrel, 0, col as u32 as u64, 0, 0], 6, 0)?[0] & 16) != 0)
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
        Ok(pg_fields::nth(list as *const _, idx as i64))
    }
    fn node_tag(&self, node: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::tag(node as *const _))
    }
    fn peel(&self, node: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::strip(node as *const _))
    }
    fn copy_node(&self, node: u64) -> Result<u64, SiftError> {
        native_ast::copy(node as *const _)
    }
    fn query_flags(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::query_flags(q as *const _))
    }
    fn query_rtable(&self, q: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::rtable(q as *const _))
    }
    fn query_fromlist(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::fromlist(q as *const _))
    }
    fn query_quals(&self, q: u64) -> Result<u64, SiftError> {
        Ok(native_ast::quals(q as *const _))
    }
    fn query_tlist(&self, q: u64) -> Result<u64, SiftError> {
        Ok(pg_fields::targets(q as *const _))
    }
    fn has_group_sort_distinct_or_limit(&self, q: u64) -> bool {
        let query = q as *const sift_abi::PgNode;
        !pg_fields::groups(query).is_null()
            || pg_fields::sort(query) != 0
            || pg_fields::distinct(query) != 0
            || !pg_fields::limit(query).is_null()
    }
    fn rtr_index(&self, rtr: u64) -> Result<u32, SiftError> {
        Ok(native_ast::rtindex(rtr as *const _) as u32)
    }
    fn rte_at(&self, q: u64, rti: u32) -> Result<u64, SiftError> {
        Ok(pg_fields::rte(q as *const _, u32::from(rti)))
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
            pg_fields::op_args(op as *const _),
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
            pg_fields::target_expr(te as *const _),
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
        let cat = s1_ast_6(50, [0; 6], 16, 0)?;
        let match_op = (cat[0] & 0xffff_ffff) as u32;
        let match_func = (cat[0] >> 32) as u32;
        let match_idx = (cat[1] & 0xffff_ffff) as u32;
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
        Ok(s1_ast_6(
            50,
            [nquals as u32 as u64, width as u32 as u64, 0, 0, 0, 0],
            16,
            12,
        )?[0] as i64 as i32)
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
        let rel = s1_ast_6(50, [u64::from(relid), 0, 0, 0, 0, 0], 16, 13)?[0];
        let ixl = s1_exec_q(20, rel, 0, 0, 0, 8)?[0];
        let nix = pg_fields::length(ixl as *const _) as i64;
        let mut found = false;
        for i in 0..nix {
            let ixid = s1_exec_6(20, [ixl, 0, 0, 0, 0, 0], 9, i)?[0];
            if s1_exec_6(20, [ixid, 0, 0, 0, 0, 0], 4, 0)?[0] == 0 {
                continue;
            }
            let ix = s1_exec_6(20, [ixid, 0, 0, 0, 0, 0], 4, 1)?[0];
            let hdr = s1_ast_6(30, [ix, 0, 0, 0, 0, 0], 10, -1)?;
            let keys = unsafe { opt_slice(hdr[0] as usize as *const i16, hdr[1] as usize) };
            if keys.contains(&attno) {
                found = true;
            }
            let _ = s1_exec_6(20, [0, 0, ix, 0, 0, 0], 4, 4)?;
        }
        let _ = s1_ast_6(50, [rel, 0, 0, 0, 0, 0], 16, 14)?;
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
        if s1_ast_6(
            50,
            [
                u64::from(inner_relid),
                inner_attno as u16 as u64,
                0,
                0,
                0,
                0,
            ],
            16,
            6,
        )?[0]
            == 0
        {
            copied.push(pg_make_node(
                5,
                [
                    native_ast::copy(inner_var as *const _)?,
                    IS_NOT_NULL,
                    0,
                    0,
                    0,
                    0,
                ],
                -1,
            )?);
        }
        let rest_list = if copied.is_empty() {
            0
        } else {
            pg_node_list(&copied, false)?
        };
        let te = pg_make_node(
            6,
            [native_ast::copy(inner_var as *const _)?, 0, 0, 0, 0, 0],
            1,
        )?;
        let lim = pg_make_const(
            INT8OID,
            i64::from(cap + 1) as u64,
            -1,
            8,
            false,
            true,
            0,
            false,
        )?;
        Ok(s1_ast_6(50, [sub, join_op, te, outer_var, rest_list, lim], 16, 1)?[0])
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
                qs.push(pg_make_node(4, [q, BOOL_IS_TRUE, 0, 0, 0, 0], -1)?);
                qs.push(pg_make_node(
                    4,
                    [set, BOOL_IS_NOT_UNKNOWN, 0, 0, 0, 0],
                    KEYSET_LOC,
                )?);
            }
        }
        let ql = pg_node_list(&qs, false)?;
        let _ = s1_ast_6(50, [alt, ql, 0, 0, 0, 0], 16, 7)?;
        Ok(())
    }
}
pub fn is_hybrid_plan_tree(root: u64) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut st = vec![root];
    while let Some(pl) = st.pop() {
        let info = s1_ast_6(50, [pl, 0, 0, 0, 0, 0], 16, 2)?;
        if info[0] != 0 {
            return Ok(true);
        }
        if info[1] != 0 {
            st.push(info[1]);
        }
        if info[2] != 0 {
            st.push(info[2]);
        }
    }
    Ok(false)
}
pub fn build_scan_plan(
    root: u64,
    rel: u64,
    best: u64,
    tlist: u64,
    clauses: u64,
) -> Result<u64, SiftError> {
    let cp = s1_ast_6(50, [best, 0, 0, 0, 0, 0], 16, 9)?[0];
    let ints = pg_fields::nth(cp as *const _, 0);
    let exprs = pg_fields::nth(cp as *const _, 2);
    let all = pg_fields::nth(cp as *const _, 3);
    let mut kept = 0u64;
    for i in 0..(pg_fields::length(clauses as *const _) as i64) {
        let ri = pg_fields::nth(clauses as *const _, i);
        let cl = s1_ast_6(50, [ri, 0, 0, 0, 0, 0], 16, 10)?[0];
        if s1_ast_6(50, [all, cl, 1, 0, 0, 0], 16, 11)?[0] != 0 {
            kept = pg_list_op(3, [kept, cl, 0, 0, 0, 0])?;
        }
    }
    let info = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 4, 0)?;
    let relid = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 0, 0)?[2] & 0xffff_ffff;
    let all_ex = pg_list_op(6, [pg_list_op(7, [all, 0, 0, 0, 0, 0])?, exprs, 0, 0, 0, 0])?;
    let comb = pg_list_op(
        6,
        [pg_list_op(7, [info[0], 0, 0, 0, 0, 0])?, all_ex, 0, 0, 0, 0],
    )?;
    let vars = s1_bms(12, comb, 0, PVC_RECURSE_PLACEHOLDERS)?;
    let mut tlexprs = 0u64;
    for i in 0..(pg_fields::length(vars as *const _) as i64) {
        let v = pg_fields::nth(vars as *const _, i);
        if (pg_fields::var_info(v as *const _) & 0xffff) == relid {
            tlexprs = s1_ast_6(50, [tlexprs, v, 2, 0, 0, 0], 16, 11)?[0];
        }
    }
    let ses = s1_ast_6(50, [root, rel, 0, 0, 0, 0], 0, 0)?[1];
    tlexprs = pg_list_op(
        6,
        [tlexprs, pg_list_op(7, [ses, 0, 0, 0, 0, 0])?, 0, 0, 0, 0],
    )?;
    let mut stlist = 0u64;
    for i in 0..(pg_fields::length(tlexprs as *const _) as i64) {
        let te = pg_make_node(
            6,
            [pg_fields::nth(tlexprs as *const _, i), 0, 0, 0, 0, 0],
            i + 1,
        )?;
        stlist = pg_list_op(3, [stlist, te, 0, 0, 0, 0])?;
    }
    let out_tl = s1_ast_6(50, [root, rel, tlist, 0, 0, 0], 16, 8)?[0];
    let priv_l = pg_node_list(
        &[
            ints,
            pg_fields::nth(cp as *const _, 1),
            pg_fields::nth(cp as *const _, 4),
        ],
        false,
    )?;
    let pack = pg_node_list(&[ints, out_tl, kept, stlist, exprs, priv_l], false)?;
    Ok(s1_ast_6(50, [root, best, pack, relid, 0, 0], 15, 0)?[0])
}
pub fn build_agg_plan(root: u64, best: u64, tlist: u64) -> Result<u64, SiftError> {
    let cp = s1_ast_6(50, [best, 0, 0, 0, 0, 0], 16, 9)?[0];
    let priv0 = pg_fields::nth(cp as *const _, 0);
    let ints = pg_fields::nth(priv0 as *const _, 0);
    let p4 = pg_fields::nth(cp as *const _, 4);
    let qual = pg_fields::nth(p4 as *const _, 0);
    let exprs = pg_fields::nth(cp as *const _, 1);
    let stlist = pg_fields::nth(cp as *const _, 3);
    let priv_l = pg_node_list(
        &[
            ints,
            pg_fields::nth(priv0 as *const _, 1),
            pg_fields::nth(priv0 as *const _, 2),
            pg_fields::nth(cp as *const _, 2),
            pg_fields::nth(p4 as *const _, 1),
        ],
        false,
    )?;
    let pack = pg_node_list(&[ints, tlist, qual, stlist, exprs, priv_l], false)?;
    Ok(s1_ast_6(50, [root, best, pack, 0, 0, 0], 15, 1)?[0])
}
