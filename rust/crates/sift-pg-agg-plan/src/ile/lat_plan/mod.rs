use super::lat_keys::{
    key_cols_impl, key_cols_query_impl, lift_outer_cols_impl, remap_columns_impl, subquery_rte_impl,
};
use super::lat_memo::{CSiftAggLatLevels, lat_levels_query, lat_levels_walk};
use super::native;
use crate::abi::consts::TIDOID;
use crate::hooks::pg_fields;
use crate::ile::leaf;
use crate::ile::pg::{
    TAG_CONST, TAG_PROJECTION_PATH, TAG_VAR, add_named_target, add_target, copy_object, index_opt_keys, list_append,
    list_concat, list_copy, list_len, node_tag, pg_globals, remap_var, set_join_quals, u64_ptr,
};
use crate::ile_pg_entry;
use crate::plan::abi::join::CSiftAggLateralDim;
use crate::plan::bridge::ast_helpers::{make_query_impl, single_rel_query_impl, sort_clause_impl};
use crate::plan::consts::{
    INTEGER_BTREE_FAM_OID_WORD as INTEGER_BTREE_FAM_OID, SELF_ITEM_PTR_ATTNO_LONG as SELF_ITEM_PTR_ATTNO,
};
use crate::plan::host::client::{fd_ptr, fd_set, fd_set_ptr};
use crate::plan::host::fields::{
    FD_QUERY_DISTINCTCLAUSE, FD_QUERY_HASDISTINCTON, FD_QUERY_LIMITCOUNT, FD_QUERY_LIMITOFFSET, FD_QUERY_SORTCLAUSE,
    FD_QUERY_TARGETLIST, FD_TARGETENTRY_EXPR, FD_TARGETENTRY_RESNAME, FD_TARGETENTRY_RESNO,
};
use crate::plan::join::pg::u64_p;
use crate::plan::node::ca::register_dim;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{BTGREATER_STRATEGY_NUMBER, BTLESSEQUAL_STRATEGY_NUMBER, INT8OID};
use sift_host::SiftError;
use sift_pg_agg_exec::shared::fields;
use sift_pg_base::pg::{
    borrow::{PgListRef, PgRef},
    exprs, planner,
};
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_sys::Node;
const LAT_PLAN_TAG_LIMIT_PATH: i32 = 70;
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
pub fn count_of(n: *mut sift_abi::PgNode) -> Result<i64, SiftError> {
    if n.is_null() {
        return Ok(-1);
    }
    let c = native::expression_ptr(n, 2, 0)?;
    if c.is_null() || node_tag(c) != TAG_CONST {
        return Ok(-1);
    }
    let kv = pg_fields::const_info(c.cast());
    if (kv >> 32) != 0 || kv as u32 != INT8OID {
        return Ok(-1);
    }
    Ok(pg_fields::const_int(c.cast()) as i64)
}
pub fn needed_column(attrs: *const sift_abi::PgNode, attno: i16, fl_low: i32) -> Result<bool, SiftError> {
    Ok(native::bitmap_bool(attrs.cast_mut(), 1, (i32::from(attno) - fl_low) as i64 as u64)?
        || native::bitmap_bool(attrs.cast_mut(), 1, (-fl_low) as i64 as u64)?)
}
pub fn visible_outputs(
    attrs: *const sift_abi::PgNode,
    q: *mut sift_abi::PgNode,
    fl_low: i32,
) -> Result<(*mut sift_abi::PgNode, *mut PgList), SiftError> {
    let tl = pg_fields::targets(q.cast());
    let mut visible: *mut PgList = ptr::null_mut();
    let mut junk: *mut PgList = ptr::null_mut();
    for te in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((tl).cast()) } {
        let meta = pg_fields::target_info(te.cast());
        if (meta & 1) != 0 {
            junk = list_append(junk, te)?;
        } else {
            let sgref = ((meta >> 1) & 0xffff_ffff) as u32;
            let resno = ((meta >> 33) & 0xffff) as i16;
            if sgref == 0 && !needed_column(attrs, resno, fl_low)? {
                let ex = pg_fields::target_expr(te.cast());
                let nul = native::operand_ptr(
                    16,
                    native_ast::expr_type(ex.cast_const())?,
                    native_ast::typmod(ex.cast_const())?,
                    native_ast::collation(ex.cast_const())?,
                    ptr::null_mut(),
                )?;
                fd_set_ptr(te, FD_TARGETENTRY_EXPR, nul);
            }
            visible = list_append(visible, te)?;
        }
    }
    Ok((visible.cast(), junk))
}
pub fn scan_of(mut p: *const sift_abi::PgNode) -> Result<*const sift_abi::PgNode, SiftError> {
    while !p.is_null() && matches!(node_tag(p), LAT_PLAN_TAG_LIMIT_PATH | TAG_PROJECTION_PATH) {
        p = u64_ptr(native::path_info_raw(p as *mut _)?[1]);
    }
    Ok(p)
}
pub fn native_scan(lateral: *const sift_abi::PgNode) -> Result<*const sift_abi::PgNode, SiftError> {
    let subroot = fields::relation((lateral.cast_mut()).cast())[2];
    // SAFETY: a planned subquery keeps its planner state.
    let paths = unsafe { planner::final_paths(planner::live(crate::pg::node_ptr(subroot))?)? };
    let mut best: *const sift_abi::PgNode = ptr::null();
    let mut bcost = 0.0f64;
    for path in paths.iter() {
        let p = path.map_or(ptr::null_mut(), |path| path.as_ptr().cast::<sift_abi::PgNode>());
        let pc = f64::from_bits(native::path_facts_raw(p)?[4]);
        if best.is_null() || pc < bcost {
            best = p;
            bcost = pc;
        }
    }
    scan_of(best)
}
pub fn add_sort_clause(
    q: *mut sift_abi::PgNode,
    te: *mut sift_abi::PgNode,
    out: &mut *mut PgList,
) -> Result<bool, SiftError> {
    let sgc = sort_clause_impl(q, te)?;
    if sgc.is_null() {
        return Ok(false);
    }
    *out = list_append(*out, sgc)?;
    Ok(true)
}
pub fn init_dim_query(
    attrs: *const sift_abi::PgNode,
    sub: *const sift_abi::PgNode,
    t: &Ties<'_>,
    fl_low: i32,
) -> Result<(*mut sift_abi::PgNode, *mut PgList, Vec<*mut sift_abi::PgNode>), SiftError> {
    let q = copy_object(sub)?;
    let (vis, junk) = visible_outputs(attrs, q, fl_low)?;
    let mut tl = vis;
    let rq = if t.rest.is_empty() {
        ptr::null_mut()
    } else {
        u64_ptr::<c_void>(native_ast::explicit((copy_object(t.rest.as_ptr().cast())?) as *const _)?)
    };
    set_join_quals(q, rq.cast());
    fd_set(q, FD_QUERY_LIMITCOUNT, 0);
    let mut keys = Vec::with_capacity(t.keys.len());
    for (i, tie) in t.keys.iter().enumerate() {
        keys.push(add_named_target(&mut tl, exprs::copy(tie.key)?.as_ptr().cast(), &format!("sift_key{}", i + 1))?);
    }
    fd_set_ptr(q, FD_QUERY_TARGETLIST, tl);
    Ok((q, junk, keys))
}
fn make_tid_te() -> Result<*mut sift_abi::PgNode, SiftError> {
    let tid_v = native::var_ptr(1, SELF_ITEM_PTR_ATTNO as u64, u64::from(TIDOID), -1i32 as i64 as u64, 0, 0)?;
    native::state_ptr(tid_v, 8, 0, c"sift_tid".as_ptr() as *mut sift_abi::PgNode, 1)
}
pub fn dimension_query(
    attrs: *const sift_abi::PgNode,
    sub: *const sift_abi::PgNode,
    t: &Ties<'_>,
    unique: bool,
    ix: *const sift_abi::PgNode,
    fl_low: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (q, junk, keys) = init_dim_query(attrs, sub, t, fl_low)?;
    let mut tl = pg_fields::targets(q.cast());
    if unique {
        fd_set_ptr(q, FD_QUERY_SORTCLAUSE, ptr::null_mut::<c_void>());
    } else {
        tl = list_concat(tl.cast(), junk)?.cast();
        fd_set_ptr(q, FD_QUERY_TARGETLIST, tl);
        let mut order = ptr::null_mut();
        if ix.is_null() {
            let tid = make_tid_te()?;
            tl = list_append(tl.cast(), tid)?.cast();
            fd_set_ptr(q, FD_QUERY_TARGETLIST, tl);
            for &key in &keys {
                if !add_sort_clause(q, key, &mut order)? {
                    return Ok(ptr::null_mut());
                }
            }
            fd_set_ptr(q, FD_QUERY_DISTINCTCLAUSE, list_copy(order)?.cast::<sift_abi::PgNode>());
            let mut sc = list_concat(order, pg_fields::sort(q.cast()))?;
            if !add_sort_clause(q, tid, &mut sc)? {
                return Ok(ptr::null_mut());
            }
            fd_set_ptr(q, FD_QUERY_SORTCLAUSE, sc.cast::<sift_abi::PgNode>());
        } else {
            let ix5 = native::index_facts_raw(ix.cast_mut())?;
            let nk = ix5[1] as usize;
            let iks = unsafe { index_opt_keys(ix5[7], nk) };
            let r1 = pg_fields::rte(q.cast(), 1);
            let relid = pg_fields::relid(r1.cast());
            for &ik in iks {
                let ik16 = ik as i16;
                let mut found: *mut sift_abi::PgNode = ptr::null_mut();
                for o in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((tl).cast()) } {
                    let ex = pg_fields::target_expr(o.cast()).cast::<sift_abi::PgNode>();
                    if node_tag(ex) == TAG_VAR {
                        let vv = pg_fields::var_info(ex.cast());
                        if ((vv >> 16) & 0xffff) as i16 == ik16 && ((vv >> 32) & 0xffff) == 0 {
                            found = o;
                            break;
                        }
                    }
                }
                if found.is_null() {
                    let aw = native::atttype_raw(relid, i64::from(ik16) as u64)?;
                    let mv = native::var_ptr(1, i64::from(ik16) as u64, aw[0], aw[1], aw[2], 0)?;
                    found = native::state_ptr(mv, 8, 0, c"sift_order".as_ptr() as *mut sift_abi::PgNode, 1)?;
                    tl = list_append(tl.cast(), found)?.cast();
                    fd_set_ptr(q, FD_QUERY_TARGETLIST, tl);
                }
                if !add_sort_clause(q, found, &mut order)? {
                    return Ok(ptr::null_mut());
                }
            }
            let dcl = native::operand_ptr(6, order, keys.len() as u64, 0, ptr::null_mut())?;
            fd_set_ptr(q, FD_QUERY_DISTINCTCLAUSE, dcl);
            fd_set_ptr(q, FD_QUERY_SORTCLAUSE, order.cast::<sift_abi::PgNode>());
        }
        fd_set(q, FD_QUERY_HASDISTINCTON, 1);
    }
    for (i, te) in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(tl.cast()) }.enumerate() {
        fd_set(te, FD_TARGETENTRY_RESNO, (i + 1) as u64);
    }
    Ok(q)
}
pub fn ranked_query(
    attrs: *const sift_abi::PgNode,
    sub: *const sift_abi::PgNode,
    t: &Ties<'_>,
    from: i64,
    to: i64,
    r: &mut CSiftAggLatLevels,
    fl_low: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let (inn, junk, keys) = init_dim_query(attrs, sub, t, fl_low)?;
    fd_set_ptr(inn, FD_QUERY_LIMITOFFSET, ptr::null_mut::<c_void>());
    lat_levels_query(inn, r)?;
    lat_levels_walk(junk.cast(), r)?;
    let wfw = native::make_raw(8, 3, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
    let wc = u64_ptr::<c_void>(wfw[0]);
    let rank = u64_ptr::<c_void>(wfw[1]);
    let tid = make_tid_te()?;
    let r_te = native::state_ptr(rank.cast(), 8, 0, c"sift_rank".as_ptr() as *mut sift_abi::PgNode, 0)?;
    let mut in_tl = pg_fields::targets(inn.cast());
    in_tl = list_append(list_concat(list_append(in_tl.cast(), r_te)?, junk)?, tid)?.cast();
    fd_set_ptr(inn, FD_QUERY_TARGETLIST, in_tl);
    let mut part = ptr::null_mut();
    for key in keys {
        if !add_sort_clause(inn, key, &mut part)? {
            return Ok(ptr::null_mut());
        }
    }
    let mut ord = list_copy(pg_fields::sort(inn.cast()))?;
    if !add_sort_clause(inn, tid, &mut ord)? {
        return Ok(ptr::null_mut());
    }
    let wc2 = crate::pg::node_ptr(native::make_raw(8, 3, part, ord, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[0]);
    let _ = wc;
    native::make(6, inn, 11, list_append(ptr::null_mut(), wc2)?, 1, 0, ptr::null_mut(), 0, ptr::null_mut())?;
    fd_set_ptr(inn, FD_QUERY_SORTCLAUSE, ptr::null_mut::<c_void>());
    let mut cols: *mut PgList = ptr::null_mut();
    let mut tlist: *mut sift_abi::PgNode = ptr::null_mut();
    for (i, te) in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(in_tl.cast()) }.enumerate() {
        fd_set(te, FD_TARGETENTRY_RESNO, (i + 1) as u64);
        if (pg_fields::target_info(te.cast()) & 1) == 0 {
            let rn = native::make_ptr(7, te, 2, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?;
            let cn = if rn.is_null() { c"c".as_ptr() as *mut sift_abi::PgNode } else { rn };
            cols = list_append(cols, native::string_ptr(cn)?)?;
            if pg_fields::target_expr(te.cast()).cast::<sift_abi::PgNode>() != rank.cast() {
                let v = native::operand_ptr(20, 1, te, 0, ptr::null_mut())?;
                add_target(&mut tlist, v, rn)?;
            }
        }
    }
    let rte = native::make_ptr(
        8,
        2,
        inn,
        0,
        c"sift_ranked".as_ptr() as *mut sift_abi::PgNode,
        cols,
        ptr::null_mut(),
        0,
        ptr::null_mut(),
    )?;
    let rv = native::var_ptr(1, (list_len(tlist.cast()) + 1) as u64, u64::from(INT8OID), -1i32 as i64 as u64, 0, 0)?;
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
    let b1 = native::operand_ptr(21, gt_op, 16, copy_object(rv)?, c_from as *mut _)?;
    let b2 = native::operand_ptr(21, le_op, 16, copy_object(rv)?, c_to as *mut _)?;
    let qual = u64_ptr::<sift_abi::PgNode>(native_ast::conjunction(b1.cast(), b2.cast())?);
    single_rel_query_impl(rte, ptr::null_mut(), u64_p(qual), tlist)
}
pub fn keyed_query(
    attrs: *const sift_abi::PgNode,
    sub: PgRef<'_, sift_pg_sys::pg::Query>,
    keys: *mut sift_abi::PgNode,
    t: &Ties<'_>,
    cols: sift_pg_base::pg::borrow::PgListRef<'_, sift_pg_sys::Node>,
    fl_low: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let s = key_cols_query_impl(sub, cols)?;
    let rtes = native::expression_ptr(
        subquery_rte_impl(keys, c"sift_keys".as_ptr(), false)?,
        13,
        subquery_rte_impl(s, c"sift_probe".as_ptr(), true)?,
    )?;
    let from = native::expression_ptr(planner::range_ref(1)?.cast(), 13, planner::range_ref(2)?)?;
    let q = make_query_impl(rtes.cast(), 0, from, 0, ptr::null_mut())?;
    let mut tl: *mut sift_abi::PgNode = ptr::null_mut();
    let stl = pg_fields::targets(s.cast());
    for te in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((stl).cast()) } {
        let meta = pg_fields::target_info(te.cast());
        if (meta & 1) == 0 {
            let resno = ((meta >> 33) & 0xffff) as i16;
            let ex = if needed_column(attrs, resno, fl_low)? {
                native::operand_ptr(20, 2, te, 0, ptr::null_mut())?
            } else {
                let oe = pg_fields::target_expr(te.cast());
                native::operand_ptr(
                    16,
                    native_ast::expr_type(oe.cast_const())?,
                    native_ast::typmod(oe.cast_const())?,
                    native_ast::collation(oe.cast_const())?,
                    ptr::null_mut(),
                )?
            };
            let rn = fd_ptr(te, FD_TARGETENTRY_RESNAME);
            add_target(&mut tl, ex, rn.cast())?;
        }
    }
    for (i, tie) in t.keys.iter().enumerate() {
        add_named_target(&mut tl, key_cols_impl(tie.probe, cols)?, &format!("sift_key{}", i + 1))?;
    }
    fd_set_ptr(q, FD_QUERY_TARGETLIST, tl);
    Ok(q)
}
pub fn dimension_rel(
    root: *mut sift_abi::HostPlannerInfo,
    lateral: *const sift_abi::PgNode,
    relid: u32,
    sub: *mut sift_abi::PgNode,
    t: &Ties<'_>,
    attrs: *const sift_abi::PgNode,
    map: Option<&[u32]>,
    out: &mut CSiftAggLateralDim,
    fl_low: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if needed_column(attrs, 0, fl_low)? {
        return Ok(ptr::null_mut());
    }
    let ptl = u64_ptr::<c_void>(native::make_raw(11, sub, 0, 0, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?[2]);
    let mut nvis = 0i32;
    for item in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((ptl).cast()) } {
        if (pg_fields::target_info((item) as *const _) & 1) == 0 {
            nvis += 1;
        }
    }
    let target = planner::empty_target()?;
    // SAFETY: every column is a new node.
    let add_column = |column| planner::add_to_target(target, unsafe { planner::live(column)? });
    let lexprs = u64_ptr::<c_void>(native::rel_paths_raw(lateral as *mut _)?[1]);
    for n in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((lexprs).cast()) } {
        if node_tag(n) != TAG_VAR || ((pg_fields::var_info(n.cast()) >> 16) & 0xffff) as i16 <= 0 {
            return Ok(ptr::null_mut());
        }
        let col = copy_object(n)?;
        remap_var(col, Some(u64::from(relid)), None, None);
        add_column(col)?;
    }
    out.nkeys = t.keys.len() as i32;
    for (k, tie) in t.keys.iter().take(8).enumerate() {
        let attno = (nvis - out.nkeys + (k as i32) + 1) as i16;
        let kte = native::expression_ptr(ptl.cast(), 15, i64::from(attno) as u64)?;
        if kte.is_null() {
            return Ok(ptr::null_mut());
        }
        let kex = pg_fields::target_expr(kte.cast());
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
                return Ok(ptr::null_mut());
            }
        }
    }
    // SAFETY: `root` is a live `PlannerInfo`.
    let dim = crate::ile::pg::make_subquery_dim_rel(unsafe { planner::live(root)? }, lateral, relid, target, sub)?;
    let lbr = u64_ptr::<c_void>(native::rel_info_raw(lateral as *mut _)?[6]);
    let mut qok = true;
    for ri in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((lbr).cast()) } {
        let c = if let Some(map) = map {
            let cl = u64_ptr::<c_void>(native::restriction_raw(ri as *mut _)?[0]);
            let (rem, ok) = remap_columns_impl(cl.cast(), map)?;
            qok &= ok;
            native::make_ptr(8, 8, ri, rem, 0, 0, ptr::null_mut(), 0, ptr::null_mut())?
        } else {
            ri
        };
        leaf::append_restriction(dim, c)?;
    }
    Ok(if qok { dim } else { ptr::null_mut() })
}
pub fn attach_dim_path(dim: *mut sift_abi::PgNode, subpath: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    let spw = native::path_facts_raw(subpath)?;
    let g = pg_globals()?;
    let tot = f64::from_bits(spw[4]) + g.cpu_tuple_cost * f64::from_bits(spw[5]);
    leaf::subquery_path(dim, subpath, tot)?;
    Ok(())
}
pub fn ungated_sub(
    sub: *const sift_abi::PgNode,
    t: &Ties<'_>,
    attrs: *const sift_abi::PgNode,
    map: Option<&[u32]>,
    fl_low: i32,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let q = copy_object(sub)?;
    let conjs = u64_ptr::<c_void>(native_ast::implicit((native_ast::quals(sub.cast())) as *const _)?);
    let mut quals: *mut PgList = ptr::null_mut();
    for ql in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>((conjs).cast()) } {
        if !t.gate_quals.iter().any(|gate| gate.as_ptr().cast() == ql) {
            quals = list_append(quals, copy_object(ql)?)?;
        }
    }
    let qn = u64_ptr::<sift_abi::PgNode>(native_ast::explicit(quals.cast())?);
    set_join_quals(q, qn.cast());
    let (vis, junk) = visible_outputs(attrs, q, fl_low)?;
    fd_set_ptr(q, FD_QUERY_TARGETLIST, list_concat(vis.cast(), junk)?.cast::<sift_abi::PgNode>());
    map.map_or(Ok(q), |map| lift_outer_cols_impl(q, map))
}
#[derive(Debug)]
pub struct SupArg<'a> {
    pub sub: *const sift_abi::PgNode,
    pub map: Option<&'a [u32]>,
    pub keys: *mut sift_abi::PgNode,
    pub t: &'a Ties<'a>,
    pub cols: PgListRef<'a, Node>,
    pub ix: *const sift_abi::PgNode,
    pub unique: bool,
    pub fl_low: i32,
}
pub unsafe extern "C" fn dim_sup_cb(
    attrs: *const sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    ile_pg_entry!(ptr::null_mut(), {
        let c = unsafe { &*arg.cast::<SupArg<'_>>() };
        let dq = dimension_query(attrs, c.sub, c.t, c.unique, c.ix, c.fl_low)?;
        if dq.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut r = CSiftAggLatLevels::default();
        lat_levels_query(dq, &mut r)?;
        Ok(if !r.up1 && !r.up2 && !r.deeper { dq } else { ptr::null_mut() })
    })
}
pub unsafe extern "C" fn keyed_sup_cb(
    attrs: *const sift_abi::PgNode,
    arg: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    ile_pg_entry!(ptr::null_mut(), {
        // SAFETY: `keyed_sup_cb` is invoked with `&SupArg` holding a live `cols` PG list.
        let c = unsafe { &*arg.cast::<SupArg<'_>>() };
        let sub = ungated_sub(c.sub, c.t, attrs, c.map, c.fl_low)?;
        if sub.is_null() {
            return Ok(ptr::null_mut());
        }
        // SAFETY: ungated_sub returned a live query for the callback.
        keyed_query(attrs, unsafe { planner::live(sub)? }, c.keys, c.t, c.cols, c.fl_low)
    })
}
pub use super::lat_run::*;
pub unsafe fn sift_agg_lateral_adopt(
    root: *mut sift_abi::HostPlannerInfo,
    dim_paths: *const PgList,
    dim_plans: *const PgList,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(root_r) = sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()) else {
            return Ok(());
        };
        for (p, plan) in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(dim_paths.cast())
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(dim_plans.cast()))
        {
            let parent = native::path_facts_raw(p)?[7];
            if let (Some(dim_r), Some(plan_r)) = (
                sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(parent).cast()),
                sift_pg_base::pg::borrow::PgRef::from_raw(plan.cast()),
            ) {
                register_dim(root_r, dim_r, plan_r)?;
            }
        }
        Ok(())
    }
}
