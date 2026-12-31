use super::key_rels::{Rel, clauses};
use super::lat_plan::Tie;
use super::native;
use super::safety::{agg_node_alone, outer_refs_node_impl};
use crate::abi::consts::{PARAM_EXTERN, RTE_CTE, RTE_FUNCTION, RTE_RELATION, RTE_SUBQUERY, RTE_VALUES};
use crate::guard;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_AGGREF, TAG_BOOL_TEST, TAG_BOOLEXPR, TAG_CASE_EXPR, TAG_COALESCE, TAG_COERCE_VIA_IO, TAG_CONST,
    TAG_FUNCEXPR, TAG_INDEX_PATH, TAG_JSON_EXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_QUERY,
    TAG_SCALAR_ARRAY_OP, TAG_SUBLINK, TAG_SUBPLAN, TAG_VAR, TAG_WINFUNC, add_named_target, copy_object, index_opt_keys,
    list_append, list_copy, list_len, list_nth, node_tag, opexpr_binary, raise_cte_level, remap_var, tree_mutate,
    u64_ptr,
};
use crate::plan::bridge::ast_helpers::{make_query_impl, sort_clause_impl};
use crate::plan::host::client::{fd_set, fd_set_ptr};
use crate::plan::host::fields::{
    FD_QUERY_DISTINCTCLAUSE, FD_QUERY_GROUPCLAUSE, FD_QUERY_JOINTREE, FD_QUERY_RTABLE, FD_QUERY_RTEPERMINFOS,
    FD_QUERY_SORTCLAUSE, FD_QUERY_TARGETLIST, FD_RANGETBLENTRY_FUNCTIONS, FD_RANGETBLENTRY_PERMINFOINDEX,
    FD_RANGETBLENTRY_SECURITYQUALS,
};
use crate::plan::join::pg::u64_p;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, FIRST_NORMAL_OID};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::planner;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
const LAT_KEYS_TAG_RTE: i32 = 25;
const LAT_KEYS_TAG_ROW_CMP: i32 = 26;
const LAT_KEYS_TAG_MINMAX: i32 = 27;
const LAT_KEYS_TAG_NULLIF: i32 = 29;
const TAG_FIELD_SELECT: i32 = 52;
fn same_col(a: *const sift_abi::PgNode, b: *const sift_abi::PgNode) -> Result<bool, SiftError> {
    let va = pg_fields::var_info(a.cast());
    let vb = pg_fields::var_info(b.cast());
    Ok((va & 0xffff_ffff) == (vb & 0xffff_ffff))
}
fn walk_outer_cols(n: *mut sift_abi::PgNode, cols: &mut *mut PgList, ok: &mut bool) -> Result<(), SiftError> {
    if n.is_null() {
        return Ok(());
    }
    match node_tag(n) {
        TAG_PLACEHOLDER_VAR => {
            *ok = false;
            return Ok(());
        }
        TAG_VAR => {
            let vv = pg_fields::var_info(n.cast());
            let lup = ((vv >> 32) & 0xffff) as u32;
            let att = ((vv >> 16) & 0xffff) as i16;
            if lup > 0 {
                *ok &= lup == 1 && att > 0;
                let mut seen = false;
                for col in unsafe { list_iter_ptr::<sift_abi::PgNode>((*cols).cast()) } {
                    if same_col(col, n)? {
                        seen = true;
                        break;
                    }
                }
                if *ok && !seen {
                    *cols = list_append(*cols, copy_object(n)?)?;
                }
            }
            return Ok(());
        }
        _ => {}
    }
    for ch in crate::hooks::pg_children_iter(n as usize as u64, 0, 0, false)? {
        walk_outer_cols(u64_ptr(ch), cols, ok)?;
    }
    Ok(())
}
pub fn outer_cols_impl(sub: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut cols = ptr::null_mut();
    let mut ok = true;
    for ch in crate::hooks::pg_children_iter(u64_p(sub), 1, 0, false)? {
        walk_outer_cols(u64_ptr(ch), &mut cols, &mut ok)?;
    }
    Ok(if ok { cols.cast() } else { ptr::null_mut() })
}
pub fn outer_cols_match(cols: PgListRef<'_, Node>, ties: &[Tie]) -> bool {
    let column = |node: *const sift_abi::PgNode| pg_fields::var_info(node.cast()) as u32;
    !cols.is_empty()
        && ties.iter().all(|tie| node_tag(tie.probe) == TAG_VAR)
        && cols.iter().flatten().all(|col| ties.iter().any(|tie| column(tie.probe) == column(col.as_ptr().cast())))
}
fn mutate_key_cols(
    node: *mut sift_abi::PgNode,
    is_query: bool,
    cols: PgListRef<'_, Node>,
    up: u32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    tree_mutate(node, is_query, 0, |n| {
        if node_tag(n) == TAG_VAR {
            let vv = pg_fields::var_info(n.cast());
            if ((vv >> 32) & 0xffff) as u32 == up {
                for (i, col) in cols.iter().enumerate() {
                    if let Some(col) = col
                        && same_col(col.as_ptr().cast(), n)?
                    {
                        let v = copy_object(n)?;
                        remap_var(v, Some(1), Some((i + 1) as u64), None);
                        return Ok(MutAction::Replace(v));
                    }
                }
            }
        }
        Ok(MutAction::Recurse)
    })
}
pub fn lift_outer_cols_impl(sub: *const sift_abi::PgNode, map: &[u32]) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut ok = true;
    let q = tree_mutate(copy_object(sub)?, true, 0, |n| {
        if node_tag(n) != TAG_VAR {
            return Ok(MutAction::Recurse);
        }
        let v = copy_object(n)?;
        let vv = pg_fields::var_info(v.cast());
        let vno = (vv & 0xffff) as usize;
        let lup = ((vv >> 32) & 0xffff) as u32;
        if lup == 1 {
            let mapped = map.get(vno).copied().unwrap_or(0);
            ok &= mapped != 0;
            remap_var(v, Some(u64::from(mapped)), None, None);
        } else if lup == 2 {
            remap_var(v, None, None, Some(1));
        } else if lup > 2 {
            ok = false;
            remap_var(v, None, None, None);
        } else {
            remap_var(v, None, None, None);
        }
        Ok(MutAction::Replace(v))
    })?;
    Ok(if ok { q } else { ptr::null_mut() })
}
pub fn subquery_rte_impl(
    sub: *mut sift_abi::PgNode,
    name: *const c_char,
    lateral: bool,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let tl = pg_fields::targets(sub.cast());
    let mut cols: *mut PgList = ptr::null_mut();
    for te in unsafe { list_iter_ptr::<sift_abi::PgNode>((tl).cast()) } {
        if (pg_fields::target_info(te.cast()) & 1) == 0 {
            let rn = native::make_ptr(7, te, 2, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let cname = if rn.is_null() { c"c".as_ptr() as *mut sift_abi::PgNode } else { rn.cast() };
            let s = native::string_ptr(cname)?;
            cols = list_append(cols, s)?;
        }
    }
    native::make_ptr(8, 2, sub, u64::from(lateral), name, cols, ptr::null_mut(), 0, ptr::null_mut())
}
pub fn remap_columns_impl(n: *mut sift_abi::PgNode, map: &[u32]) -> Result<(*mut sift_abi::PgNode, bool), SiftError> {
    if n.is_null() {
        return Ok((ptr::null_mut(), true));
    }
    let mut ok = true;
    let out = tree_mutate(n, false, 0, |cur| {
        match node_tag(cur) {
            TAG_VAR => {
                let v = copy_object(cur)?;
                let vv = pg_fields::var_info(v.cast());
                let vno = (vv & 0xffff) as usize;
                let lup = ((vv >> 32) & 0xffff) as u32;
                let mapped = map.get(vno).copied().unwrap_or(0);
                ok &= lup == 0 && mapped != 0;
                remap_var(v, Some(u64::from(mapped)), None, None);
                return Ok(MutAction::Replace(v));
            }
            TAG_PARAM => {
                if (native_ast::param(cur.cast()) & 0xff) as u32 == PARAM_EXTERN {
                    return Ok(MutAction::Replace(copy_object(cur)?));
                }
                ok = false;
                return Ok(MutAction::Replace(cur));
            }
            TAG_SUBPLAN | TAG_PLACEHOLDER_VAR => {
                ok = false;
            }
            _ => {}
        }
        Ok(MutAction::Recurse)
    })?;
    Ok((out, ok))
}
pub fn gated_probe_impl(
    probe: *const sift_abi::PgNode,
    gates: *mut PgList,
) -> Result<*const sift_abi::PgNode, SiftError> {
    let cond = u64_ptr::<sift_abi::PgNode>(native_ast::explicit(gates.cast())?);
    let res = copy_object(probe)?;
    let ty = native_ast::expr_type(probe.cast())?;
    let tm = native_ast::typmod(probe.cast())?;
    let coll = native_ast::collation(probe.cast())?;
    let def = native::operand_ptr(16, ty, tm, coll, ptr::null_mut())?;
    Ok(native::make_ptr(8, 0, cond, res, ty, coll, def, 0, ptr::null_mut())?.cast_const())
}
pub fn classify_expr_kind(n: *const sift_abi::PgNode) -> Result<u64, SiftError> {
    if n.is_null() {
        return Ok(0);
    }
    Ok(match node_tag(n) {
        TAG_VAR => 1,
        TAG_CONST => 2,
        TAG_OPEXPR => 3,
        TAG_FUNCEXPR => 4,
        TAG_BOOLEXPR => match native_ast::bool_kind(n.cast()) {
            0 => 5,
            1 => 6,
            _ => 7,
        },
        TAG_NULLTEST => 8,
        TAG_COERCE_VIA_IO => 9,
        TAG_CASE_EXPR => 10,
        TAG_COALESCE => 11,
        LAT_KEYS_TAG_MINMAX => 12,
        LAT_KEYS_TAG_ROW_CMP => 13,
        TAG_JSON_EXPR => 14,
        TAG_AGGREF => 15,
        TAG_FIELD_SELECT => 16,
        LAT_KEYS_TAG_NULLIF => 17,
        TAG_SCALAR_ARRAY_OP => 18,
        TAG_QUERY => 19,
        LAT_KEYS_TAG_RTE => 20,
        TAG_SUBPLAN => 21,
        TAG_PARAM => 22,
        TAG_PLACEHOLDER_VAR => 23,
        TAG_BOOL_TEST => 24,
        TAG_SUBLINK => 25,
        TAG_WINFUNC => 26,
        _ => 0,
    })
}
fn keys_rte(
    root: *mut sift_abi::HostPlannerInfo,
    q: *mut sift_abi::PgNode,
    rti: u32,
    map: &[u32],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let rte = copy_object(native::rte_ptr(root as *mut _, u64::from(rti))?)?;
    let rw = fields::rte((rte).cast());
    if rw[0] == u64::from(RTE_RELATION) || rw[0] == RTE_FUNCTION {
    } else if rw[0] == RTE_CTE {
        if (rw[2] & 2) != 0 {
            return Ok(ptr::null_mut());
        }
        raise_cte_level(rte, 2);
    } else if rw[0] == u64::from(RTE_SUBQUERY) {
        let sub = pg_fields::subquery(rte.cast());
        let rfl = native_ast::rte_flags(rte.cast())?;
        let is_lat = ((rfl >> 19) & 1) != 0;
        if sub.is_null() || (rw[2] & 1) != 0 || is_lat {
            return Ok(ptr::null_mut());
        }
        let qfl = fields::query((sub).cast())[7];
        if (qfl & 2) != 0
            || (qfl & 8) != 0
            || native_ast::volatile(sub.cast())? != 0
            || native::operand_bool(1, sub, 0, 0, ptr::null_mut())?
        {
            return Ok(ptr::null_mut());
        }
        native::operand(0, sub, 2, 1, ptr::null_mut())?;
    } else if rw[0] == RTE_VALUES {
        if native_ast::volatile((rw[5]) as *const _)? != 0 || native::operand_bool(1, rw[5], 0, 0, ptr::null_mut())? {
            return Ok(ptr::null_mut());
        }
    } else {
        return Ok(ptr::null_mut());
    }
    if rw[3] != 0 {
        let rparse = fields::planner((root).cast())[1];
        let rperms = u64_ptr::<c_void>(fields::query(crate::pg::u64_const::<sift_abi::PgNode>(rparse).cast())[2]);
        let perm = copy_object(list_nth(rperms.cast_const().cast(), (rw[3] as i32) - 1))?;
        let mut qperms = u64_ptr::<sift_abi::PgNode>(fields::query((q).cast())[2]);
        qperms = list_append(qperms.cast(), perm)?.cast();
        fd_set_ptr(q, FD_QUERY_RTEPERMINFOS, qperms);
        fd_set(rte, FD_RANGETBLENTRY_PERMINFOINDEX, list_len(qperms.cast_const().cast()) as u64);
    }
    fd_set_ptr(rte, FD_RANGETBLENTRY_SECURITYQUALS, ptr::null_mut::<sift_abi::PgNode>());
    let (fns, ok) = remap_columns_impl(u64_ptr(rw[4]), map)?;
    fd_set_ptr(rte, FD_RANGETBLENTRY_FUNCTIONS, fns);
    Ok(if ok { rte } else { ptr::null_mut() })
}
pub fn keys_query_build(
    root: *mut sift_abi::HostPlannerInfo,
    among: &[Rel<'_>],
    quals_in: *mut PgList,
    cols: PgListRef<'_, Node>,
    map: &[u32],
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut quals = list_copy(quals_in)?;
    let q = make_query_impl(ptr::null_mut(), 0, ptr::null_mut(), 0, ptr::null_mut())?;
    let mut rtable: *mut PgList = ptr::null_mut();
    let mut from: *mut PgList = ptr::null_mut();
    for rel in among {
        let rte = keys_rte(root, q, rel.relid(), map)?;
        if rte.is_null() {
            return Ok(ptr::null_mut());
        }
        rtable = list_append(rtable, rte)?;
        let rtr = planner::range_ref(list_len(rtable.cast()) as u32)?;
        from = list_append(from, rtr.cast())?;
        for clause in clauses(rel.baserestrictinfo()).filter_map(|filter| filter.clause()) {
            quals = list_append(quals, clause.as_ptr().cast())?;
        }
    }
    fd_set_ptr(q, FD_QUERY_RTABLE, rtable.cast::<c_void>());
    let mut conds: *mut PgList = ptr::null_mut();
    for item in unsafe { list_iter_ptr::<sift_abi::PgNode>((quals).cast()) } {
        let (r, ok) = remap_columns_impl(item, map)?;
        if ok {
            conds = list_append(conds, r)?;
        }
    }
    let qn = if conds.is_null() {
        ptr::null_mut()
    } else {
        u64_ptr::<sift_abi::PgNode>(native_ast::explicit(conds.cast())?)
    };
    let jt = native::operand_ptr(19, from, qn, 0, ptr::null_mut())?;
    fd_set_ptr(q, FD_QUERY_JOINTREE, jt);
    let mut tlist: *mut sift_abi::PgNode = ptr::null_mut();
    let mut dcl: *mut PgList = ptr::null_mut();
    for (i, cv) in cols.iter().enumerate() {
        let cv = cv.map_or(ptr::null_mut(), |n| n.as_ptr().cast::<sift_abi::PgNode>());
        let vv = pg_fields::var_info(cv.cast());
        let vno = (vv & 0xffff) as usize;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        let mapped = map.get(vno).copied().unwrap_or(0);
        let mv = native::var_ptr(
            u64::from(mapped),
            i64::from(vatt) as u64,
            pg_fields::var_type(cv.cast()),
            native_ast::typmod(cv.cast())?,
            pg_fields::var_collation(cv.cast()),
            0,
        )?;
        let nm = format!("sift_col{}", i + 1);
        let te = add_named_target(&mut tlist, mv, &nm)?;
        fd_set_ptr(q, FD_QUERY_TARGETLIST, tlist.cast::<c_void>());
        let sgc = sort_clause_impl(q, te)?;
        if sgc.is_null() {
            return Ok(ptr::null_mut());
        }
        dcl = list_append(dcl, sgc)?;
    }
    fd_set_ptr(q, FD_QUERY_DISTINCTCLAUSE, dcl.cast::<c_void>());
    Ok(q)
}
pub fn keys_order(
    q: *mut sift_abi::PgNode,
    cols: PgListRef<'_, Node>,
    ties: &[Tie],
    scan: *const sift_abi::PgNode,
) -> Result<(), SiftError> {
    if node_tag(scan) != TAG_INDEX_PATH {
        return Ok(());
    }
    let pw = native::path_info_raw(scan as *mut _)?;
    let ix = u64_ptr::<c_void>(pw[2]);
    let iclauses = u64_ptr::<c_void>(pw[6]);
    let sfw = native::make_raw(12, ix, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
    if sfw[0] == 0 {
        return Ok(());
    }
    let ix5 = native::index_facts_raw(ix)?;
    let nk = ix5[1] as usize;
    let (sopfs, revs, nfirsts, colls, ikeys) = unsafe {
        (
            guard::opt_slice(u64_ptr::<u32>(sfw[0]), nk),
            guard::opt_slice(u64_ptr::<bool>(sfw[1]), nk),
            guard::opt_slice(u64_ptr::<bool>(sfw[2]), nk),
            guard::opt_slice(u64_ptr::<u32>(ix5[5]), nk),
            index_opt_keys(ix5[7], nk),
        )
    };
    let dcl = pg_fields::distinct(q.cast());
    let mut scl = pg_fields::sort(q.cast()).cast::<c_void>();
    for c in 0..nk {
        let mut fixed = false;
        for elem in unsafe { list_iter_ptr::<sift_abi::PgNode>((iclauses).cast()) } {
            let icw = leaf::node_parts(3, elem)?;
            if icw[0] as usize != c || icw[1] != 0 {
                continue;
            }
            let iqs = u64_ptr::<c_void>(icw[2]);
            for item in unsafe { list_iter_ptr::<sift_abi::PgNode>((iqs).cast()) } {
                let cl = u64_ptr::<c_void>(native::restriction_raw(item)?[0]);
                let Some((a0, mut rhs, mut opno, _)) = opexpr_binary(cl.cast_const().cast()) else {
                    continue;
                };
                if !native::operand_bool(23, a0, c as u64, ix, ptr::null_mut())? {
                    if !native::operand_bool(23, rhs, c as u64, ix, ptr::null_mut())? {
                        continue;
                    }
                    rhs = a0;
                    opno = native_ast::commutator(u32::from(opno))? as u32;
                }
                if opno != 0
                    && native_ast::strategy(u32::from(opno), (u64::from(sopfs[c])) as u32)? as i32
                        == BTEQUAL_STRATEGY_NUMBER
                    && !native::operand_bool(2, rhs, 0, 0, ptr::null_mut())?
                    && !outer_refs_node_impl(rhs, 0)?
                    && unsafe { agg_node_alone(rhs.cast()) }
                {
                    fixed = true;
                    break;
                }
            }
            if fixed {
                break;
            }
        }
        if fixed {
            continue;
        }
        let mut probe: *mut sift_abi::PgNode = ptr::null_mut();
        for tie in ties {
            if node_tag(tie.key) == TAG_VAR
                && i32::from(((pg_fields::var_info(tie.key.cast()) >> 16) & 0xffff) as i16) == ikeys[c]
            {
                probe = tie.probe;
                break;
            }
        }
        if probe.is_null() || pg_fields::var_collation(probe.cast()) as u32 != colls[c] || revs[c] || nfirsts[c] {
            break;
        }
        let mut sgc: *mut sift_abi::PgNode = ptr::null_mut();
        for (col, dc) in cols.iter().zip(unsafe { list_iter_ptr::<sift_abi::PgNode>(dcl.cast()) }) {
            if let Some(col) = col
                && same_col(col.as_ptr().cast(), probe)?
            {
                sgc = dc;
                break;
            }
        }
        if sgc.is_null() {
            break;
        }
        let sortop = fields::sort_group((sgc).cast())[0] as u32;
        let pt = pg_fields::var_type(probe.cast());
        let lt_op = leaf::family_member(u64::from(sopfs[c]), pt, pt, BTLESS_STRATEGY_NUMBER as u64)? as u32;
        if sortop >= FIRST_NORMAL_OID || sortop != lt_op {
            break;
        }
        scl = native::change_ptr(scl, 7, sgc, 0)?.cast();
    }
    fd_set_ptr(q, FD_QUERY_SORTCLAUSE, scl);
    if !scl.is_null() {
        fd_set_ptr(q, FD_QUERY_GROUPCLAUSE, dcl);
        fd_set_ptr(q, FD_QUERY_DISTINCTCLAUSE, ptr::null_mut::<sift_abi::PgNode>());
    }
    Ok(())
}
pub fn key_cols_query_impl(
    sub: *const sift_abi::PgNode,
    cols: PgListRef<'_, Node>,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    mutate_key_cols(copy_object(sub)?, true, cols, 1)
}
pub fn key_cols_impl(n: *mut sift_abi::PgNode, cols: PgListRef<'_, Node>) -> Result<*mut sift_abi::PgNode, SiftError> {
    mutate_key_cols(n, false, cols, 0)
}
