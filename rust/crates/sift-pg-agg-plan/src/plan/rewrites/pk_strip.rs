//! Rust implementation of `pk_strip` (`sift_agg_pk_strip`), replacing
//! `src/host_pg/agg_plan_pl_pk_strip.c`.

#![cfg(feature = "host-pg")]

use crate::ile::{safety, unique_key};
use crate::plan::host::fields;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::join::pg::u64_p;
use core::ffi::c_char;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;

use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;

use crate::pg::{NodeOpt, tagged};
use crate::plan::abi::rewrite::{
    QTW_DONT_COPY_QUERY, QTW_IGNORE_JOINALIASES, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_RTE as TAG_RTE, REWRITE_TAG_VAR as TAG_VAR,
};
use crate::plan::bridge::ast_helpers::{group_entry, subqueries};
use crate::plan::bridge::pg::{
    bms_is_empty, copy_object, cstr_eq, expr_type_mod_coll, lappend, list_nth, make_ands_explicit, make_ands_implicit,
    make_null_const, make_null_test, query_replace_kids, rt_fetch, tag_of,
};
use crate::plan::bridge::pg_ast::{PgCteHost, pg_list_from};
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
use crate::plan::cte::leaf::{self, FD_OPER_ARGS, FD_RTE_JOINALIASVARS, child, node_list};
use crate::plan::cte::tree::WalkCtrl;
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::rewrite as nodes;
use sift_planner::plan_rewrites::pk_strip::{ForeignKey, PkHost, Strip, run_pk_strip};

impl<'a> QueryLevel<'a> {
    fn new(rtable: PgListRef<'a, sys::Node>, parent: Option<&'a Self>) -> Self {
        Self { parent, rtable, depth: parent.map_or(0, |p| p.depth + 1) }
    }

    fn ancestor(&self, levels: u64) -> Option<&Self> {
        (0..levels).try_fold(self, |level, _| level.parent)
    }
}

fn col_use_walk(
    n: Option<PgRef<'_, sys::Node>>,
    scope: &QueryLevel<'_>,
    rti: u32,
    attno: &mut i16,
    ok: &mut bool,
) -> Result<bool, SiftError> {
    let Some(node) = n else { return Ok(false) };
    let n = node.as_ptr().cast::<PgNode>();
    if !*ok {
        return Ok(false);
    }
    if throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(crate::pg::planner_node(&n));
    if t == TAG_VAR {
        let varno = read::var_no(n) as u32;
        let vatt = read::var_attno(n) as i16;
        let lvl = read::var_levelsup(n);
        if lvl == scope.depth && varno == rti {
            if vatt <= 0
                || !bms_is_empty(crate::plan::host::client::fd_get(n, fields::FD_VAR_VARNULLINGRELS))
                || (*attno != 0 && vatt != *attno)
            {
                *ok = false;
                return Ok(true);
            }
            *attno = vatt;
        } else if let Some(level) = scope.ancestor(lvl) {
            let entry = level.rtable.get(varno.wrapping_sub(1) as usize).and_then(PgRef::cast::<sys::RangeTblEntry>);
            if let Some(entry) = entry.filter(|entry| entry.rtekind() == sys::RTEKind::RTE_JOIN) {
                let vars = node_list(child(crate::pg::opt_abi(Some(entry)), FD_RTE_JOINALIASVARS));
                if vatt <= 0 || vatt as usize > vars.len() {
                    *ok = false;
                    return Ok(true);
                }
                return col_use_walk(tagged(vars.get(vatt as usize - 1)), level, rti, attno, ok);
            }
        }
        return Ok(false);
    }
    let nested;
    let level = if let Some(query) = node.cast::<sys::Query>() {
        nested = QueryLevel::new(query.rtable(), Some(scope));
        &nested
    } else {
        scope
    };
    for k in super::children(node, false, Some(QTW_IGNORE_JOINALIASES))? {
        if col_use_walk(k, level, rti, attno, ok)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn replace_var_mut(
    n: Option<PgRef<'_, sys::Node>>,
    top_q: Option<PgRef<'_, sys::Query>>,
    e_rti: u32,
    collapsed_jrti: u32,
    e_att: i16,
    rep: Option<PgRef<'_, sys::Node>>,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    let Some(n) = n else { return Ok(0) };
    let n = n.as_ptr().cast::<PgNode>();
    if throwing::is_const_list(n) {
        return Ok(u64_p(n));
    }
    crate::plan::bridge::ast_helpers::mut_tree_with_depth(unsafe { PgRef::from_raw(n) }, depth, &|nd, d| {
        let nd_p = nd.as_ptr();
        let lvl = read::var_levelsup(nd_p) as i32;
        let varno = read::var_no(nd_p) as u32;
        let vatt = read::var_attno(nd_p) as i16;
        if lvl == d && varno == e_rti && vatt == e_att {
            let r = copy_object(crate::pg::opt_abi(rep))?;
            set::var_level(
                crate::pg::required_node(&crate::pg::node_ptr(r).cast())?,
                d as u64,
                read::var_location(crate::pg::planner_node(&nd_p)),
            );
            return Ok(Some(r));
        }
        if lvl == d && collapsed_jrti != 0 && varno == collapsed_jrti && vatt > 0 {
            let jr = rt_fetch(
                collapsed_jrti,
                crate::pg::planner_list(
                    &read::query_rtable(crate::pg::planner_node(&crate::pg::opt_abi(top_q).as_ptr().cast())).cast(),
                ),
            )
            .as_ptr()
            .cast::<sift_abi::PgList>()
            .cast::<PgNode>();
            let jvars = read::rte_joinaliasvars(crate::pg::planner_node(&jr)).cast();
            let r = copy_object(crate::pg::opt_abi(list_nth(crate::pg::planner_list(&jvars), i32::from(vatt) - 1)))?;
            let _ = crate::plan::host::pg::ast_increment_levels(crate::pg::node_ptr(r), d as i64, 0)?;
            let mut sub_d = d;
            return Ok(Some(replace_var_mut(
                unsafe { PgRef::from_raw((crate::pg::node_ptr(r)).cast()) },
                top_q,
                e_rti,
                collapsed_jrti,
                e_att,
                rep,
                &mut sub_d,
            )?));
        }
        Ok(Some(copy_object(nd)?))
    })
    .map(|node| u64_p(node.as_ptr()))
}

struct QueryLevel<'a> {
    parent: Option<&'a QueryLevel<'a>>,
    rtable: PgListRef<'a, sys::Node>,
    depth: u64,
}

fn cte_read_query(
    n: Option<PgRef<'_, sys::Node>>,
    name: Option<PgRef<'_, c_char>>,
    parent: Option<&QueryLevel<'_>>,
    read: &mut dyn FnMut(i32) -> Result<(), SiftError>,
    all: &mut bool,
) -> Result<(), SiftError> {
    let Some(query) = n.and_then(PgRef::cast::<sys::Query>) else { return Ok(()) };
    let scope = QueryLevel::new(query.rtable(), parent);
    let n = n.as_ptr().cast::<sift_abi::PgNode>();
    crate::plan::cte::tree_walk::deep_walk(n, Some(QTW_IGNORE_JOINALIASES), TAG_VAR, true, &mut |p| {
        let ast = sift_pg_sys::pg_ap_tags(read::node_tag(p) as i32)[0];
        cte_read_visit(unsafe { PgRef::from_raw(p.cast()) }, ast, name, &scope, read, all)
    })?;
    Ok(())
}

fn cte_read_visit(
    n: Option<PgRef<'_, sys::Node>>,
    ast: u8,
    name: Option<PgRef<'_, c_char>>,
    scope: &QueryLevel<'_>,
    read: &mut dyn FnMut(i32) -> Result<(), SiftError>,
    all: &mut bool,
) -> Result<WalkCtrl, SiftError> {
    if *all {
        return Ok(WalkCtrl::Stop);
    }
    if ast == 6 {
        let n = n.as_ptr().cast::<sift_abi::PgNode>();
        let varno = read::var_no(n) as u32;
        let vatt = read::var_attno(n) as i16;
        let lvl = read::var_levelsup(n);
        let Some(level) = scope.ancestor(lvl) else {
            return Ok(WalkCtrl::Skip);
        };
        let Some(rte) = level.rtable.get(varno.wrapping_sub(1) as usize) else { return Ok(WalkCtrl::Skip) };
        let rte = rte.as_ptr().cast::<PgNode>();
        let rk = read::rte_kind(crate::pg::planner_node(&rte)) as i32;
        let layout = sift_pg_sys::pg_layout();
        if rk == layout.rte_join {
            *all |= vatt <= 0 || lvl > 0;
            if !*all {
                let jvars = crate::plan::host::client::ptr_list_ptrs(read::rte_joinaliasvars(crate::pg::planner_node(
                    &rte.cast(),
                )));
                let idx = (i32::from(vatt) - 1) as usize;
                let target = jvars.get(idx).copied().unwrap_or(ptr::null_mut());
                crate::plan::cte::tree_walk::deep_walk(target, None, TAG_VAR, true, &mut |p| {
                    let ast = sift_pg_sys::pg_ap_tags(read::node_tag(p) as i32)[0];
                    cte_read_visit(unsafe { PgRef::from_raw(p.cast()) }, ast, name, scope, read, all)
                })?;
            }
        } else if rk == layout.rte_cte
            && read::rte_ctelevelsup(crate::pg::planner_node(&rte)) == level.depth
            && name.is_some_and(|s| {
                cstr_eq(
                    unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(
                            read::rte_ctename(crate::pg::planner_node(&rte)).cast(),
                        )
                    },
                    unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(s.as_ptr().cast()) },
                )
            })
        {
            *all |= vatt <= 0;
            read(i32::from(vatt).max(0))?;
        }
        return Ok(WalkCtrl::Skip);
    }
    if ast == 1 {
        cte_read_query(n, name, Some(scope), read, all)?;
        return Ok(WalkCtrl::Skip);
    }
    Ok(if ast == 23 { WalkCtrl::Skip } else { WalkCtrl::Recurse })
}

fn cte_rte_walk<'a>(
    n: Option<PgRef<'a, sys::Node>>,
    depth: &mut u32,
    pairs: &mut impl FnMut(PgRef<'a, sys::Node>, u32) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    let Some(node) = n else { return Ok(false) };
    let n = node.as_ptr().cast();
    if throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(crate::pg::planner_node(&n));
    if t == TAG_RTE {
        if read::rte_kind(crate::pg::planner_node(&n)) == 6 {
            pairs(node, *depth)?;
        }
        return Ok(false);
    }
    if t != TAG_QUERY {
        for k in super::children(node, false, None)? {
            if cte_rte_walk(k, depth, pairs)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    *depth += 1;
    let mut r = false;
    for k in super::children(node, false, Some(QTW_EXAMINE_RTES_BEFORE))? {
        if cte_rte_walk(k, depth, pairs)? {
            r = true;
            break;
        }
    }
    *depth -= 1;
    Ok(r)
}

fn check_constraint_rs(
    is_fk: bool,
    relid: u32,
    att: i16,
    confrel: u32,
    confatt: i16,
    eqop: u32,
    eqcoll: u32,
    opf: &mut u32,
    coll: &mut u32,
) -> Result<bool, SiftError> {
    if !is_fk && !unique_key::att_not_null_impl(relid, i32::from(att))? {
        return Ok(false);
    }
    if is_fk {
        let at = catalog::attribute_type(u64::from(relid), i64::from(att) as u64)?.0 as u32;
        let strat = catalog::operator_strategy(u64::from(eqop), u64::from(*opf), 0)?.0 as i32;
        let eq_img = safety::type_equal_image_impl(at, *coll)?;
        if strat != BTEQUAL_STRATEGY_NUMBER || !eq_img {
            return Ok(false);
        }
        if catalog::type_collatable(u64::from(at))? != 0 {
            let c1 = catalog::attribute_layout(u64::from(relid), i64::from(att) as u64)?.2 as u32;
            let c2 = catalog::attribute_layout(u64::from(confrel), i64::from(confatt) as u64)?.2 as u32;
            let det = catalog::deterministic(u64::from(c2))? != 0;
            if c1 != c2 || c2 != *coll || !det || (eqcoll != 0 && eqcoll != c2) {
                return Ok(false);
            }
        }
    }
    let o = catalog::constraint_info(
        u64::from(is_fk),
        u64::from(relid),
        i64::from(att) as u64,
        u64::from(confrel),
        i64::from(confatt) as u64,
        u64::from(eqop),
        u64::from(*opf),
        u64::from(*coll),
    )?;
    *opf = o.1 as u32;
    *coll = o.2 as u32;
    Ok(o.0 != 0)
}

impl<'pg> PkHost for PgCteHost<'pg> {
    fn subqueries(&self, q: NodeOpt<'pg>, outside_range_table: bool) -> Result<NodeOpt<'pg>, SiftError> {
        subqueries(q, outside_range_table)
    }

    fn join_eq_collation(&self, qual: NodeOpt<'pg>) -> Result<Option<u32>, SiftError> {
        let op = nodes::operator(crate::pg::tagged(qual).and_then(|node| node.cast()));
        let args = node_list(child(qual, FD_OPER_ARGS));
        let [l, r] = [0, 1].map(|i| args.get(i).as_ptr());
        let strict = catalog::operator_info(op[0])?[1] != 0;
        let same = read::var_type(l) == read::var_type(r)
            && read::var_typmod(l) == read::var_typmod(r)
            && read::var_collid(l) == read::var_collid(r);
        Ok((strict && same).then_some((op[2] >> 32) as u32))
    }

    fn entity_relation(&self, rte: NodeOpt<'pg>, anchor: bool) -> Result<Option<u32>, SiftError> {
        let r0 = nodes::rte(tagged(rte).and_then(PgRef::cast::<sys::RangeTblEntry>));
        let ts_null = ((r0[0] >> 20) & 1) == 0;
        let rk = ((r0[0] >> 8) & 0xFF) as u8;
        let inh = ((r0[0] >> 16) & 1) != 0;
        let relid = r0[1] as u32;
        let has_sub = inh && catalog::attribute_type(u64::from(relid), 0)?.1 != 0;
        let ok = ts_null
            && if !anchor {
                rk == RELKIND_RELATION && !(inh && has_sub) && !safety::relid_has_rls_impl(relid)?
            } else {
                (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE)
                    && !(rk == RELKIND_RELATION && inh && has_sub)
            };
        Ok(ok.then_some(relid))
    }

    fn single_used_column(&self, q: NodeOpt<'pg>, rti: u32) -> Result<Option<i16>, SiftError> {
        let Some(query) = tagged(q).and_then(PgRef::cast::<sys::Query>) else {
            return Ok(None);
        };
        let scope = QueryLevel::new(query.rtable(), None);
        let mut attno = 0i16;
        let mut ok = true;
        if let Some((_, _, Some(ge))) = group_entry(Some(query))
            && col_use_walk(Some(ge), &scope, rti, &mut attno, &mut ok)?
        {
            ok = false;
        } else {
            for k in super::children(query.node(), false, Some(QTW_IGNORE_JOINALIASES))? {
                if col_use_walk(k, &scope, rti, &mut attno, &mut ok)? {
                    break;
                }
            }
        }
        Ok((ok && attno != 0).then_some(attno))
    }

    fn unique_key(&self, relid: u32, att: i16) -> Result<Option<(u32, u32)>, SiftError> {
        let (mut opf, mut coll) = (0u32, 0u32);
        let ok = check_constraint_rs(false, relid, att, 0, 0, 0, 0, &mut opf, &mut coll)?;
        Ok(ok.then_some((opf, coll)))
    }

    fn foreign_key(&self, key: ForeignKey) -> Result<Option<bool>, SiftError> {
        let (mut opf, mut coll) = (key.opfamily, key.key_coll);
        let ForeignKey { anchor_relid, entity_relid, anchor_att, entity_att, opno, coll: eqcoll, .. } = key;
        let ok = check_constraint_rs(
            true,
            anchor_relid,
            anchor_att,
            entity_relid,
            entity_att,
            opno,
            eqcoll,
            &mut opf,
            &mut coll,
        )?;
        if !ok {
            return Ok(None);
        }
        Ok(Some(unique_key::att_not_null_impl(anchor_relid, i32::from(anchor_att))?))
    }

    fn set_from(&self, from: NodeOpt<'pg>, items: &[NodeOpt<'pg>], quals: &[NodeOpt<'pg>]) -> Result<(), SiftError> {
        set::from_items(from, pg_list_from(items.iter().copied())?);
        set::from_quals(crate::pg::required_node(&from.as_ptr())?, explicit_and(quals)?);
        Ok(())
    }

    fn set_join_arms(&self, join: NodeOpt<'pg>, larg: NodeOpt<'pg>, rarg: NodeOpt<'pg>) -> Result<(), SiftError> {
        set::join_args(crate::pg::required_node(&join.as_ptr().cast())?, u64_p(larg.as_ptr()), u64_p(rarg.as_ptr()));
        Ok(())
    }

    fn set_join_quals(&self, join: NodeOpt<'pg>, quals: &[NodeOpt<'pg>]) -> Result<(), SiftError> {
        set::join_quals(crate::pg::required_node(&join.as_ptr())?, explicit_and(quals)?);
        Ok(())
    }

    fn set_join_left(&self, join: NodeOpt<'pg>, larg: NodeOpt<'pg>) -> Result<(), SiftError> {
        let rarg = read::join_right(crate::pg::tagged(join).and_then(|node| node.cast()));
        set::join_args(crate::pg::required_node(&join.as_ptr().cast())?, u64_p(larg.as_ptr()), u64_p(rarg));
        Ok(())
    }

    fn finish_strip(
        &self,
        q: NodeOpt<'pg>,
        jointree: NodeOpt<'pg>,
        strip: Strip<NodeOpt<'pg>>,
    ) -> Result<(), SiftError> {
        let query = tagged(q)
            .and_then(PgRef::cast::<sys::Query>)
            .ok_or_else(|| SiftError::invalid("the stripped level is no query"))?;
        let replacement = tagged(strip.replacement);
        let a_p = q.as_ptr();
        set::jointree(crate::pg::required_node(&a_p)?, jointree.as_ptr());
        let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_JOINALIASES;
        let mut depth = 0i32;
        let replace = |n, depth: &mut i32| {
            replace_var_mut(n, Some(query), strip.rti, strip.collapsed_jrti, strip.att, replacement, depth)
        };
        let kids = super::children(query.node(), true, Some(flags))?;
        let mut nkids = Vec::with_capacity(kids.len());
        for k in kids {
            nkids.push(replace(k, &mut depth)?);
        }
        let _ = query_replace_kids(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(a_p) }, &mut nkids, flags)?;
        for rte in query.rtable().iter().flatten().filter_map(PgRef::cast::<sys::RangeTblEntry>) {
            if rte.rtekind() != sys::RTEKind::RTE_JOIN {
                continue;
            }
            let vars = child(crate::pg::opt_abi(Some(rte)), FD_RTE_JOINALIASVARS);
            if vars.is_some() {
                let replaced = replace(tagged(vars), &mut depth)?;
                // SAFETY: the mutator returns the rebuilt alias list.
                let replaced = unsafe { PgListRef::from_raw(crate::pg::node_ptr(replaced).cast()) };
                set::join_alias_vars(rte, replaced, None);
            }
        }
        if let Some((_, entry, Some(ge))) = group_entry(Some(query)) {
            set::group_exprs(entry, replace(Some(ge), &mut depth)?);
        }
        if strip.need_not_null {
            let nt = make_null_test(copy_object(strip.replacement)?, true, -1)?;
            let q0 =
                read::from_quals(crate::pg::planner_node(&read::query_jointree(crate::pg::planner_node(&a_p)).cast()));
            set::query_quals(
                crate::pg::required_node(&a_p)?,
                make_ands_explicit(lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((make_ands_implicit(q0.cast())?).cast()) },
                    nt,
                )?)?,
            );
        }
        Ok(())
    }

    fn cte_reads(&self, owner: NodeOpt<'pg>, cte: NodeOpt<'pg>) -> Result<(bool, NodeOpt<'pg>), SiftError> {
        let (mut reads, mut all) = (None, false);
        let name = leaf::node_name(cte);
        let mut read = |att: i32| {
            reads = expressions::bitmap_add(reads, att as u64)?;
            Ok(())
        };
        cte_read_query(tagged(owner), name, None, &mut read, &mut all)?;
        Ok((all, reads))
    }

    fn cte_inlining(&self, cte: NodeOpt<'pg>) -> Result<(bool, NodeOpt<'pg>, i64), SiftError> {
        let ct = nodes::cte(u64_p(cte.as_ptr()));
        let mat = ct[2] & 0xFF;
        let rec = ((ct[2] >> 8) & 1) != 0;
        let refcount = ct[3] as i64;
        let inlines = !rec && (mat == 2 || (mat == 0 && refcount as i32 == 1));
        Ok((inlines, child(cte, leaf::FD_CTE_QUERY), refcount))
    }

    fn cte_range_entries(&self, root: NodeOpt<'pg>, depth: u32) -> Result<Vec<(NodeOpt<'pg>, u32)>, SiftError> {
        let mut depth = depth;
        let mut entries = Vec::new();
        cte_rte_walk(tagged(root), &mut depth, &mut |node, depth| {
            entries.push((crate::pg::opt_abi(Some(node)), depth));
            Ok(())
        })?;
        Ok(entries)
    }

    fn returns_set(&self, target: NodeOpt<'pg>) -> Result<bool, SiftError> {
        Ok(throwing::returns_set(read::tle_expr(crate::pg::tagged(target).and_then(|node| node.cast())).cast())? != 0)
    }

    fn null_target(&self, target: NodeOpt<'pg>) -> Result<(), SiftError> {
        let (et, etm, ec) = expr_type_mod_coll(unsafe {
            sift_pg_base::pg::borrow::PgRef::from_raw(
                read::tle_expr(crate::pg::tagged(target).and_then(|node| node.cast())).cast(),
            )
        })?;
        set::target_expr(crate::pg::required_node(&target.as_ptr())?, make_null_const(et, etm, ec)?);
        Ok(())
    }
}

fn explicit_and(quals: &[NodeOpt<'_>]) -> Result<u64, SiftError> {
    let list = pg_list_from(quals.iter().copied())?;
    if list.is_none() {
        return Ok(0);
    }
    make_ands_explicit(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(list.as_ptr().cast()) })
}

pub(crate) fn pk_strip_impl(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, SiftError> {
    run_pk_strip(&PgCteHost::default(), crate::pg::opt_abi(q))
}
