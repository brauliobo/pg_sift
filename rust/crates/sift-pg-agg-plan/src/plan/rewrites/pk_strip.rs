//! Rust implementation of `pk_strip` (`sift_agg_pk_strip`), replacing
//! `src/host_pg/agg_plan_pl_pk_strip.c`.

#![cfg(feature = "host-pg")]

use crate::ile::{safety, unique_key};
use crate::plan::host::fields;
use crate::plan::host::rewrite::{catalog, throwing};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg as sys;

use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;

use crate::plan::abi::rewrite::{
    QTW_DONT_COPY_QUERY, QTW_IGNORE_JOINALIASES, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_RTE as TAG_RTE, REWRITE_TAG_VAR as TAG_VAR,
};
use crate::plan::bridge::ast_helpers::group_exprs_ptr;
use crate::plan::bridge::pg::{
    bms_add_member, bms_is_empty, copy_object, cstr_eq, expr_type_mod_coll, lappend, list_first, list_len, list_nth,
    make_ands_explicit, make_ands_implicit, make_null_const, make_null_test, query_kids, query_replace_kids, rt_fetch,
    tag_of,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
use crate::plan::cte::tree::WalkCtrl;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;

impl<'a> QueryLevel<'a> {
    fn new(rtable: PgListRef<'a, sys::RangeTblEntry>, parent: Option<&'a Self>) -> Self {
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
    let n = node.as_ptr().cast::<sift_abi::PgNode>();
    if !*ok {
        return Ok(false);
    }
    if throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(n);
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
            let rt = level.rtable.as_ptr().cast();
            if varno >= 1 && (varno as i32) <= list_len(rt) {
                let jr = rt_fetch(varno, rt)?.cast::<sift_abi::PgNode>();
                if read::rte_kind(jr) == 3 {
                    let jvars = read::rte_joinaliasvars(jr).cast();
                    if vatt <= 0 || i32::from(vatt) > list_len(jvars) {
                        *ok = false;
                        return Ok(true);
                    }
                    return col_use_walk(
                        unsafe { PgRef::from_raw((list_nth(jvars, i32::from(vatt) - 1)?).cast()) },
                        level,
                        rti,
                        attno,
                        ok,
                    );
                }
            }
        }
        return Ok(false);
    }
    let nested;
    let level = if t == TAG_QUERY {
        nested = QueryLevel::new(unsafe { PgListRef::from_raw(read::query_rtable(n).cast()) }, Some(scope));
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
    let n = n.as_ptr().cast::<sift_abi::PgNode>();
    if throwing::is_const_list(n) {
        return Ok(u64_p(n));
    }
    crate::plan::bridge::ast_helpers::mut_tree_with_depth(n, depth, &|nd, d| {
        let nd_p = nd;
        let lvl = read::var_levelsup(nd_p) as i32;
        let varno = read::var_no(nd_p) as u32;
        let vatt = read::var_attno(nd_p) as i16;
        if lvl == d && varno == e_rti && vatt == e_att {
            let r = copy_object(super::node_ptr(rep))?;
            set::var_level(crate::pg::node_ptr(r), d as u64, read::var_location(nd_p));
            return Ok(Some(r));
        }
        if lvl == d && collapsed_jrti != 0 && varno == collapsed_jrti && vatt > 0 {
            let jr =
                rt_fetch(collapsed_jrti, read::query_rtable(super::node_ptr(top_q)).cast())?.cast::<sift_abi::PgNode>();
            let jvars = read::rte_joinaliasvars(jr).cast();
            let r = copy_object(list_nth(jvars, i32::from(vatt) - 1)?.cast())?;
            let _ = throwing::increment_levels(r, d as i64 as u64, 0)?;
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
        Ok(Some(copy_object(nd_p)?))
    })
}

struct QueryLevel<'a> {
    parent: Option<&'a QueryLevel<'a>>,
    rtable: PgListRef<'a, sys::RangeTblEntry>,
    depth: u64,
}

struct CteReadVisitor<'a> {
    name: Option<&'a core::ffi::CStr>,
    scope: &'a QueryLevel<'a>,
    read: &'a mut dyn FnMut(i32) -> Result<(), SiftError>,
    all: &'a mut bool,
}

impl crate::plan::cte::tree_walk::WalkVisitor for CteReadVisitor<'_> {
    #[inline(always)]
    fn visit(&mut self, p: *mut sift_abi::PgNode) -> Result<WalkCtrl, SiftError> {
        let ast = sift_pg_sys::pg_ap_tags(read::node_tag(p) as i32)[0];
        self.visit_tagged(p, ast)
    }

    #[inline(always)]
    fn visit_tagged(&mut self, p: *mut sift_abi::PgNode, ast: u8) -> Result<WalkCtrl, SiftError> {
        cte_read_visit(unsafe { PgRef::from_raw(p.cast()) }, ast, self.name, self.scope, self.read, self.all)
    }
}

fn cte_read_query(
    n: Option<PgRef<'_, sys::Node>>,
    name: Option<&core::ffi::CStr>,
    parent: Option<&QueryLevel<'_>>,
    read: &mut dyn FnMut(i32) -> Result<(), SiftError>,
    all: &mut bool,
) -> Result<(), SiftError> {
    let n = super::node_ptr(n);
    let scope = QueryLevel::new(unsafe { PgListRef::from_raw(read::query_rtable(n).cast()) }, parent);
    crate::plan::cte::tree_walk::deep_walk_with(
        n,
        Some(QTW_IGNORE_JOINALIASES),
        TAG_VAR,
        true,
        CteReadVisitor { name, scope: &scope, read, all },
    )?;
    Ok(())
}

fn cte_read_visit(
    n: Option<PgRef<'_, sys::Node>>,
    ast: u8,
    name: Option<&core::ffi::CStr>,
    scope: &QueryLevel<'_>,
    read: &mut dyn FnMut(i32) -> Result<(), SiftError>,
    all: &mut bool,
) -> Result<WalkCtrl, SiftError> {
    if *all {
        return Ok(WalkCtrl::Stop);
    }
    if ast == 6 {
        let n = super::node_ptr(n);
        let varno = read::var_no(n) as u32;
        let vatt = read::var_attno(n) as i16;
        let lvl = read::var_levelsup(n);
        let Some(level) = scope.ancestor(lvl) else {
            return Ok(WalkCtrl::Skip);
        };
        let Some(rte) = level.rtable.get(varno.wrapping_sub(1) as usize) else { return Ok(WalkCtrl::Skip) };
        let rte = rte.as_ptr().cast::<sift_abi::PgNode>();
        let rk = read::rte_kind(rte) as i32;
        let layout = sift_pg_sys::pg_layout();
        if rk == layout.rte_join {
            *all |= vatt <= 0 || lvl > 0;
            if !*all {
                let jvars = crate::plan::host::client::ptr_list_ptrs(read::rte_joinaliasvars(rte));
                let idx = (i32::from(vatt) - 1) as usize;
                let target = jvars.get(idx).copied().unwrap_or(ptr::null_mut());
                crate::plan::cte::tree_walk::deep_walk_with(
                    target,
                    None,
                    TAG_VAR,
                    true,
                    CteReadVisitor { name, scope, read, all },
                )?;
            }
        } else if rk == layout.rte_cte
            && read::rte_ctelevelsup(rte) == level.depth
            && name.is_some_and(|s| cstr_eq(read::rte_ctename(rte).cast(), s.as_ptr().cast_mut().cast()))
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

fn cte_rte_walk(
    n: Option<PgRef<'_, sys::Node>>,
    depth: &mut u32,
    pairs: &mut impl FnMut(PgRef<'_, sys::Node>, u32) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    let Some(node) = n else { return Ok(false) };
    let n = node.as_ptr().cast();
    if throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_RTE {
        if read::rte_kind(n) == 6 {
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

fn pk_ext_dispatch(
    op: u32,
    a: u64,
    b: u64,
    c: i32,
    in_u64: &[u64],
    _in_i32: &[i32],
    _io_u8: &mut [u8],
) -> Result<[u64; 4], SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let mut out = [0u64; 4];
        let a_p = crate::pg::node_ptr(a);
        let b_p = crate::pg::node_ptr(b);
        match op {
            400 => {
                let scope = QueryLevel::new(PgListRef::from_raw(read::query_rtable(a_p).cast()), None);
                let mut attno = 0i16;
                let mut ok = true;
                let gep = sift_pg_base::pg::borrow::PgRef::from_raw(a_p.cast())
                    .map_or(core::ptr::null_mut(), group_exprs_ptr);
                let ge = if !gep.is_null() { (*gep).cast::<sift_abi::PgNode>() } else { ptr::null_mut() };
                if !ge.is_null() && col_use_walk(PgRef::from_raw(ge.cast()), &scope, b as u32, &mut attno, &mut ok)? {
                    ok = false;
                } else {
                    for k in query_kids(a_p, false, QTW_IGNORE_JOINALIASES)? {
                        if col_use_walk(PgRef::from_raw(k.cast()), &scope, b as u32, &mut attno, &mut ok)? {
                            break;
                        }
                    }
                }
                out[0] = u64::from(ok && attno != 0);
                out[1] = u64::from(attno as u16);
            }
            401 => {
                let r0 = nodes::rte(a_p);
                let ts_null = ((r0[0] >> 20) & 1) == 0;
                let rk = ((r0[0] >> 8) & 0xFF) as u8;
                let inh = ((r0[0] >> 16) & 1) != 0;
                let relid = r0[1] as u32;
                let has_sub = if inh { catalog::attribute_type(u64::from(relid), 0)?.1 != 0 } else { false };
                let ok = ts_null
                    && if c == 0 {
                        rk == RELKIND_RELATION && !(inh && has_sub) && !safety::relid_has_rls_impl(relid)?
                    } else {
                        (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE)
                            && !(rk == RELKIND_RELATION && inh && has_sub)
                    };
                out[0] = u64::from(ok);
                out[1] = u64::from(relid);
            }
            402 => {
                let eo = nodes::operator(a_p);
                let args = crate::pg::node_ptr(eo[3]);
                let l = list_first(args)?.cast::<sift_abi::PgNode>();
                let r = list_nth(args, 1)?.cast::<sift_abi::PgNode>();
                let strict = catalog::operator_info(eo[0])?[1] != 0;
                out[0] = u64::from(
                    strict
                        && read::var_type(l) == read::var_type(r)
                        && read::var_typmod(l) == read::var_typmod(r)
                        && read::var_collid(l) == read::var_collid(r),
                );
                out[1] = eo[2] >> 32;
            }
            403 => {
                let (mut opf, mut coll) = (0u32, 0u32);
                let ok = check_constraint_rs(false, a as u32, b as i16, 0, 0, 0, 0, &mut opf, &mut coll)?;
                out = [u64::from(ok), u64::from(opf), u64::from(coll), 0];
            }
            404 => {
                let (mut opf, mut coll) = (in_u64[4] as u32, in_u64[5] as u32);
                let ok = check_constraint_rs(
                    true,
                    a as u32,
                    in_u64[0] as i16,
                    b as u32,
                    in_u64[1] as i16,
                    in_u64[2] as u32,
                    in_u64[3] as u32,
                    &mut opf,
                    &mut coll,
                )?;
                let nn = ok && unique_key::att_not_null_impl(a as u32, i32::from(in_u64[0] as i16))?;
                out[0] = u64::from(ok);
                out[1] = u64::from(nn);
            }
            405 => {
                let (mut nl, mut nq) = (ptr::null_mut::<c_void>(), ptr::null_mut::<c_void>());
                let nb = b as usize;
                for i in 0..nb {
                    nl = lappend(nl.cast(), in_u64[i])?.cast();
                }
                for i in 0..c as usize {
                    nq = lappend(nq.cast(), in_u64[nb + i])?.cast();
                }
                set::from_items(a_p, nl.cast());
                set::from_quals(a_p, if !nq.is_null() { make_ands_explicit(nq.cast())? } else { 0 });
            }
            406 => {
                if c == 0 {
                    set::join_args(a_p, b, in_u64[0]);
                } else if c == 1 {
                    let mut rem = ptr::null_mut::<sift_abi::PgNode>();
                    for &x in in_u64 {
                        rem = lappend(rem.cast(), x)?.cast();
                    }
                    set::join_quals(a_p, if !rem.is_null() { make_ands_explicit(rem.cast())? } else { 0 });
                } else {
                    let rarg = read::join_right(a_p);
                    set::join_args(a_p, b, u64_p(rarg));
                }
            }
            407 => {
                let (e_rti, e_att, cjrti, av) =
                    (in_u64[0] as u32, in_u64[1] as i16, in_u64[2] as u32, crate::pg::node_ptr(in_u64[3]));
                set::jointree(a_p, b_p);
                let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_JOINALIASES;
                let mut depth = 0i32;
                let kids = query_kids(a_p, true, flags)?;
                let mut nkids = Vec::with_capacity(kids.len());
                for k in kids {
                    nkids.push(replace_var_mut(
                        PgRef::from_raw(k.cast()),
                        PgRef::from_raw(a_p.cast()),
                        e_rti,
                        cjrti,
                        e_att,
                        PgRef::from_raw(av.cast()),
                        &mut depth,
                    )?);
                }
                let _ = query_replace_kids(a_p, &nkids, flags)?;
                for rte in sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(read::query_rtable(a_p).cast()) {
                    if read::rte_kind(rte) == 3 {
                        let jv = read::rte_joinaliasvars(rte).cast::<sift_abi::PgNode>();
                        if !jv.is_null() {
                            let njv = replace_var_mut(
                                PgRef::from_raw(jv.cast()),
                                PgRef::from_raw(a_p.cast()),
                                e_rti,
                                cjrti,
                                e_att,
                                PgRef::from_raw(av.cast()),
                                &mut depth,
                            )?;
                            set::join_alias_vars(rte, njv, u64::MAX);
                        }
                    }
                }
                let gep = sift_pg_base::pg::borrow::PgRef::from_raw(a_p.cast())
                    .map_or(core::ptr::null_mut(), group_exprs_ptr);
                if !gep.is_null() {
                    let ge = (*gep).cast::<sift_abi::PgNode>();
                    if !ge.is_null() {
                        let nge = crate::pg::node_ptr(replace_var_mut(
                            PgRef::from_raw(ge.cast()),
                            PgRef::from_raw(a_p.cast()),
                            e_rti,
                            cjrti,
                            e_att,
                            PgRef::from_raw(av.cast()),
                            &mut depth,
                        )?);
                        *gep = nge.cast();
                    }
                }
                if c != 0 {
                    let nt = make_null_test(copy_object(av)?, true, -1)?;
                    let jt = read::query_jointree(a_p);
                    let q0 = read::from_quals(jt);
                    let nq = make_ands_explicit(lappend(make_ands_implicit(q0.cast())?, nt)?)?;
                    set::query_quals(a_p, nq);
                }
            }
            408 => {
                let name = crate::pg::node_ptr(nodes::cte(b)[0]);
                let (mut read, mut all) = (ptr::null_mut::<sift_abi::PgNode>(), false);
                let name = (!name.is_null()).then(|| core::ffi::CStr::from_ptr(name.cast()));
                cte_read_query(
                    PgRef::from_raw(a_p.cast()),
                    name,
                    None,
                    &mut |att| {
                        read = bms_add_member(read, att)?;
                        Ok(())
                    },
                    &mut all,
                )?;
                out[0] = u64::from(all);
                out[1] = u64_p(read);
            }
            409 => {
                let ct = nodes::cte(a);
                let mat = ct[2] & 0xFF;
                let rec = ((ct[2] >> 8) & 1) != 0;
                let rc = ct[3] as i64 as i32;
                out[0] = u64::from(!rec && (mat == 2 || (mat == 0 && rc == 1)));
                out[1] = ct[1];
                out[2] = ct[3];
            }
            410 => {
                let mut depth = b as u32;
                let mut pairs = ptr::null_mut::<sift_abi::PgNode>();
                let _ = cte_rte_walk(PgRef::from_raw(a_p.cast()), &mut depth, &mut |node, depth| {
                    pairs = lappend(pairs, node.as_ptr() as u64)?;
                    pairs = lappend(pairs, u64::from(depth))?;
                    Ok(())
                })?;
                out[0] = u64_p(pairs);
            }
            411 => {
                let expr = read::tle_expr(a_p).cast::<sift_abi::PgNode>();
                if c == 0 {
                    out[0] = u64::from(throwing::returns_set(expr)? == 0);
                } else {
                    let (et, etm, ec) = expr_type_mod_coll(expr)?;
                    set::target_expr(a_p, make_null_const(et, etm, ec)?);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub(crate) fn pk_strip_impl(q: Option<PgRef<'_, sys::Query>>) -> Result<bool, SiftError> {
    let q = super::node_ptr(q);

    if q.is_null() || (nodes::query(q)[0] & 1) == 0 {
        return Ok(false);
    }
    PlanRestHost::run_query_entry(6, &pk_ext_dispatch, q)
}
