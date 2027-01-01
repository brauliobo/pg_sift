use super::key_rels::{Expr, Rel, Root, clauses};
use super::lat_plan::Tie;
use super::native;
use super::safety::{agg_node_alone, outer_refs_node_impl};
use crate::abi::consts::{RTE_CTE, RTE_FUNCTION, RTE_RELATION, RTE_SUBQUERY, RTE_VALUES};
use crate::guard;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    MutAction, TAG_AGGREF, TAG_BOOL_TEST, TAG_BOOLEXPR, TAG_CASE_EXPR, TAG_COALESCE, TAG_COERCE_VIA_IO, TAG_CONST,
    TAG_FUNCEXPR, TAG_JSON_EXPR, TAG_NULLTEST, TAG_OPEXPR, TAG_PARAM, TAG_PLACEHOLDER_VAR, TAG_QUERY,
    TAG_SCALAR_ARRAY_OP, TAG_SUBLINK, TAG_SUBPLAN, TAG_VAR, TAG_WINFUNC, add_named_target, index_opt_keys, list_append,
    list_copy, list_len, list_nth, node_tag, opexpr_binary, own_column, remap_var, tree_mutate, u64_ptr,
};
use crate::pg::NodeOpt;
use crate::plan::bridge::ast_helpers::{make_query_impl, sort_clause_impl};
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::fields::{
    FD_QUERY_DISTINCTCLAUSE, FD_QUERY_GROUPCLAUSE, FD_QUERY_JOINTREE, FD_QUERY_RTABLE, FD_QUERY_RTEPERMINFOS,
    FD_QUERY_SORTCLAUSE, FD_QUERY_TARGETLIST,
};
use core::ffi::{CStr, c_void};
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, FIRST_NORMAL_OID};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{
    PgBox,
    borrow::{PgListRef, PgRef},
    exprs, planner, tree,
};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg as sys;
use sift_pg_sys::{Node, pg};
const LAT_KEYS_TAG_RTE: i32 = 25;
const LAT_KEYS_TAG_ROW_CMP: i32 = 26;
const LAT_KEYS_TAG_MINMAX: i32 = 27;
const LAT_KEYS_TAG_NULLIF: i32 = 29;
const TAG_FIELD_SELECT: i32 = 52;
fn same_col(a: PgRef<'_, pg::Var>, b: PgRef<'_, pg::Var>) -> bool {
    a.varno() == b.varno() && a.varattno() == b.varattno()
}
pub fn outer_cols_impl(query: PgRef<'_, pg::Query>) -> Result<PgListRef<'_, Node>, SiftError> {
    let mut cols = Vec::new();
    let invalid = tree::any_query_child(query, tree::QueryWalk::All, |expr| {
        tree::finds(Some(expr), false, &mut |node| {
            if node.tag() == pg::NodeTag::T_PlaceHolderVar {
                return Ok(Some(true));
            }
            let Some(var) = node.cast::<pg::Var>() else { return Ok(None) };
            if var.varlevelsup() != 0 {
                if var.varlevelsup() != 1 || var.varattno() <= 0 {
                    return Ok(Some(true));
                }
                if !cols.iter().any(|&col| same_col(var, col)) {
                    cols.push(var);
                }
            }
            Ok(Some(false))
        })
    })?;
    if invalid {
        return Ok(PgListRef::NIL);
    }
    let copies = cols.into_iter().map(|v| exprs::copy(v.node())).collect::<Result<Vec<_>, _>>()?;
    exprs::list_of(&copies)
}
pub fn outer_cols_match(cols: PgListRef<'_, Node>, ties: &[Tie<'_>]) -> bool {
    !cols.is_empty()
        && ties.iter().all(|tie| tie.probe.tag() == pg::NodeTag::T_Var)
        && cols
            .of::<pg::Var>()
            .all(|col| ties.iter().any(|tie| tie.probe.cast::<pg::Var>().is_some_and(|probe| same_col(probe, col))))
}
fn mutate_key_cols<'a>(
    node: PgRef<'a, Node>,
    is_query: bool,
    cols: PgListRef<'_, Node>,
    up: u32,
) -> Result<Expr<'a>, SiftError> {
    tree_mutate(Some(node), is_query, 0, |n| {
        let Some(current) = n else { return Err(SiftError::invariant("the mutator visits a node")) };
        if let Some(var) = current.cast::<pg::Var>()
            && var.varlevelsup() == up
            && let Some(i) =
                cols.iter().position(|col| col.and_then(PgRef::cast::<pg::Var>).is_some_and(|c| same_col(c, var)))
        {
            let mut own = PgBox::copy_of(var)?;
            remap_var(&mut own, Some(1), Some((i + 1) as i16), None);
            return Ok(MutAction::put(own));
        }
        Ok(MutAction::Recurse)
    })
}
pub fn lift_outer_cols_impl<'a>(
    sub: PgRef<'a, sys::Query>,
    map: &[u32],
) -> Result<Option<PgRef<'a, sys::Query>>, SiftError> {
    let mut ok = true;
    let q = tree_mutate(Some(exprs::copy(sub.node())?), true, 0, |part| {
        let Some(mut var) = own_column(part)? else {
            return Ok(MutAction::Recurse);
        };
        match var.varlevelsup {
            1 => {
                let mapped = map.get(var.varno as usize).copied().unwrap_or(0);
                ok &= mapped != 0;
                remap_var(&mut var, Some(mapped), None, None);
            }
            2 => remap_var(&mut var, None, None, Some(1)),
            level => {
                ok &= level == 0;
                remap_var(&mut var, None, None, None);
            }
        }
        Ok(MutAction::put(var))
    })?;
    Ok(if ok { q.and_then(PgRef::cast) } else { None })
}
pub fn subquery_rte_impl<'a>(
    sub: PgRef<'a, sys::Query>,
    name: &CStr,
    lateral: bool,
) -> Result<PgRef<'a, sys::RangeTblEntry>, SiftError> {
    let mut cols = PgListRef::NIL;
    for te in sub.target_list().of::<sys::TargetEntry>().filter(|te| !te.resjunk()) {
        let name = te.resname().unwrap_or(c"c");
        cols = list_append(cols, unsafe { PgRef::from_raw(native::string_ptr(name)?.cast()) })?;
    }
    unsafe {
        planner::live(native::make_ptr(
            8,
            2,
            sub.as_ptr(),
            u64::from(lateral),
            name.as_ptr(),
            cols.as_ptr(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
        )?)
    }
}
pub(super) fn remap_column<'a>(
    part: Expr<'a>,
    map: &[u32],
    valid: &mut bool,
) -> Result<Option<MutAction<'a>>, SiftError> {
    let Some(mut var) = own_column(part)? else { return Ok(None) };
    let mapped = map.get(var.varno as usize).copied().unwrap_or(0);
    *valid &= var.varlevelsup == 0 && mapped != 0;
    if !*valid {
        return Ok(Some(MutAction::Replace(part)));
    }
    remap_var(&mut var, Some(mapped), None, None);
    Ok(Some(MutAction::put(var)))
}

pub fn remap_columns_impl<'a>(node: Expr<'a>, map: &[u32]) -> Result<(Expr<'a>, bool), SiftError> {
    if node.is_none() {
        return Ok((None, true));
    }
    let mut ok = true;
    let out = tree_mutate(node, false, 0, |part| {
        if let Some(action) = remap_column(part, map, &mut ok)? {
            return Ok(action);
        }
        if let Some(param) = part.and_then(PgRef::cast::<sys::Param>) {
            if param.paramkind() == sys::ParamKind::PARAM_EXTERN {
                return Ok(MutAction::Replace(Some(exprs::copy(param.node())?)));
            }
            ok = false;
            return Ok(MutAction::Replace(part));
        }
        if part.is_some_and(|n| matches!(n.tag(), sys::NodeTag::T_SubPlan | sys::NodeTag::T_PlaceHolderVar)) {
            ok = false;
        }
        Ok(MutAction::Recurse)
    })?;
    Ok((out, ok))
}
pub fn gated_probe_impl<'a>(expr: PgRef<'a, Node>, gates: PgListRef<'_, Node>) -> Result<PgRef<'a, Node>, SiftError> {
    let probe = expr.as_ptr().cast::<PgNode>().cast_const();
    let cond = u64_ptr::<PgNode>(native_ast::explicit(gates.as_ptr().cast())?);
    let res = exprs::copy(expr)?;
    let ty = native_ast::expr_type(probe.cast())?;
    let tm = native_ast::typmod(probe.cast())?;
    let coll = native_ast::collation(probe.cast())?;
    let def = native::operand_ptr(16, ty, tm, coll, ptr::null_mut())?;
    unsafe { planner::live(native::make_ptr(8, 0, cond, res.as_ptr(), ty, coll, def, 0, ptr::null_mut())?) }
}
pub fn classify_expr_kind(n: NodeOpt<'_>) -> Result<u64, SiftError> {
    if n.is_none() {
        return Ok(0);
    }
    Ok(match node_tag(crate::pg::planner_node(&n.as_ptr())) {
        TAG_VAR => 1,
        TAG_CONST => 2,
        TAG_OPEXPR => 3,
        TAG_FUNCEXPR => 4,
        TAG_BOOLEXPR => match native_ast::bool_kind(n.as_ptr().cast()) {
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
fn keys_rte<'a>(
    planner: Root<'a>,
    query: PgRef<'_, sys::Query>,
    rti: u32,
    map: &[u32],
) -> Result<Option<PgRef<'a, sys::RangeTblEntry>>, SiftError> {
    let q = query.as_ptr().cast::<PgNode>();
    let root = planner.as_ptr();
    let entry = planner.rte(rti).ok_or_else(|| SiftError::invariant("the planner has no such entry"))?;
    let mut own = PgBox::copy_of(entry)?;
    let rte = ptr::from_mut(&mut *own).cast::<PgNode>();
    let rw = fields::rte((rte).cast());
    if rw[0] == u64::from(RTE_RELATION) || rw[0] == RTE_FUNCTION {
    } else if rw[0] == RTE_CTE {
        if (rw[2] & 2) != 0 {
            return Ok(None);
        }
        own.ctelevelsup += 2;
    } else if rw[0] == u64::from(RTE_SUBQUERY) {
        let sub = pg_fields::subquery(rte.cast());
        let rfl = native_ast::rte_flags(rte.cast())?;
        let is_lat = ((rfl >> 19) & 1) != 0;
        if sub.is_null() || (rw[2] & 1) != 0 || is_lat {
            return Ok(None);
        }
        let qfl = fields::query((sub).cast())[7];
        if (qfl & 2) != 0
            || (qfl & 8) != 0
            || native_ast::volatile(sub.cast())? != 0
            || native::operand_bool(1, sub, 0, 0, ptr::null_mut())?
        {
            return Ok(None);
        }
        native::operand(0, sub, 2, 1, ptr::null_mut())?;
    } else if rw[0] == RTE_VALUES {
        if native_ast::volatile((rw[5]) as *const _)? != 0 || native::operand_bool(1, rw[5], 0, 0, ptr::null_mut())? {
            return Ok(None);
        }
    } else {
        return Ok(None);
    }
    if rw[3] != 0 {
        let rparse = fields::planner((root).cast())[1];
        let rperms = u64_ptr::<c_void>(fields::query(crate::pg::u64_const::<PgNode>(rparse).cast())[2]);
        let perm = crate::plan::host::pg::ast_copy(
            list_nth(crate::pg::planner_list(&rperms.cast()), (rw[3] as i32) - 1).as_ptr().cast::<sift_abi::PgNode>(),
        )?;
        let mut qperms = u64_ptr::<PgNode>(fields::query((q).cast())[2]);
        qperms = crate::plan::host::pg::append(qperms, perm)?;
        fd_set_ptr(q, FD_QUERY_RTEPERMINFOS, qperms);
        own.perminfoindex = list_len(crate::pg::planner_node(&qperms.cast())) as u32;
    }
    own.securityQuals = ptr::null_mut();
    let (fns, ok) = remap_columns_impl(entry.functions().node(), map)?;
    own.functions = fns.as_ptr().cast();
    Ok(if ok { Some(own.share()) } else { None })
}
pub fn keys_query_build<'a>(
    root: Root<'a>,
    among: &[Rel<'_>],
    quals_in: PgListRef<'_, Node>,
    cols: PgListRef<'_, Node>,
    map: &[u32],
) -> Result<Option<PgRef<'a, sift_pg_sys::pg::Query>>, SiftError> {
    let mut quals = list_copy(quals_in)?;
    let q = make_query_impl(
        sift_pg_base::pg::borrow::PgListRef::NIL,
        0,
        None,
        0,
        sift_pg_base::pg::borrow::PgListRef::NIL,
    )?;
    let query = q;
    let mut rtable = PgListRef::NIL;
    let mut from = PgListRef::NIL;
    for rel in among {
        let rte = keys_rte(root, query, rel.relid(), map)?;
        if rte.is_none() {
            return Ok(None);
        }
        rtable = list_append(rtable, rte.map(PgRef::node))?;
        let rtr = planner::range_ref(rtable.len() as u32)?;
        from = list_append(from, unsafe { PgRef::from_raw(rtr.cast()) })?;
        for clause in clauses(rel.baserestrictinfo()).filter_map(|filter| filter.clause()) {
            quals = list_append(quals, Some(clause))?;
        }
    }
    fd_set_ptr(q.as_ptr().cast(), FD_QUERY_RTABLE, rtable.as_ptr().cast::<c_void>());
    let mut conds = PgListRef::NIL;
    for item in quals.iter() {
        let (r, ok) = remap_columns_impl(item, map)?;
        if ok {
            conds = list_append(conds, r)?;
        }
    }
    let qn = if conds.is_empty() {
        ptr::null_mut()
    } else {
        u64_ptr::<PgNode>(native_ast::explicit(conds.as_ptr().cast())?)
    };
    let jt = native::operand_ptr(19, from.as_ptr(), qn, 0, ptr::null_mut())?;
    fd_set_ptr(q.as_ptr().cast(), FD_QUERY_JOINTREE, jt);
    let mut tlist = PgListRef::NIL;
    let mut dcl = PgListRef::NIL;
    for (i, cv) in cols.iter().enumerate() {
        let cv = cv.map_or(ptr::null_mut(), |n| n.as_ptr().cast::<PgNode>());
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
        let te = add_named_target(&mut tlist, unsafe { PgRef::from_raw(mv.cast()) }, &nm)?;
        fd_set_ptr(q.as_ptr().cast(), FD_QUERY_TARGETLIST, tlist.as_ptr().cast::<c_void>());
        let sgc = sort_clause_impl(q, crate::pg::opt_abi(Some(te)))?;
        if sgc.is_none() {
            return Ok(None);
        }
        dcl = list_append(dcl, crate::pg::tagged(sgc))?;
    }
    fd_set_ptr(q.as_ptr().cast(), FD_QUERY_DISTINCTCLAUSE, dcl.as_ptr().cast::<c_void>());
    Ok(Some(query))
}
pub fn keys_order(
    query: PgRef<'_, sys::Query>,
    cols: PgListRef<'_, Node>,
    ties: &[Tie<'_>],
    scan: Option<PgRef<'_, sys::Path>>,
) -> Result<(), SiftError> {
    let q = query.as_ptr().cast::<PgNode>();
    let Some(scan) = scan.and_then(PgRef::cast::<sys::IndexPath>) else {
        return Ok(());
    };
    let pw = native::path_info_raw(scan.as_ptr().cast())?;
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
        for elem in crate::plan::host::client::list_ptrs(iclauses.cast()) {
            let icw = leaf::node_parts(3, unsafe { sift_pg_base::pg::planner::live(elem)? })?;
            if icw[0] as usize != c || icw[1] != 0 {
                continue;
            }
            let iqs = unsafe { PgListRef::<Node>::from_raw(u64_ptr(icw[2])) };
            for item in iqs.of::<sift_pg_sys::pg::RestrictInfo>() {
                let Some((a0, rhs, mut opno, _)) = opexpr_binary(item.clause()) else {
                    continue;
                };
                let (a0, mut rhs) = (a0.as_ptr().cast(), rhs.as_ptr().cast());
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
                    && !outer_refs_node_impl(crate::pg::planner_node(&rhs), 0)?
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
        let Some(probe) = ties
            .iter()
            .find(|tie| tie.key.cast::<pg::Var>().is_some_and(|var| i32::from(var.varattno()) == ikeys[c]))
            .and_then(|tie| tie.probe.cast::<pg::Var>())
        else {
            break;
        };
        if probe.varcollid() != colls[c] || revs[c] || nfirsts[c] {
            break;
        }
        let mut sgc: *mut PgNode = ptr::null_mut();
        for (col, dc) in cols.iter().zip(crate::plan::host::client::list_ptrs(dcl.cast())) {
            if let Some(col) = col.and_then(PgRef::cast::<pg::Var>)
                && same_col(col, probe)
            {
                sgc = dc;
                break;
            }
        }
        if sgc.is_null() {
            break;
        }
        let sortop = fields::sort_group((sgc).cast())[0] as u32;
        let pt = u64::from(probe.vartype());
        let lt_op = leaf::family_member(u64::from(sopfs[c]), pt, pt, BTLESS_STRATEGY_NUMBER as u64)? as u32;
        if sortop >= FIRST_NORMAL_OID || sortop != lt_op {
            break;
        }
        scl = native::change_ptr(scl, 7, sgc, 0)?.cast();
    }
    fd_set_ptr(q, FD_QUERY_SORTCLAUSE, scl);
    if !scl.is_null() {
        fd_set_ptr(q, FD_QUERY_GROUPCLAUSE, dcl);
        fd_set_ptr(q, FD_QUERY_DISTINCTCLAUSE, ptr::null_mut::<PgNode>());
    }
    Ok(())
}
pub fn key_cols_query_impl<'a>(
    sub: PgRef<'a, pg::Query>,
    cols: PgListRef<'_, Node>,
) -> Result<PgRef<'a, sys::Query>, SiftError> {
    mutate_key_cols(exprs::copy(sub.node())?, true, cols, 1)?
        .and_then(PgRef::cast)
        .ok_or_else(|| SiftError::invariant("query mutation returns a query"))
}
pub fn key_cols_impl<'a>(n: PgRef<'a, Node>, cols: PgListRef<'_, Node>) -> Result<Expr<'a>, SiftError> {
    mutate_key_cols(n, false, cols, 0)
}
