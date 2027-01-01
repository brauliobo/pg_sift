use super::backend::query;
use super::rules::normal_cost_rs;
use super::{
    Expr, PB_TAG_AGGREF as TAG_AGGREF, PB_TAG_GROUPINGFUNC as TAG_GROUPINGFUNC, PB_TAG_JOINEXPR as TAG_JOINEXPR,
    PB_TAG_QUERY as TAG_QUERY, PB_TAG_RTE as TAG_RTE, WalkCtrl, backend, list_len, pg_check_interrupts, pg_equal,
    pg_expr_mut, pg_lappend_ref, walk_query_tree,
};
use crate::pg::NodeOpt;
use crate::pg::planner_node;
use crate::plan::consts::{
    AGG_REFUSE_KEY, JOIN_LEFT, QFEAT_EX_DIST_AGG, QFEAT_EX_HAS_AGGS, QFEAT_EX_HAVING_AGGS, QFEAT_EX_MULTI_REL,
    QTW_EXAMINE_RTES_BEFORE, RTE_SUBQUERY_WORD as RTE_SUBQUERY, TAG_SUBLINK,
};
use crate::plan::cte::leaf::{PG_SL_ALL, PG_SL_ANY, PG_SL_EXISTS, PG_SL_EXPR};
use crate::plan::host::client::{list_oids, list_ptrs, read};
use crate::plan::host::pg;
use crate::plan::host::rewrite::throwing;
use crate::plan::tail::order_push;
use crate::plan::tail::plan::sift_rs_pt_notnull_relkind_ok;
use core::ffi::c_char;
use sift_abi::PgList;
use sift_host::SiftError;
use sift_pg_base::pg::PgBox;
use sift_pg_base::pg::borrow::{PgCells, PgIntList, PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg::{self as sys, Node};
use sift_planner::{
    RewriteApplyRoleArgs, const_key_all_sets_have, const_key_same_set_presence, rewrite_apply_role, rewrite_pass_at,
};
#[derive(Copy, Clone, Default)]
struct QueryFeatState {
    base: u8,
    extra: u8,
    grouped_sublink: bool,
    all: bool,
    any: bool,
    exists: bool,
    scalar: bool,
}
fn query_features(node: NodeOpt<'_>, tag: u64, st: &mut QueryFeatState) -> Result<WalkCtrl, SiftError> {
    if throwing::is_const_list(node.as_ptr()) {
        return Ok(WalkCtrl::Skip);
    }
    if tag == TAG_QUERY {
        let qi = query::query_info(planner_node(&node.as_ptr().cast()));
        let flags = qi.flags;
        if (flags & (1 << 4)) != 0 {
            st.base |= 1 << 0; // hasSubLinks
        }
        if (flags & (1 << 1)) != 0 {
            st.base |= 1 << 4; // hasWindowFuncs
        }
        let ql = query::query_lists(planner_node(&node.as_ptr().cast()));
        st.grouped_sublink |= (flags & (1 << 4)) != 0 && !ql.groups.is_null() && ql.grouping_sets.is_null();
        if !ql.set_operations.is_null() {
            st.base |= 1 << 3; // setOperations
        }
        if !ql.distinct.is_null() {
            st.base |= 1 << 5; // distinctClause
        }
        if !ql.ctes.is_null() {
            st.base |= 1 << 7; // cteList
        }
        if (flags & (1 << 0)) != 0 {
            st.extra |= QFEAT_EX_HAS_AGGS;
            if !ql.having.is_null() {
                st.extra |= QFEAT_EX_HAVING_AGGS;
            }
        }
        let table =
            unsafe { sift_pg_base::pg::borrow::PgListRef::<sift_pg_sys::RangeTblEntry>::from_raw(qi.rtable.cast()) };
        let group = sift_pg_sys::pg_layout().sift_rte_group;
        if table.iter().filter(|entry| entry.is_none_or(|r| r.rtekind().0 as i32 != group)).nth(1).is_some() {
            st.extra |= QFEAT_EX_MULTI_REL;
        }
        return Ok(WalkCtrl::Recurse);
    }
    if tag == TAG_RTE {
        let rti = query::rte_info(planner_node(&node.as_ptr().cast()));
        if rti.kind == RTE_SUBQUERY {
            st.base |= 1 << 1;
        }
        if (rti.flags & 2) != 0 {
            st.base |= 1 << 2; // lateral
        }
        return Ok(WalkCtrl::Skip);
    }
    if tag == TAG_AGGREF {
        let ai = query::tail::aggref_info(planner_node(&node.as_ptr().cast()));
        if !ai.distinct.is_null() {
            st.extra |= QFEAT_EX_DIST_AGG;
        }
    }
    if tag == TAG_SUBLINK {
        st.base |= 1 << 0;
        match read::sublink_type(planner_node(&node.as_ptr().cast())) {
            PG_SL_ALL => st.all = true,
            PG_SL_ANY => st.any = true,
            PG_SL_EXISTS => st.exists = true,
            PG_SL_EXPR => st.scalar = true,
            _ => {}
        }
    }
    if tag == TAG_JOINEXPR {
        if query::node_fields::join_type(node) == JOIN_LEFT {
            st.base |= 1 << 6;
        }
    }
    Ok(WalkCtrl::Recurse)
}
fn pass_extra_eligible(pass_id: u8, st: QueryFeatState) -> bool {
    match pass_id {
        0 => st.all,
        1 => st.grouped_sublink,
        2 => (st.extra & QFEAT_EX_HAVING_AGGS) != 0,
        3 => (st.extra & QFEAT_EX_DIST_AGG) != 0,
        4 => st.exists || st.any,
        8 => (st.base & ((1 << 0) | (1 << 1) | (1 << 2))) != 0 || (st.extra & QFEAT_EX_MULTI_REL) != 0,
        9 => st.exists || st.any || st.scalar,
        10 => st.exists,
        13 => (st.extra & QFEAT_EX_HAS_AGGS) != 0,
        19 => (st.base & (1 << 1)) != 0,
        20 => (st.extra & QFEAT_EX_MULTI_REL) != 0 || (st.base & ((1 << 0) | (1 << 1) | (1 << 7))) != 0,
        _ => true,
    }
}
pub fn cte_rewrite_rs(
    q: Option<PgRef<'_, sys::Query>>,
    inlined: i32,
    scope_keys: i32,
    union_collapsed: bool,
) -> Result<(bool, bool, bool, bool, bool), SiftError> {
    let mut rows = scope_keys > 0;
    let mut priced = union_collapsed || inlined > scope_keys;
    let mut keyed = false;
    let mut scoped = false;
    let mut left_partials = false;
    let mut feats = QueryFeatState::default();
    let mut dirty = true;
    for _round in 0..3 {
        let mut round_changed = false;
        let mut idx = 0usize;
        while let Some(desc) = rewrite_pass_at(idx) {
            let (pass_id, role, req) = (desc.pass_id, desc.role, desc.required_features);
            idx += 1;
            pg_check_interrupts()?;
            if role == 3 {
                let gf = query::guc_flags();
                if (gf.flags & (1 << 3)) == 0 {
                    continue;
                }
            }
            if dirty {
                feats = QueryFeatState::default();
                walk_query_tree(q.as_ptr().cast(), QTW_EXAMINE_RTES_BEFORE, &mut |n, tag| {
                    query_features(unsafe { PgRef::from_raw(n) }, tag, &mut feats)
                })?;
                dirty = false;
            }
            if (feats.base & req) != req || !pass_extra_eligible(pass_id, feats) {
                continue;
            }
            let hit = match pass_id {
                13 => super::gsets::factor_constants_rs(q)?,
                21 => super::range_win::scope_rewrite_rs(q)?,
                _ => backend::run::path_properties::rewrite_pass(pass_id as u64, q.as_ptr().cast())?,
            };
            if !hit {
                continue;
            }
            dirty = true;
            round_changed = true;
            rewrite_apply_role(RewriteApplyRoleArgs {
                pass_id,
                role,
                scope_keys,
                rows: &mut rows,
                priced: &mut priced,
                keyed: &mut keyed,
                scoped: &mut scoped,
                left_partials: &mut left_partials,
            });
        }
        if !round_changed {
            break;
        }
    }
    if dirty || (feats.base & (1 << 7)) != 0 {
        if backend::run::path_properties::rewrite_pass(99, q.as_ptr().cast())? {
            priced = true;
        }
    }
    priced |= scoped | keyed;
    Ok((rows, priced, keyed, scoped, left_partials))
}
fn const_of(mut e: Expr<'_>) -> Option<PgRef<'_, sys::Const>> {
    while let Some(phv) = e.and_then(PgRef::cast::<sys::PlaceHolderVar>) {
        e = phv.phexpr();
    }
    e.and_then(PgRef::cast)
}
type GroupingSets<'a> = PgCells<'a, PgIntList<'a>>;
/// The grouping sets of a query; none when it has no grouping sets clause.
fn grouping_sets<'a>(query: *mut PgList) -> GroupingSets<'a> {
    // SAFETY: `grouping_sets` of a planned query is a list of integer lists.
    unsafe { GroupingSets::from_raw(query.cast()) }
}
/// The `GROUPING` call that tells whether the scan grouped by a constant key, when it is needed.
fn output_grouping<'a>(
    sets: GroupingSets<'_>,
    ref_id: u32,
    key: Option<PgRef<'a, sys::Const>>,
    scan_tlist: PgListRef<'_, Node>,
) -> Result<Expr<'a>, SiftError> {
    let Some(key) = key.filter(|_| ref_id != 0) else {
        return Ok(None);
    };
    if !sets.is_empty() && sets.iter().all(|set| set.iter().any(|id| id == ref_id as i32)) {
        return Ok(None);
    }
    let call = grouping_call(key, ref_id)?;
    let target = pg::target_member(call.as_ptr().cast(), scan_tlist.as_ptr().cast())?;
    Ok(call.filter(|_| !target.is_null()))
}
fn grouping_call<'a>(key: PgRef<'a, sys::Const>, ref_id: u32) -> Result<Expr<'a>, SiftError> {
    backend::run::grouping_func(crate::pg::opt_abi(Some(key)), ref_id)
}
pub fn const_keys_as_written_rs(p: NodeOpt<'_>) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p);
    let root = api.root;
    let spec = api.spec;
    let out_rel = api.output;
    let scan_tlist = api.scan_targets;
    let sp = query::node_fields::spec_info(spec);
    if sp.sets_count == 0 {
        return Ok(true);
    }
    let pi = query::planner_info(planner_node(&root));
    let ql = query::query_lists(planner_node(&pi.parse.cast()));
    let gsets = grouping_sets(ql.grouping_sets);
    let ori = query::rel_info(planner_node(&out_rel.cast()));
    let target = ori.target;
    let exprs = ori.target_exprs;
    // SAFETY: the target expressions and the scan target list are lists of the planner.
    let (exprs, scan_tlist) =
        unsafe { (PgListRef::<Node>::from_raw(exprs.cast()), PgListRef::<Node>::from_raw(scan_tlist.cast())) };
    // SAFETY: the target of the output relation lives with it.
    let target = unsafe { PgRef::from_raw(target.cast()) };
    for (i, e) in exprs.iter().enumerate() {
        let Some(k) = const_of(e) else {
            continue;
        };
        let sg = backend::run::sort_group_ref(target, i as i64);
        if output_grouping(gsets, sg as u32, Some(k), scan_tlist)?.is_some() {
            return Ok(false);
        }
    }
    Ok(true)
}
fn key_bit_of(p: NodeOpt<'_>, ref_id: u32) -> i32 {
    let api = query::node_fields::aggplan_info(p);
    let pi = query::planner_info(planner_node(&api.root.cast()));
    let proc_gc = pi.group_clause;
    let key_bit = api.key_bit.cast::<i32>();
    for (i, sgc) in list_ptrs(proc_gc.cast()).enumerate() {
        let si = query::tail::sgc_info(sgc);
        if si.sort_ref as u32 == ref_id {
            return unsafe { *key_bit.add(i) };
        }
    }
    -1
}
pub(crate) fn const_grouping_ok_rs(p: NodeOpt<'_>, gf: NodeOpt<'_>) -> Result<bool, SiftError> {
    let api = query::node_fields::aggplan_info(p);
    let tm = pg::target_member(gf.as_ptr(), api.scan_targets)?;
    if tm.is_null() {
        return Ok(true);
    }
    let ti = query::tail::tle_info(planner_node(&tm));
    let seen = ti.expr;
    if super::node_tag(seen) != TAG_GROUPINGFUNC {
        return Ok(true);
    }
    let s_refs = query::node_fields::grouping_refs(planner_node(&seen));
    let g_refs = query::node_fields::grouping_refs(planner_node(&gf.as_ptr().cast()));
    let n = list_len(crate::pg::planner_node(&s_refs));
    if n != list_len(crate::pg::planner_node(&g_refs)) {
        return Ok(false);
    }
    let sp = query::node_fields::spec_info(api.spec);
    let nsets = sp.sets_count as usize;
    let masks = if nsets > 0 { unsafe { crate::guard::opt_slice(sp.sets, nsets) } } else { &[] };
    for (sr, gr) in unsafe {
        sift_pg_base::pg::ast::list_iter_int(s_refs.cast()).zip(sift_pg_base::pg::ast::list_iter_int(g_refs.cast()))
    } {
        let ba = key_bit_of(p, sr as u32);
        let bb = key_bit_of(p, gr as u32);
        if !const_key_same_set_presence(masks, ba, bb) {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(crate) fn const_keys_number(p: NodeOpt<'_>, nexprs: i32) -> i32 {
    let api = query::node_fields::aggplan_info(p);
    let sp = query::node_fields::spec_info(api.spec);
    let nkeys = sp.keys as i32;
    let key_bit = api.key_bit.cast::<i32>();
    let mut nconst = 0i32;
    for i in 0..nexprs {
        let slot = unsafe { &mut *key_bit.add(i as usize) };
        if *slot == -2 {
            *slot = nkeys + nconst;
            nconst += 1;
        }
    }
    nconst
}
pub(super) fn const_key_groupings_rs<'a>(
    p: NodeOpt<'a>,
    mut groups: PgListRef<'a, Node>,
) -> Result<(bool, PgListRef<'a, Node>), SiftError> {
    let api = query::node_fields::aggplan_info(p);
    let pi = query::planner_info(planner_node(&api.root.cast()));
    let proc_gc = pi.group_clause;
    let ql = query::query_lists(planner_node(&pi.parse.cast()));
    let tlist = ql.targets;
    let sp = query::node_fields::spec_info(api.spec);
    let nkeys = sp.keys as i32;
    let nsets = sp.sets_count as usize;
    // SAFETY: a spec with sets has one mask for each.
    let masks = unsafe { crate::guard::opt_slice(sp.sets, nsets) };
    let key_bit = api.key_bit.cast::<i32>();
    for (i, sgc) in list_ptrs(proc_gc.cast()).enumerate() {
        // SAFETY: the plan has one key bit for each group clause.
        let kb = unsafe { *key_bit.add(i) };
        if kb < nkeys {
            continue;
        }
        let ge = pg::sort_expression(sgc, tlist.cast())?;
        // SAFETY: the sort expression is NULL or an expression of the target list.
        let Some(c) = const_of(unsafe { PgRef::from_raw(ge.cast()) }) else {
            continue;
        };
        if c.constisnull() || const_key_all_sets_have(masks, kb) {
            continue;
        }
        let si = query::tail::sgc_info(sgc);
        let call = grouping_call(c, si.sort_ref as u32)?;
        let mut dup = false;
        for seen in groups.iter() {
            if !pg_equal(
                crate::pg::planner_node(&seen.as_ptr().cast()),
                crate::pg::planner_node(&call.as_ptr().cast()),
            )? {
                continue;
            }
            let refs = seen.and_then(PgRef::cast::<sys::GroupingFunc>).map_or(PgIntList::NIL, |g| g.refs());
            let seen_ref = refs.get(0).unwrap_or(0) as u32;
            if !const_key_same_set_presence(masks, key_bit_of(p, seen_ref), kb) {
                let ra = backend::sift_range::refused_at(p, crate::pg::opt_abi(call), AGG_REFUSE_KEY as u64)?;
                return Ok((ra != 0, groups));
            }
            dup = true;
            break;
        }
        if !dup {
            groups = pg_lappend_ref(groups, call)?;
        }
    }
    Ok((true, groups))
}
fn phv_mut<'a>(node: Expr<'a>, phvs: &[PgRef<'a, Node>]) -> Result<Expr<'a>, SiftError> {
    if let Some(phv) = node.and_then(PgRef::cast::<sys::PlaceHolderVar>) {
        for &seen in phvs {
            if seen.cast::<sys::PlaceHolderVar>().is_some_and(|seen| seen.phid() == phv.phid()) {
                return super::pg_copy_ref(Some(seen));
            }
        }
    }
    pg_expr_mut(node, &mut |child| phv_mut(child, phvs))
}
/// The target list and qualification of a scan that tells its constant keys apart by `GROUPING`.
pub(super) fn const_keys_output_rs<'a>(
    root: Option<PgRef<'a, sys::PlannerInfo>>,
    tlist: PgListRef<'a, Node>,
    scan_tlist: PgListRef<'_, Node>,
    qual: Expr<'a>,
) -> Result<(Expr<'a>, Expr<'a>), SiftError> {
    let parse = root.and_then(|root| root.parse());
    let gsets = grouping_sets(parse.map_or(PgListRef::<Node>::NIL, |parse| parse.grouping_sets()).as_ptr().cast());
    if gsets.is_empty() {
        return Ok((tlist.node(), qual));
    }
    let mut phvs = Vec::new();
    for te in tlist.of::<sys::TargetEntry>() {
        let expr = te.expr();
        let k = const_of(expr);
        let Some(call) = output_grouping(gsets, te.ressortgroupref(), k, scan_tlist)? else {
            continue;
        };
        let b = backend::run::grouped_key(Some(call), k.and_then(PgRef::cast))?;
        let mut out_expr = b;
        if let Some(phv) = expr.and_then(PgRef::cast::<sys::PlaceHolderVar>) {
            let mut copy = PgBox::copy_of(phv)?;
            copy.phexpr = out_expr.as_ptr().cast();
            let copy = copy.share().node();
            phvs.push(copy);
            out_expr = Some(copy);
        }
        query::node_fields::set_target_expr(crate::pg::required_node(&te.as_ptr().cast())?, out_expr.as_ptr().cast());
    }
    let qual = phv_mut(qual, &phvs)?;
    Ok((phv_mut(tlist.node(), &phvs)?, qual))
}
fn rel_att_notnull(rte: Option<PgRef<'_, sys::RangeTblEntry>>, att: i16) -> Result<bool, SiftError> {
    if att < 0 {
        return Ok(true);
    }
    let Some(rte) = rte.filter(|_| att != 0) else {
        return Ok(false);
    };
    let relid = rte.relid();
    let colname = pg::attribute_name(relid as u64, att as i64, 1)?.cast::<core::ffi::c_char>(); // get_attname(..., true)
    if colname.is_null() {
        return Ok(false);
    }
    let rels = if rte.inh() {
        pg::inheritors(relid as u64, i64::from(sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw()))?
    } else {
        pg::oid_list(relid as u64)?
    };
    for oid in list_oids(rels) {
        let relkind = pg::relation_kind(oid as u64)? as c_char;
        let catt = if oid == relid {
            att
        } else {
            pg::attribute_number(oid as u64, unsafe { PgRef::from_raw(colname.cast()) })? as i16
        };
        if !sift_rs_pt_notnull_relkind_ok(relkind, catt) {
            return Ok(false);
        }
        if pg::lookup_not_null(u64::from(oid), i64::from(catt))? == 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn rel_att_unique_notnull(relid: u32, attno: i16) -> Result<bool, SiftError> {
    let (rel, att_ok, indexes) = backend::run::not_null_indexes(relid as u64, attno as i64)?;
    let mut ok = false;
    let mut loop_err = Ok(());
    if att_ok {
        for idxoid in list_oids(indexes) {
            match pg::lookup_index(u64::from(idxoid), i64::from(attno)) {
                Ok(index) => {
                    if index.found != 0
                        && index.flags & 1 != 0
                        && index.flags & 4 != 0
                        && index.keys == 1
                        && index.first == i64::from(attno)
                        && index.flags & 16 != 0
                        && index.flags & 32 != 0
                    {
                        ok = true;
                        break;
                    }
                }
                Err(e) => {
                    loop_err = Err(e);
                    break;
                }
            }
        }
    }
    pg::free_list(indexes)?;
    pg::table_close(rel, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    loop_err?;
    Ok(ok)
}
pub fn shared_reduce_ext(op: u32, a: u64, b: u64, c: u64, d: i32, u: &[u64], i: &[i32]) -> Result<[u64; 4], SiftError> {
    let flag = match op {
        1 => rel_att_unique_notnull(a as u32, b as i16)?,
        2 => query::guc_flags().flags & (1 << 5) != 0,
        _ => return order_push::shared_reduce_build_impl(a, b, c, d, u, i),
    };
    Ok([u64::from(flag), 0, 0, 0])
}
pub(super) use backend::sift_range::flatten_join_vars as export_shared_flatten_vars;
pub fn all_rewrite_ext(_: u32, a: u64, b: u64, _: u64, _: i32, _: &[u64], _: &[i32]) -> Result<[u64; 4], SiftError> {
    // SAFETY: the rewrite passes the range table entry of the column.
    let rte = unsafe { PgRef::from_raw(crate::pg::u64_const(a)) };
    Ok([u64::from(rel_att_notnull(rte, b as i16)?), 0, 0, 0])
}
pub(crate) fn export_normal_cost(l: *mut sift_abi::HostRelOptInfo, k: f64) -> Result<f64, SiftError> {
    Ok(normal_cost_rs(unsafe { PgRef::from_raw(l) }, k))
}
