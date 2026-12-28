//! Rust implementation of `pk_strip` (`sift_agg_pk_strip`), replacing
//! `src/host_pg/agg_plan_pl_pk_strip.c`.

#![cfg(feature = "host-pg")]

use crate::ile::safety;
use crate::ile::safety_pred;
use crate::ile::unique_key;
use crate::plan::cte::leaf;
use crate::plan::host::fields;
use crate::plan::host::rewrite::catalog;
use crate::plan::host::rewrite::throwing;
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;

use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;

use crate::plan::abi::rewrite::{
    QTW_DONT_COPY_QUERY, QTW_IGNORE_JOINALIASES, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION,
    REWRITE_TAG_QUERY as TAG_QUERY, REWRITE_TAG_RTE as TAG_RTE, REWRITE_TAG_VAR as TAG_VAR,
};
use crate::plan::bridge::ast_helpers::group_exprs_ptr;
use crate::plan::bridge::pg::bms_add_member;
use crate::plan::bridge::pg::bms_is_empty;
use crate::plan::bridge::pg::copy_object;
use crate::plan::bridge::pg::cstr_eq;
use crate::plan::bridge::pg::expr_kids;
use crate::plan::bridge::pg::expr_type_mod_coll;
use crate::plan::bridge::pg::lappend;
use crate::plan::bridge::pg::list_len;
use crate::plan::bridge::pg::list_nth;
use crate::plan::bridge::pg::make_ands_explicit;
use crate::plan::bridge::pg::make_ands_implicit;
use crate::plan::bridge::pg::make_null_const;
use crate::plan::bridge::pg::make_null_test;
use crate::plan::bridge::pg::query_kids;
use crate::plan::bridge::pg::query_replace_kids;
use crate::plan::bridge::pg::rt_fetch;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
use crate::plan::cte::tree::WalkCtrl;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;

impl<'a> QueryLevel<'a> {
    fn new(query: *mut sift_abi::PgNode, parent: Option<&'a Self>) -> Self {
        Self {
            parent,
            rtable: read::query_rtable(query).cast(),
            depth: parent.map_or(0, |p| p.depth + 1),
        }
    }

    fn ancestor(&self, levels: u64) -> Option<&Self> {
        (0..levels).try_fold(self, |level, _| level.parent)
    }
}

fn col_use_walk(
    n: *mut sift_abi::PgNode,
    scope: &QueryLevel<'_>,
    rti: u32,
    attno: &mut i16,
    ok: &mut bool,
) -> Result<bool, SiftError> {
    if n.is_null() || !*ok {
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
                || !bms_is_empty(crate::plan::host::client::fd_get(
                    n,
                    fields::FD_VAR_VARNULLINGRELS,
                ))
                || (*attno != 0 && vatt != *attno)
            {
                *ok = false;
                return Ok(true);
            }
            *attno = vatt;
        } else if let Some(level) = scope.ancestor(lvl) {
            let rt = level.rtable;
            if varno >= 1 && (varno as i32) <= list_len(rt) {
                let jr = rt_fetch(varno, rt)?.cast::<sift_abi::PgNode>();
                if read::rte_kind(jr) == 3 {
                    let jvars = nodes::rte_join(jr)[0] as usize as *mut sift_abi::PgNode;
                    if vatt <= 0 || i32::from(vatt) > list_len(jvars) {
                        *ok = false;
                        return Ok(true);
                    }
                    return col_use_walk(
                        list_nth(jvars, i32::from(vatt) - 1)?.cast(),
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
    let (level, kids) = if t == TAG_QUERY {
        nested = QueryLevel::new(n, Some(scope));
        (&nested, query_kids(n, false, QTW_IGNORE_JOINALIASES)?)
    } else {
        (scope, expr_kids(n, false)?)
    };
    for k in kids {
        if col_use_walk(k as usize as *mut sift_abi::PgNode, level, rti, attno, ok)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn replace_var_mut(
    n: u64,
    top_q: u64,
    e_rti: u32,
    collapsed_jrti: u32,
    e_att: i16,
    rep: *mut sift_abi::PgNode,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if throwing::is_const_list(n as usize as *mut sift_abi::PgNode) {
        return Ok(n);
    }
    crate::plan::bridge::ast_helpers::mut_tree_with_depth(
        n as usize as *mut sift_abi::PgNode,
        depth,
        &|nd, d| {
            let lvl = read::var_levelsup(nd as usize as *mut sift_abi::PgNode) as i32;
            let varno = read::var_no(nd as usize as *mut sift_abi::PgNode) as u32;
            let vatt = read::var_attno(nd as usize as *mut sift_abi::PgNode) as i16;
            if lvl == d && varno == e_rti && vatt == e_att {
                let r = copy_object(rep)?;
                set::var_level(
                    r as usize as *mut sift_abi::PgNode,
                    d as u64,
                    read::var_location(nd as usize as *mut sift_abi::PgNode),
                );
                return Ok(Some(r));
            }
            if lvl == d && collapsed_jrti != 0 && varno == collapsed_jrti && vatt > 0 {
                let jr = rt_fetch(
                    collapsed_jrti,
                    read::query_rtable(top_q as usize as *mut sift_abi::PgNode).cast(),
                )?
                .cast::<sift_abi::PgNode>();
                let jvars = nodes::rte_join(jr)[0] as usize as *mut sift_abi::PgNode;
                let r = copy_object(list_nth(jvars, i32::from(vatt) - 1)?.cast())?;
                let _ = throwing::increment_levels(r, d as i64 as u64, 0)?;
                let mut sub_d = d;
                return Ok(Some(replace_var_mut(
                    r,
                    top_q,
                    e_rti,
                    collapsed_jrti,
                    e_att,
                    rep,
                    &mut sub_d,
                )?));
            }
            Ok(Some(copy_object(nd as usize as *mut sift_abi::PgNode)?))
        },
    )
}

struct QueryLevel<'a> {
    parent: Option<&'a QueryLevel<'a>>,
    rtable: *mut sift_abi::PgNode,
    depth: u64,
}

struct CteReadVisitor<'a> {
    name: *mut sift_abi::PgNode,
    scope: &'a QueryLevel<'a>,
    read: &'a mut *mut sift_abi::PgNode,
    all: &'a mut bool,
}

impl crate::plan::cte::tree_walk::WalkVisitor for CteReadVisitor<'_> {
    #[inline(always)]
    fn visit(&mut self, x: u64) -> Result<WalkCtrl, SiftError> {
        let p = crate::plan::join::pg::p_u64(x);
        let ast = sift_pg_sys::pg_ap_tags(read::node_tag(p) as i32)[0];
        cte_read_visit(p, ast, self.name, self.scope, self.read, self.all)
    }

    #[inline(always)]
    fn visit_tagged(&mut self, x: u64, ast: u8) -> Result<WalkCtrl, SiftError> {
        let p = crate::plan::join::pg::p_u64(x);
        cte_read_visit(p, ast, self.name, self.scope, self.read, self.all)
    }
}

fn cte_read_query(
    n: *mut sift_abi::PgNode,
    name: *mut sift_abi::PgNode,
    parent: Option<&QueryLevel<'_>>,
    read: &mut *mut sift_abi::PgNode,
    all: &mut bool,
) -> Result<(), SiftError> {
    let scope = QueryLevel::new(n, parent);
    crate::plan::cte::tree_walk::deep_walk_with(
        crate::plan::join::pg::u64_p(n),
        Some(QTW_IGNORE_JOINALIASES),
        TAG_VAR,
        true,
        CteReadVisitor {
            name,
            scope: &scope,
            read,
            all,
        },
    )?;
    Ok(())
}

fn cte_read_visit(
    n: *mut sift_abi::PgNode,
    ast: u8,
    name: *mut sift_abi::PgNode,
    scope: &QueryLevel<'_>,
    read: &mut *mut sift_abi::PgNode,
    all: &mut bool,
) -> Result<WalkCtrl, SiftError> {
    if *all {
        return Ok(WalkCtrl::Stop);
    }
    if ast == 6 {
        let varno = read::var_no(n) as u32;
        let vatt = read::var_attno(n) as i16;
        let lvl = read::var_levelsup(n);
        let Some(level) = scope.ancestor(lvl) else {
            return Ok(WalkCtrl::Skip);
        };
        let rts = crate::plan::host::client::ptr_list_ptrs(level.rtable.cast());
        if varno < 1 || (varno as usize) > rts.len() {
            return Ok(WalkCtrl::Skip);
        }
        let rte = rts[(varno - 1) as usize];
        let rk = read::rte_kind(rte) as i32;
        let layout = sift_pg_sys::pg_layout();
        if rk == layout.rte_join {
            *all |= vatt <= 0 || lvl > 0;
            if !*all {
                let jvars = crate::plan::host::client::ptr_list_ptrs(read::rte_joinaliasvars(rte));
                let idx = (i32::from(vatt) - 1) as usize;
                let target = jvars.get(idx).copied().unwrap_or(ptr::null_mut());
                crate::plan::cte::tree_walk::deep_walk_with(
                    crate::plan::join::pg::u64_p(target),
                    None,
                    TAG_VAR,
                    true,
                    CteReadVisitor {
                        name,
                        scope,
                        read,
                        all,
                    },
                )?;
            }
        } else if rk == layout.rte_cte
            && read::rte_ctelevelsup(rte) == level.depth
            && cstr_eq(read::rte_ctename(rte).cast(), name)
        {
            *all |= vatt <= 0;
            *read = bms_add_member(*read, i32::from(vatt).max(0))?;
        }
        return Ok(WalkCtrl::Skip);
    }
    if ast == 1 {
        cte_read_query(n, name, Some(scope), read, all)?;
        return Ok(WalkCtrl::Skip);
    }
    Ok(if ast == 23 {
        WalkCtrl::Skip
    } else {
        WalkCtrl::Recurse
    })
}

fn cte_rte_walk(
    n: u64,
    depth: &mut u32,
    pairs: &mut *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if throwing::is_const_list(n as usize as *mut sift_abi::PgNode) {
        return Ok(false);
    }
    let t = tag_of(n as usize as *mut sift_abi::PgNode);
    if t == TAG_RTE {
        if read::rte_kind(n as usize as *mut sift_abi::PgNode) == 6 {
            *pairs = lappend(*pairs, n)?;
            *pairs = lappend(*pairs, u64::from(*depth))?;
        }
        return Ok(false);
    }
    if t != TAG_QUERY {
        for k in expr_kids(n as usize as *mut sift_abi::PgNode, false)? {
            if cte_rte_walk(k, depth, pairs)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    *depth += 1;
    let mut r = false;
    for k in query_kids(
        n as usize as *mut sift_abi::PgNode,
        false,
        QTW_EXAMINE_RTES_BEFORE,
    )? {
        if cte_rte_walk(k, depth, pairs)? {
            r = true;
            break;
        }
    }
    *depth -= 1;
    Ok(r)
}

struct CheckConstraintRsArgs<'a0, 'a1> {
    is_fk: bool,
    relid: u32,
    att: i16,
    confrel: u32,
    confatt: i16,
    eqop: u32,
    eqcoll: u32,
    opf: &'a0 mut u32,
    coll: &'a1 mut u32,
}
fn check_constraint_rs(
    CheckConstraintRsArgs {
        is_fk,
        relid,
        att,
        confrel,
        confatt,
        eqop,
        eqcoll,
        opf,
        coll,
    }: CheckConstraintRsArgs<'_, '_>,
) -> Result<bool, SiftError> {
    if !is_fk && !unique_key::att_not_null_impl(relid, i32::from(att))? {
        return Ok(false);
    }
    if is_fk {
        let at = catalog::attribute_type(u64::from(relid), i64::from(att) as u64)?.0 as u32;
        let strat = catalog::operator_strategy(u64::from(eqop), u64::from(*opf), 0)?.0 as i32;
        let eq_img = safety_pred::type_equal_image_impl(at, *coll)?;
        if strat != BTEQUAL_STRATEGY_NUMBER || !eq_img {
            return Ok(false);
        }
        if catalog::type_collatable(u64::from(at))? != 0 {
            let c1 = catalog::attribute_layout(u64::from(relid), i64::from(att) as u64)?.2 as u32;
            let c2 =
                catalog::attribute_layout(u64::from(confrel), i64::from(confatt) as u64)?.2 as u32;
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
        match op {
            400 => {
                let scope = QueryLevel::new(a as usize as *mut sift_abi::PgNode, None);
                let mut attno = 0i16;
                let mut ok = true;
                let gep = group_exprs_ptr(a as *const sift_pg_sys::Query);
                let ge = if !gep.is_null() {
                    (*gep).cast::<sift_abi::PgNode>()
                } else {
                    ptr::null_mut::<c_void>().cast()
                };
                if !ge.is_null() && col_use_walk(ge, &scope, b as u32, &mut attno, &mut ok)? {
                    ok = false;
                } else {
                    for k in query_kids(
                        a as usize as *mut sift_abi::PgNode,
                        false,
                        QTW_IGNORE_JOINALIASES,
                    )? {
                        if col_use_walk(
                            k as usize as *mut sift_abi::PgNode,
                            &scope,
                            b as u32,
                            &mut attno,
                            &mut ok,
                        )? {
                            break;
                        }
                    }
                }
                out[0] = u64::from(ok && attno != 0);
                out[1] = u64::from(attno as u16);
            }
            401 => {
                let r0 = nodes::rte(a as usize as *mut sift_abi::PgNode);
                let ts_null = ((r0[0] >> 20) & 1) == 0;
                let rk = ((r0[0] >> 8) & 0xFF) as u8;
                let inh = ((r0[0] >> 16) & 1) != 0;
                let relid = r0[1] as u32;
                let has_sub = if inh {
                    catalog::attribute_type(u64::from(relid), 0)?.1 != 0
                } else {
                    false
                };
                let ok = ts_null
                    && if c == 0 {
                        rk == RELKIND_RELATION
                            && !(inh && has_sub)
                            && !safety::relid_has_rls_impl(relid)?
                    } else {
                        (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE)
                            && !(rk == RELKIND_RELATION && inh && has_sub)
                    };
                out[0] = u64::from(ok);
                out[1] = u64::from(relid);
            }
            402 => {
                let eo = nodes::operator(a as usize as *mut sift_abi::PgNode);
                let l = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 0)?
                    .cast::<sift_abi::PgNode>();
                let r = list_nth(eo[3] as usize as *mut sift_abi::PgNode, 1)?
                    .cast::<sift_abi::PgNode>();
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
                let ok = check_constraint_rs(CheckConstraintRsArgs {
                    is_fk: false,
                    relid: a as u32,
                    att: b as i16,
                    confrel: 0,
                    confatt: 0,
                    eqop: 0,
                    eqcoll: 0,
                    opf: &mut opf,
                    coll: &mut coll,
                })?;
                out = [u64::from(ok), u64::from(opf), u64::from(coll), 0];
            }
            404 => {
                let (mut opf, mut coll) = (in_u64[4] as u32, in_u64[5] as u32);
                let ok = check_constraint_rs(CheckConstraintRsArgs {
                    is_fk: true,
                    relid: a as u32,
                    att: in_u64[0] as i16,
                    confrel: b as u32,
                    confatt: in_u64[1] as i16,
                    eqop: in_u64[2] as u32,
                    eqcoll: in_u64[3] as u32,
                    opf: &mut opf,
                    coll: &mut coll,
                })?;
                let nn =
                    ok && unique_key::att_not_null_impl(a as u32, i32::from(in_u64[0] as i16))?;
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
                set::from_items(a as usize as *mut sift_abi::PgNode, nl.cast());
                set::from_quals(
                    a as usize as *mut sift_abi::PgNode,
                    if !nq.is_null() {
                        make_ands_explicit(nq.cast())?
                    } else {
                        0
                    },
                );
            }
            406 => {
                if c == 0 {
                    set::join_args(a as usize as *mut sift_abi::PgNode, b, in_u64[0]);
                } else if c == 1 {
                    let mut rem = ptr::null_mut::<sift_abi::PgNode>();
                    for &x in in_u64 {
                        rem = lappend(rem.cast(), x)?.cast();
                    }
                    set::join_quals(
                        a as usize as *mut sift_abi::PgNode,
                        if !rem.is_null() {
                            make_ands_explicit(rem.cast())?
                        } else {
                            0
                        },
                    );
                } else {
                    let rarg = read::join_right(a as usize as *mut sift_abi::PgNode);
                    set::join_args(
                        a as usize as *mut sift_abi::PgNode,
                        b,
                        (rarg) as usize as u64,
                    );
                }
            }
            407 => {
                let (e_rti, e_att, cjrti, av) = (
                    in_u64[0] as u32,
                    in_u64[1] as i16,
                    in_u64[2] as u32,
                    in_u64[3] as usize as *mut sift_abi::PgNode,
                );
                set::jointree(
                    a as usize as *mut sift_abi::PgNode,
                    b as usize as *mut sift_abi::PgNode,
                );
                let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_JOINALIASES;
                let mut depth = 0i32;
                let mut kids = query_kids(a as usize as *mut sift_abi::PgNode, true, flags)?;
                for k in kids.remaining() {
                    *k = replace_var_mut(*k, a, e_rti, cjrti, e_att, av, &mut depth)?;
                }
                let _ = query_replace_kids(
                    a as usize as *mut sift_abi::PgNode,
                    kids.remaining(),
                    flags,
                )?;
                for &rte in leaf::p_list_slice(
                    read::query_rtable(a as usize as *mut sift_abi::PgNode)
                        .cast::<sift_abi::PgNode>(),
                ) {
                    if read::rte_kind(rte as usize as *mut sift_abi::PgNode) == 3 {
                        let jv = nodes::rte_join(rte as usize as *mut sift_abi::PgNode)[0];
                        if jv != 0 {
                            let njv = replace_var_mut(jv, a, e_rti, cjrti, e_att, av, &mut depth)?;
                            set::join_alias_vars(
                                rte as usize as *mut sift_abi::PgNode,
                                njv,
                                u64::MAX,
                            );
                        }
                    }
                }
                let gep = group_exprs_ptr(a as *const sift_pg_sys::Query);
                if !gep.is_null() {
                    let ge = (*gep).cast::<sift_abi::PgNode>();
                    if !ge.is_null() {
                        let nge = replace_var_mut(
                            (ge) as usize as u64,
                            a,
                            e_rti,
                            cjrti,
                            e_att,
                            av,
                            &mut depth,
                        )? as usize as *mut sift_abi::PgNode;
                        *gep = nge.cast();
                    }
                }
                if c != 0 {
                    let nt = make_null_test(copy_object(av)?, true, -1)?;
                    let jt = read::query_jointree(a as usize as *mut sift_abi::PgNode);
                    let q0 = read::from_quals(jt);
                    let nq = make_ands_explicit(lappend(make_ands_implicit(q0.cast())?, nt)?)?;
                    set::query_quals(a as usize as *mut sift_abi::PgNode, nq);
                }
            }
            408 => {
                let name = nodes::cte(b)[0] as usize as *mut sift_abi::PgNode;
                let (mut read, mut all) = (ptr::null_mut::<sift_abi::PgNode>(), false);
                cte_read_query(
                    a as usize as *mut sift_abi::PgNode,
                    name,
                    None,
                    &mut read,
                    &mut all,
                )?;
                out[0] = u64::from(all);
                out[1] = (read) as usize as u64;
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
                let _ = cte_rte_walk(a, &mut depth, &mut pairs)?;
                out[0] = u64_p(pairs);
            }
            411 => {
                let expr = (read::tle_expr(a as usize as *mut sift_abi::PgNode))
                    .cast::<sift_abi::PgNode>();
                if c == 0 {
                    out[0] = u64::from(throwing::returns_set(expr)? == 0);
                } else {
                    let (et, etm, ec) = expr_type_mod_coll(expr)?;
                    set::target_expr(
                        a as usize as *mut sift_abi::PgNode,
                        make_null_const(et, etm, ec)?,
                    );
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub(crate) fn pk_strip_impl(q: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    if q.is_null() || (nodes::query(q)[0] & 1) == 0 {
        return Ok(false);
    }
    PlanRestHost::run_query_entry(6, &pk_ext_dispatch, q)
}
