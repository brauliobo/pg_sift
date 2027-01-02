use super::key_rels::{Expr, Rel, Root};
use super::lat_keys::{
    key_cols_impl, key_cols_query_impl, lift_outer_cols_impl, remap_columns_impl, subquery_rte_impl,
};
use super::lat_memo::{CSiftAggLatLevels, lat_levels_query, lat_levels_walk};
use super::native;
use crate::abi::consts::TIDOID;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_CONST, TAG_VAR, add_named_target, index_opt_keys, list_append, list_concat, list_copy, node_tag, own_column,
    pg_globals, remap_var, set_join_quals, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::abi::join::CSiftAggLateralDim;
use crate::plan::bridge::ast_helpers::{make_query_impl, single_rel_query_impl, sort_clause_impl};
use crate::plan::consts::{
    INTEGER_BTREE_FAM_OID_WORD as INTEGER_BTREE_FAM_OID, SELF_ITEM_PTR_ATTNO_LONG as SELF_ITEM_PTR_ATTNO,
};

use crate::plan::join::pg::u64_p;
use crate::plan::node::ca::register_dim;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BTGREATER_STRATEGY_NUMBER, BTLESSEQUAL_STRATEGY_NUMBER, INT8OID};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_sys::pg as sys;

use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef, PgSet},
    exprs, planner,
};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::pg::{IndexOptInfo, Node, Query};

#[derive(Clone, Copy, Debug)]
pub struct Tie<'a> {
    pub key: PgRef<'a, Node>,
    pub probe: PgRef<'a, Node>,
    pub collation: u32,
    pub operator: u32,
    pub null_safe: bool,
}
#[derive(Debug)]
pub struct Ties<'a> {
    pub keys: Vec<Tie<'a>>,
    pub rest: PgListRef<'a, Node>,
    pub gates: PgListRef<'a, Node>,
    pub gate_quals: Vec<PgRef<'a, Node>>,
}
impl Default for Ties<'_> {
    fn default() -> Self {
        Self { keys: Vec::new(), rest: PgListRef::NIL, gates: PgListRef::NIL, gate_quals: Vec::new() }
    }
}
pub fn count_of(n: Expr<'_>) -> Result<i64, SiftError> {
    let Some(n) = n else {
        return Ok(-1);
    };
    let c = native::expression_ptr(n.as_ptr().cast(), 2, 0)?;
    if c.is_null() || node_tag(planner_node(&c)) != TAG_CONST {
        return Ok(-1);
    }
    let kv = pg_fields::const_info(planner_node(&c.cast()));
    if (kv >> 32) != 0 || kv as u32 != INT8OID {
        return Ok(-1);
    }
    Ok(pg_fields::const_int(planner_node(&c.cast())) as i64)
}
pub fn needed_column(attrs: PgSet<'_>, attno: i16, fl_low: i32) -> bool {
    attrs.contains((i32::from(attno) - fl_low) as u32) || attrs.contains((-fl_low) as u32)
}
fn visible_outputs<'a>(
    attrs: PgSet<'_>,
    targets: PgListRef<'a, sys::Node>,
    fl_low: i32,
) -> Result<(PgListRef<'a, sys::Node>, PgListRef<'a, sys::Node>), SiftError> {
    let mut visible = Vec::new();
    let mut junk = Vec::new();
    for target in targets.of::<sys::TargetEntry>() {
        if target.resjunk() {
            junk.push(target.node());
        } else {
            if target.ressortgroupref() == 0 && !needed_column(attrs, target.resno(), fl_low) {
                let te = target.as_ptr().cast::<PgNode>();
                let ex = pg_fields::target_expr(planner_node(&te.cast())).as_ptr();
                let nul = native::operand_ptr(
                    16,
                    native_ast::expr_type(ex.cast_const())?,
                    native_ast::typmod(ex.cast_const())?,
                    native_ast::collation(ex.cast_const())?,
                    ptr::null_mut(),
                )?;
                set_fields!(te, TargetEntry, expr = nul.cast());
            }
            visible.push(target.node());
        }
    }
    Ok((exprs::list_of(&visible)?, exprs::list_of(&junk)?))
}
pub fn scan_of(mut path: PgRef<'_, sys::Path>) -> Option<PgRef<'_, sys::Path>> {
    loop {
        path = if let Some(limit) = path.cast::<sys::LimitPath>() {
            limit.subpath()?
        } else if let Some(projection) = path.cast::<sys::ProjectionPath>() {
            projection.subpath()?
        } else {
            return Some(path);
        };
    }
}
pub fn native_scan(lateral: Rel<'_>) -> Result<Option<PgRef<'_, sys::Path>>, SiftError> {
    let subroot = lateral.subroot().ok_or_else(|| SiftError::invariant("missing lateral planner"))?;
    let mut best: Option<PgRef<'_, sys::Path>> = None;
    let paths = planner::final_paths(subroot)?;
    for path in paths.of::<sys::Path>() {
        if best.is_none_or(|p| path.total_cost() < p.total_cost()) {
            best = Some(path);
        }
    }
    Ok(best.and_then(scan_of))
}
fn add_sort_clause<'a>(
    q: PgRef<'_, Query>,
    te: PgRef<'a, sys::TargetEntry>,
    out: &mut PgListRef<'a, sys::Node>,
) -> Result<bool, SiftError> {
    let Some(sgc) = sort_clause_impl(q, opt_abi(Some(te)))? else { return Ok(false) };
    *out = list_append(*out, crate::pg::tagged(Some(sgc)))?;
    Ok(true)
}
pub fn init_dim_query<'a>(
    attrs: PgSet<'_>,
    sub: PgRef<'a, Query>,
    t: &Ties<'_>,
    fl_low: i32,
) -> Result<
    (PgBox<'a, Query>, PgListRef<'a, sys::Node>, PgListRef<'a, sys::Node>, Vec<PgRef<'a, sys::TargetEntry>>),
    SiftError,
> {
    let mut query = PgBox::copy_of(sub)?;
    let (vis, junk) = visible_outputs(attrs, unsafe { PgListRef::from_raw(query.targetList) }, fl_low)?;
    let mut tl = vis;
    let rq = if t.rest.is_empty() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(native_ast::explicit(crate::plan::pb::pg_copy_ref(t.rest.node())?.as_ptr().cast())?)
    };
    set_join_quals(query.view(), unsafe { PgRef::from_raw(rq.cast()) })?;
    query.limitCount = ptr::null_mut();
    let mut keys = Vec::with_capacity(t.keys.len());
    for (i, tie) in t.keys.iter().enumerate() {
        keys.push(add_named_target(&mut tl, Some(exprs::copy(tie.key)?), &format!("sift_key{}", i + 1))?);
    }
    query.targetList = tl.as_ptr();
    Ok((query, tl, junk, keys))
}
fn make_tid_te<'a>() -> Result<PgRef<'a, sys::TargetEntry>, SiftError> {
    let tid_v = native::var_ptr(1, SELF_ITEM_PTR_ATTNO as u64, u64::from(TIDOID), -1i32 as i64 as u64, 0, 0)?;
    unsafe { planner::live(native::state_ptr(tid_v, 8, 0, c"sift_tid".as_ptr() as *mut PgNode, 1)?) }
}
pub fn dimension_query<'a>(
    attrs: PgSet<'_>,
    sub: PgRef<'a, Query>,
    t: &Ties<'_>,
    unique: bool,
    ix: Option<PgRef<'_, IndexOptInfo>>,
    fl_low: i32,
) -> Result<Option<PgRef<'a, Query>>, SiftError> {
    let (mut query, mut tl, junk, keys) = init_dim_query(attrs, sub, t, fl_low)?;
    let q = ptr::from_mut(&mut *query).cast::<PgNode>();
    if unique {
        query.sortClause = ptr::null_mut();
    } else {
        tl = list_concat(tl, junk)?;
        query.targetList = tl.as_ptr();
        let mut order = PgListRef::NIL;
        if let Some(ix) = ix {
            let ix5 = native::index_facts_raw(ix.as_ptr())?;
            let nk = ix5[1] as usize;
            let iks = unsafe { index_opt_keys(ix5[7], nk) };
            let r1 = pg_fields::rte(planner_node(&q.cast()), 1).as_ptr();
            let relid = pg_fields::relid(planner_node(&r1.cast()));
            for &ik in iks {
                let ik16 = ik as i16;
                let mut found: *mut PgNode = ptr::null_mut();
                for o in crate::plan::host::client::list_ptrs(tl.as_ptr().cast()) {
                    let ex = pg_fields::target_expr(planner_node(&o.cast())).as_ptr().cast::<PgNode>();
                    if node_tag(planner_node(&ex)) == TAG_VAR {
                        let vv = pg_fields::var_info(planner_node(&ex.cast()));
                        if ((vv >> 16) & 0xffff) as i16 == ik16 && ((vv >> 32) & 0xffff) == 0 {
                            found = o;
                            break;
                        }
                    }
                }
                if found.is_null() {
                    let aw = native::atttype_raw(relid, i64::from(ik16) as u64)?;
                    let mv = native::var_ptr(1, i64::from(ik16) as u64, aw[0], aw[1], aw[2], 0)?;
                    found = native::state_ptr(mv, 8, 0, c"sift_order".as_ptr() as *mut PgNode, 1)?;
                    tl = list_append(tl, unsafe { PgRef::from_raw(found.cast()) })?;
                    query.targetList = tl.as_ptr();
                }
                if !add_sort_clause(query.view(), unsafe { planner::live(found)? }, &mut order)? {
                    return Ok(None);
                }
            }
            let dcl = native::operand_ptr(6, order.as_ptr(), keys.len() as u64, 0, ptr::null_mut())?;
            query.distinctClause = dcl.cast();
            query.sortClause = order.as_ptr();
        } else {
            let tid = make_tid_te()?;
            tl = list_append(tl, Some(tid.node()))?;
            query.targetList = tl.as_ptr();
            for &key in &keys {
                if !add_sort_clause(query.view(), key, &mut order)? {
                    return Ok(None);
                }
            }
            query.distinctClause = list_copy(order)?.as_ptr();
            let mut sc = list_concat(order, query.view().sort_clause())?;
            if !add_sort_clause(query.view(), tid, &mut sc)? {
                return Ok(None);
            }
            query.sortClause = sc.as_ptr();
        }
        query.hasDistinctOn = true;
    }
    for (i, te) in crate::plan::host::client::list_ptrs(tl.as_ptr().cast()).enumerate() {
        set_fields!(te, TargetEntry, resno = (i + 1) as i16);
    }
    Ok(Some(query.share()))
}
pub fn ranked_query<'a>(
    attrs: PgSet<'_>,
    sub: PgRef<'a, Query>,
    t: &Ties<'_>,
    from: i64,
    to: i64,
    r: &mut CSiftAggLatLevels,
    fl_low: i32,
) -> Result<Option<PgRef<'a, Query>>, SiftError> {
    let (mut query, tl, junk, keys) = init_dim_query(attrs, sub, t, fl_low)?;
    let inn = ptr::from_mut(&mut *query).cast::<PgNode>();
    query.limitOffset = ptr::null_mut();
    lat_levels_query(query.view(), r)?;
    for target in sub.target_list().of::<sys::TargetEntry>().filter(|target| target.resjunk()) {
        lat_levels_walk(target.expr(), r)?;
    }
    let wfw = native::make_raw(8, 3, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
    let wc = u64_ptr::<c_void>(wfw[0]);
    let rank = u64_ptr::<c_void>(wfw[1]);
    let tid = make_tid_te()?;
    let r_te = native::state_ptr(rank.cast(), 8, 0, c"sift_rank".as_ptr() as *mut PgNode, 0)?;
    let mut in_tl = list_append(tl, unsafe { PgRef::from_raw(r_te.cast()) })?;
    in_tl = list_append(list_concat(in_tl, junk)?, Some(tid.node()))?;
    query.targetList = in_tl.as_ptr();
    let mut part = PgListRef::NIL;
    for key in keys {
        if !add_sort_clause(query.view(), key, &mut part)? {
            return Ok(None);
        }
    }
    let mut ord = list_copy(query.view().sort_clause())?;
    if !add_sort_clause(query.view(), tid, &mut ord)? {
        return Ok(None);
    }
    let wc2 = crate::pg::node_ptr(
        native::make_raw(8, 3, part.as_ptr(), ord.as_ptr(), 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[0],
    );
    let _ = wc;
    native::make(
        6,
        inn,
        11,
        list_append(PgListRef::NIL, unsafe { PgRef::from_raw(wc2.cast()) })?.as_ptr(),
        1,
        0,
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )?;
    query.sortClause = ptr::null_mut();
    let inn = query.into_raw().cast::<PgNode>();
    let mut cols = PgListRef::NIL;
    let mut tlist = PgListRef::NIL;
    for (i, te) in crate::plan::host::client::list_ptrs(in_tl.as_ptr().cast()).enumerate() {
        set_fields!(te, TargetEntry, resno = (i + 1) as i16);
        if (pg_fields::target_info(planner_node(&te.cast())) & 1) == 0 {
            let rn = native::make_ptr(7, te, 2, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let cn = if rn.is_null() { c"c" } else { unsafe { core::ffi::CStr::from_ptr(rn.cast()) } };
            cols = list_append(cols, unsafe { PgRef::from_raw(native::string_ptr(cn)?.cast()) })?;
            if pg_fields::target_expr(planner_node(&te.cast())).as_ptr().cast::<PgNode>() != rank.cast() {
                let v = native::operand_ptr(20, 1, te, 0, ptr::null_mut())?;
                crate::plan::bridge::pg::tlist_add(&mut tlist, u64_p(v), unsafe { PgRef::from_raw(rn) }, false)?;
            }
        }
    }
    let rte = native::make_ptr(
        8,
        2,
        inn,
        0,
        c"sift_ranked".as_ptr() as *mut PgNode,
        cols.as_ptr(),
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )?;
    let rv = native::var_ptr(1, (tlist.len() + 1) as u64, u64::from(INT8OID), -1i32 as i64 as u64, 0, 0)?;
    let gt_op = leaf::family_member(
        INTEGER_BTREE_FAM_OID,
        u64::from(INT8OID),
        u64::from(INT8OID),
        BTGREATER_STRATEGY_NUMBER as u64,
    )?;
    let le_op = leaf::family_member(
        INTEGER_BTREE_FAM_OID,
        u64::from(INT8OID),
        u64::from(INT8OID),
        BTLESSEQUAL_STRATEGY_NUMBER as u64,
    )?;
    let c_from = native::constant_ptr(u64::from(INT8OID), -1i32 as i64 as u64, 0, 8, from as u64, 0, 1)?;
    let c_to = native::constant_ptr(u64::from(INT8OID), -1i32 as i64 as u64, 0, 8, to as u64, 0, 1)?;
    let b1 = native::operand_ptr(21, gt_op, 16, crate::plan::host::pg::ast_copy(rv)?, c_from as *mut _)?;
    let b2 = native::operand_ptr(21, le_op, 16, crate::plan::host::pg::ast_copy(rv)?, c_to as *mut _)?;
    let qual = u64_ptr::<PgNode>(native_ast::conjunction(b1.cast(), b2.cast())?);
    let ranked =
        single_rel_query_impl(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(rte) }, None, u64_p(qual), tlist)?;
    // SAFETY: the builder made this query in the planner context.
    Ok(Some(ranked))
}
pub fn keyed_query<'a>(
    attrs: PgSet<'_>,
    sub: PgRef<'a, Query>,
    keys: PgRef<'_, Query>,
    t: &Ties<'_>,
    cols: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>,
    fl_low: i32,
) -> Result<PgRef<'a, Query>, SiftError> {
    let s = key_cols_query_impl(sub, cols)?;
    let rtes = native::expression_ptr(
        subquery_rte_impl(keys, c"sift_keys", false)?.as_ptr().cast(),
        13,
        subquery_rte_impl(s, c"sift_probe", true)?.as_ptr(),
    )?;
    let from = native::expression_ptr(planner::range_ref(1)?.cast(), 13, planner::range_ref(2)?)?;
    let q = make_query_impl(
        unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(rtes.cast()) },
        0,
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(from) },
        0,
        sift_pg_base::pg::borrow::PgListRef::NIL,
    )?;
    let mut tl = PgListRef::NIL;
    let stl = s.target_list().as_ptr();
    for te in crate::plan::host::client::list_ptrs(stl.cast()) {
        let meta = pg_fields::target_info(planner_node(&te.cast()));
        if (meta & 1) == 0 {
            let resno = ((meta >> 33) & 0xffff) as i16;
            let ex = if needed_column(attrs, resno, fl_low) {
                native::operand_ptr(20, 2, te, 0, ptr::null_mut())?
            } else {
                let oe = pg_fields::target_expr(planner_node(&te.cast())).as_ptr();
                native::operand_ptr(
                    16,
                    native_ast::expr_type(oe.cast_const())?,
                    native_ast::typmod(oe.cast_const())?,
                    native_ast::collation(oe.cast_const())?,
                    ptr::null_mut(),
                )?
            };
            let rn = child!(&te, TargetEntry, resname).as_ptr();
            crate::plan::bridge::pg::tlist_add(&mut tl, u64_p(ex), unsafe { PgRef::from_raw(rn.cast()) }, false)?;
        }
    }
    for (i, tie) in t.keys.iter().enumerate() {
        add_named_target(&mut tl, key_cols_impl(tie.probe, cols)?, &format!("sift_key{}", i + 1))?;
    }
    set_fields!(q.as_ptr().cast(), Query, targetList = tl.as_ptr().cast());
    Ok(q)
}
pub fn dimension_rel<'a>(
    root: Root<'a>,
    lateral: super::key_rels::Rel<'_>,
    relid: u32,
    sub: super::key_rels::Root<'_>,
    t: &Ties<'_>,
    attrs: sift_pg_base::pg::borrow::PgSet<'_>,
    map: Option<&[u32]>,
    out: &mut CSiftAggLateralDim,
    fl_low: i32,
) -> Result<Option<Rel<'a>>, SiftError> {
    if needed_column(attrs, 0, fl_low) {
        return Ok(None);
    }
    let ptl =
        u64_ptr::<c_void>(native::make_raw(11, sub.as_ptr(), 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[2]);
    let mut nvis = 0i32;
    for item in crate::plan::host::client::list_ptrs(ptl.cast()) {
        if (pg_fields::target_info(planner_node(&item.cast())) & 1) == 0 {
            nvis += 1;
        }
    }
    let target = planner::empty_target()?;
    // SAFETY: every column is a new node.
    let add_column = |column| planner::add_to_target(target, unsafe { planner::live(column)? });
    for expr in lateral.reltarget().into_iter().flat_map(|target| target.exprs().iter().flatten()) {
        let Some(mut column) = own_column(Some(expr))?.filter(|column| column.varattno > 0) else {
            return Ok(None);
        };
        remap_var(&mut column, Some(relid), None, None);
        add_column(column.into_raw().cast())?;
    }
    out.nkeys = t.keys.len() as i32;
    for (k, tie) in t.keys.iter().take(8).enumerate() {
        let attno = (nvis - out.nkeys + (k as i32) + 1) as i16;
        let kte = native::expression_ptr(ptl.cast(), 15, i64::from(attno) as u64)?;
        if kte.is_null() {
            return Ok(None);
        }
        let kex = pg_fields::target_expr(planner_node(&kte.cast())).as_ptr();
        let ktype = native_ast::expr_type(kex.cast_const())? as u32;
        let col = native::var_ptr(
            u64::from(relid),
            i64::from(attno) as u64,
            u64::from(ktype),
            native_ast::typmod(kex.cast_const())?,
            native_ast::collation(kex.cast_const())?,
            0,
        )?;
        add_column(col)?;
        out.key[k] = col.cast_const().cast();
        out.probe[k] = tie.probe.as_ptr().cast();
        out.coll[k] = tie.collation;
        out.op[k] = tie.operator;
        out.null_safe[k] = tie.null_safe;
        let orig_kt = exprs::type_of(Some(tie.key))?;
        if ktype != orig_kt {
            let eq = native::type_cache_raw(u64::from(ktype))?[5] as u32;
            out.op[k] = eq;
            if eq == 0 {
                return Ok(None);
            }
        }
    }
    let dim = crate::ile::pg::make_subquery_dim_rel(root, lateral, relid, target, sub)?;
    let mut qok = true;
    for restriction in lateral.baserestrictinfo().of::<sift_pg_sys::pg::RestrictInfo>() {
        let ri = restriction.as_ptr().cast::<PgNode>();
        let c = if let Some(map) = map {
            let (rem, ok) = remap_columns_impl(restriction.clause(), map)?;
            qok &= ok;
            native::make_ptr(8, 8, ri, rem.as_ptr(), 0, 0, ptr::null_mut(), 0, ptr::null_mut())?
        } else {
            ri
        };
        leaf::append_restriction(dim.as_ptr().cast(), c)?;
    }
    Ok(qok.then_some(dim))
}
pub fn attach_dim_path(dim: Rel<'_>, subpath: PgRef<'_, sys::Path>) -> Result<(), SiftError> {
    let tot = subpath.total_cost() + pg_globals()?.cpu_tuple_cost * subpath.rows();
    leaf::subquery_path(dim.as_ptr().cast(), subpath.as_ptr().cast(), tot)?;
    Ok(())
}
pub fn ungated_sub<'a>(
    sub: PgRef<'a, Query>,
    t: &Ties<'_>,
    attrs: PgSet<'_>,
    map: Option<&[u32]>,
    fl_low: i32,
) -> Result<Option<PgRef<'a, Query>>, SiftError> {
    let mut query = PgBox::copy_of(sub)?;
    let conjs = u64_ptr::<c_void>(native_ast::implicit((native_ast::quals(sub.as_ptr().cast())) as *const _)?);
    let mut quals = PgListRef::NIL;
    for ql in crate::plan::host::client::list_ptrs(conjs.cast()) {
        if !t.gate_quals.iter().any(|gate| gate.as_ptr().cast() == ql) {
            quals = list_append(quals, Some(exprs::copy(unsafe { planner::live(ql)? })?))?;
        }
    }
    let qn = u64_ptr::<PgNode>(native_ast::explicit(quals.as_ptr().cast())?);
    set_join_quals(query.view(), unsafe { PgRef::from_raw(qn.cast()) })?;
    let (vis, junk) = visible_outputs(attrs, query.view().target_list(), fl_low)?;
    query.targetList = list_concat(vis, junk)?.as_ptr();
    let query = query.share();
    map.map_or(Ok(Some(query)), |map| lift_outer_cols_impl(query, map))
}
#[derive(Debug)]
pub struct DimSup<'a> {
    pub sub: PgRef<'a, Query>,
    pub t: &'a Ties<'a>,
    pub ix: Option<PgRef<'a, IndexOptInfo>>,
    pub unique: bool,
    pub fl_low: i32,
}
#[derive(Debug)]
pub struct KeyedSup<'a> {
    pub sub: PgRef<'a, Query>,
    pub map: Option<&'a [u32]>,
    pub keys: PgRef<'a, Query>,
    pub t: &'a Ties<'a>,
    pub cols: PgListRef<'a, Node>,
    pub fl_low: i32,
}
pub unsafe extern "C" fn dim_sup_cb(attrs: *const PgNode, arg: *mut PgNode) -> *mut PgNode {
    ile_pg_entry!(ptr::null_mut(), {
        let (c, attrs) = unsafe { (&*arg.cast::<DimSup<'_>>(), PgSet::from_raw(attrs.cast())) };
        let Some(dq) = dimension_query(attrs, c.sub, c.t, c.unique, c.ix, c.fl_low)? else {
            return Ok(ptr::null_mut());
        };
        let mut r = CSiftAggLatLevels::default();
        lat_levels_query(dq, &mut r)?;
        Ok(if !r.up1 && !r.up2 && !r.deeper { dq.as_ptr().cast() } else { ptr::null_mut() })
    })
}
pub unsafe extern "C" fn keyed_sup_cb(attrs: *const PgNode, arg: *mut PgNode) -> *mut PgNode {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: `keyed_sup_cb` is invoked with `&KeyedSup` holding a live `cols` PG list.
        let (c, attrs) = unsafe { (&*arg.cast::<KeyedSup<'_>>(), PgSet::from_raw(attrs.cast())) };
        let Some(sub) = ungated_sub(c.sub, c.t, attrs, c.map, c.fl_low)? else {
            return Ok(ptr::null_mut());
        };
        Ok(keyed_query(attrs, sub, c.keys, c.t, c.cols, c.fl_low)?.as_ptr().cast())
    })
}
pub use super::lat_run::*;
pub fn sift_agg_lateral_adopt(
    root: Root<'_>,
    dim_paths: PgListRef<'_, sys::Path>,
    dim_plans: PgListRef<'_, sys::Plan>,
) -> Result<(), SiftError> {
    for (path, plan) in dim_paths.iter().zip(dim_plans.iter()) {
        if let (Some(dim), Some(plan)) = (path.and_then(|p| p.parent()), plan) {
            register_dim(root, dim, plan)?;
        }
    }
    Ok(())
}
use crate::pg::opt_abi;
use crate::pg::planner_node;
use crate::plan::fields::child;
use crate::plan::fields::set_fields;
