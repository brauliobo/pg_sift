//! Rust implementation of `pk_strip` (`sift_agg_pk_strip`), replacing
//! `src/host_pg/agg_plan_pl_pk_strip.c`.

#![cfg(feature = "host-pg")]

use core::ffi::c_void;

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
use crate::plan::bridge::pg::run_pg;
use crate::plan::bridge::pg::tag_of;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::bridge::rewrite::p2u;
use crate::plan::consts::QTW_EXAMINE_RTES_BEFORE;
use crate::plan::cte::tree::WalkCtrl;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::set;
use crate::plan::host::rewrite::throwing::pg_try;

impl<'a> QueryLevel<'a> {
    fn new(query: u64, parent: Option<&'a Self>) -> Self {
        Self {
            parent,
            rtable: read::query_rtable(query),
            depth: parent.map_or(0, |p| p.depth + 1),
        }
    }

    fn ancestor(&self, levels: u64) -> Option<&Self> {
        (0..levels).try_fold(self, |level, _| level.parent)
    }
}

fn col_use_walk(
    n: u64,
    scope: &QueryLevel<'_>,
    rti: u32,
    attno: &mut i16,
    ok: &mut bool,
) -> Result<bool, SiftError> {
    if n == 0 || !*ok {
        return Ok(false);
    }
    if crate::plan::host::rewrite::throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_VAR {
        let varno = read::var_no(n) as u32;
        let vatt = read::var_attno(n) as i16;
        let lvl = read::var_levelsup(n);
        if lvl == scope.depth && varno == rti {
            if vatt <= 0 || !bms_is_empty(read::var_nulling(n)) || (*attno != 0 && vatt != *attno) {
                *ok = false;
                return Ok(true);
            }
            *attno = vatt;
        } else if let Some(level) = scope.ancestor(lvl) {
            let rt = level.rtable;
            if varno >= 1 && (varno as i32) <= list_len(rt) {
                let jr = rt_fetch(varno, rt)?;
                if read::rte_kind(jr) == 3 {
                    let jvars = nodes::rte_join(jr)[0];
                    if vatt <= 0 || i32::from(vatt) > list_len(jvars) {
                        *ok = false;
                        return Ok(true);
                    }
                    return col_use_walk(
                        list_nth(jvars, i32::from(vatt) - 1)?,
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
        if col_use_walk(k, level, rti, attno, ok)? {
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
    rep: u64,
    depth: &mut i32,
) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    if crate::plan::host::rewrite::throwing::is_const_list(n) {
        return Ok(n);
    }
    crate::plan::bridge::ast_helpers::mut_tree_with_depth(n, depth, &|nd, d| {
        let lvl = read::var_levelsup(nd) as i32;
        let varno = read::var_no(nd) as u32;
        let vatt = read::var_attno(nd) as i16;
        if lvl == d && varno == e_rti && vatt == e_att {
            let r = copy_object(rep)?;
            set::var_level(r, d as u64, read::var_location(nd));
            return Ok(Some(r));
        }
        if lvl == d && collapsed_jrti != 0 && varno == collapsed_jrti && vatt > 0 {
            let jr = rt_fetch(collapsed_jrti, read::query_rtable(top_q))?;
            let jvars = nodes::rte_join(jr)[0];
            let r = copy_object(list_nth(jvars, i32::from(vatt) - 1)?)?;
            let _ = pg_try(47, &[r, d as i64 as u64, 0, 0, 0])?;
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
        Ok(Some(copy_object(nd)?))
    })
}

struct QueryLevel<'a> {
    parent: Option<&'a QueryLevel<'a>>,
    rtable: u64,
    depth: u64,
}

struct CteReadVisitor<'a> {
    name: u64,
    scope: &'a QueryLevel<'a>,
    read: &'a mut u64,
    all: &'a mut bool,
}

impl crate::plan::cte::tree_walk::WalkVisitor for CteReadVisitor<'_> {
    #[inline(always)]
    fn visit(&mut self, x: u64) -> Result<WalkCtrl, SiftError> {
        cte_read_visit(x, self.name, self.scope, self.read, self.all)
    }
}

fn cte_read_query(
    n: u64,
    name: u64,
    parent: Option<&QueryLevel<'_>>,
    read: &mut u64,
    all: &mut bool,
) -> Result<(), SiftError> {
    let scope = QueryLevel::new(n, parent);
    crate::plan::cte::tree_walk::deep_walk_with(
        n,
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
    n: u64,
    name: u64,
    scope: &QueryLevel<'_>,
    read: &mut u64,
    all: &mut bool,
) -> Result<WalkCtrl, SiftError> {
    if *all {
        return Ok(WalkCtrl::Stop);
    }
    let layout = sift_pg_sys::pg_layout();
    let t = read::node_tag(n) as i32;
    if t == layout.t_var {
        let varno = read::var_no(n) as u32;
        let vatt = read::var_attno(n) as i16;
        let lvl = read::var_levelsup(n);
        let Some(level) = scope.ancestor(lvl) else {
            return Ok(WalkCtrl::Skip);
        };
        let rt = level.rtable;
        if varno < 1 || (varno as i32) > list_len(rt) {
            return Ok(WalkCtrl::Skip);
        }
        let rte = rt_fetch(varno, rt)?;
        let rk = read::rte_kind(rte) as i32;
        if rk == layout.rte_join {
            *all |= vatt <= 0 || lvl > 0;
            if !*all {
                let jvars = read::rte_joinaliasvars(rte);
                let target = list_nth(jvars, i32::from(vatt) - 1)?;
                crate::plan::cte::tree_walk::deep_walk_with(
                    target,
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
            && cstr_eq(read::rte_ctename(rte), name)
        {
            *all |= vatt <= 0;
            *read = bms_add_member(*read, i32::from(vatt).max(0))?;
        }
        return Ok(WalkCtrl::Skip);
    }
    if t == layout.t_query {
        cte_read_query(n, name, Some(scope), read, all)?;
        return Ok(WalkCtrl::Skip);
    }
    Ok(if t == layout.t_rangetblentry {
        WalkCtrl::Skip
    } else {
        WalkCtrl::Recurse
    })
}

fn cte_rte_walk(n: u64, depth: &mut u32, pairs: &mut u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    if crate::plan::host::rewrite::throwing::is_const_list(n) {
        return Ok(false);
    }
    let t = tag_of(n);
    if t == TAG_RTE {
        if read::rte_kind(n) == 6 {
            *pairs = lappend(*pairs, n)?;
            *pairs = lappend(*pairs, u64::from(*depth))?;
        }
        return Ok(false);
    }
    if t != TAG_QUERY {
        for k in expr_kids(n, false)? {
            if cte_rte_walk(k, depth, pairs)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    *depth += 1;
    let mut r = false;
    for k in query_kids(n, false, QTW_EXAMINE_RTES_BEFORE)? {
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
    if !is_fk && !crate::ile::unique_key::att_not_null_impl(relid, i32::from(att))? {
        return Ok(false);
    }
    if is_fk {
        let at = pg_try(78, &[u64::from(relid), i64::from(att) as u64, 0, 0, 1])?[0] as u32;
        let strat = pg_try(72, &[u64::from(eqop), u64::from(*opf), 0])?[0] as i32;
        let eq_img = crate::ile::safety_pred::type_equal_image_impl(at, *coll)?;
        if strat != BTEQUAL_STRATEGY_NUMBER || !eq_img {
            return Ok(false);
        }
        if pg_try(78, &[0, 0, u64::from(at), 0, 1])?[1] != 0 {
            let c1 = pg_try(80, &[u64::from(relid), i64::from(att) as u64])?[2] as u32;
            let c2 = pg_try(80, &[u64::from(confrel), i64::from(confatt) as u64])?[2] as u32;
            let det = pg_try(78, &[0, 0, 0, u64::from(c2), 1])?[2] != 0;
            if c1 != c2 || c2 != *coll || !det || (eqcoll != 0 && eqcoll != c2) {
                return Ok(false);
            }
        }
    }
    let o = pg_try(
        85,
        &[
            u64::from(is_fk),
            u64::from(relid),
            i64::from(att) as u64,
            u64::from(confrel),
            i64::from(confatt) as u64,
            u64::from(eqop),
            u64::from(*opf),
            u64::from(*coll),
        ],
    )?;
    *opf = o[1] as u32;
    *coll = o[2] as u32;
    Ok(o[0] != 0)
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
                let scope = QueryLevel::new(a, None);
                let mut attno = 0i16;
                let mut ok = true;
                let gep = group_exprs_ptr(a as *const sift_pg_sys::Query);
                let ge = if !gep.is_null() { *gep as u64 } else { 0 };
                if ge != 0 && col_use_walk(ge, &scope, b as u32, &mut attno, &mut ok)? {
                    ok = false;
                } else {
                    for k in query_kids(a, false, QTW_IGNORE_JOINALIASES)? {
                        if col_use_walk(k, &scope, b as u32, &mut attno, &mut ok)? {
                            break;
                        }
                    }
                }
                out[0] = u64::from(ok && attno != 0);
                out[1] = u64::from(attno as u16);
            }
            401 => {
                let r0 = nodes::rte(a);
                let ts_null = ((r0[0] >> 20) & 1) == 0;
                let rk = ((r0[0] >> 8) & 0xFF) as u8;
                let inh = ((r0[0] >> 16) & 1) != 0;
                let relid = r0[1] as u32;
                let has_sub = if inh {
                    pg_try(78, &[u64::from(relid), 0, 0, 0, 1])?[3] != 0
                } else {
                    false
                };
                let ok = ts_null
                    && if c == 0 {
                        rk == RELKIND_RELATION
                            && !(inh && has_sub)
                            && !crate::ile::safety::relid_has_rls_impl(relid)?
                    } else {
                        (rk == RELKIND_RELATION || rk == RELKIND_PARTITIONED_TABLE)
                            && !(rk == RELKIND_RELATION && inh && has_sub)
                    };
                out[0] = u64::from(ok);
                out[1] = u64::from(relid);
            }
            402 => {
                let eo = nodes::operator(a);
                let l = list_nth(eo[3], 0)?;
                let r = list_nth(eo[3], 1)?;
                let strict = pg_try(70, &[eo[0]])?[1] != 0;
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
                let ok = check_constraint_rs(
                    false, a as u32, b as i16, 0, 0, 0, 0, &mut opf, &mut coll,
                )?;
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
                let nn = ok
                    && crate::ile::unique_key::att_not_null_impl(
                        a as u32,
                        i32::from(in_u64[0] as i16),
                    )?;
                out[0] = u64::from(ok);
                out[1] = u64::from(nn);
            }
            405 => {
                let (mut nl, mut nq) = (0u64, 0u64);
                let nb = b as usize;
                for i in 0..nb {
                    nl = lappend(nl, in_u64[i])?;
                }
                for i in 0..c as usize {
                    nq = lappend(nq, in_u64[nb + i])?;
                }
                set::from_items(a, nl);
                set::from_quals(a, if nq != 0 { make_ands_explicit(nq)? } else { 0 });
            }
            406 => {
                if c == 0 {
                    set::join_args(a, b, in_u64[0]);
                } else if c == 1 {
                    let mut rem = 0u64;
                    for &x in in_u64 {
                        rem = lappend(rem, x)?;
                    }
                    set::join_quals(
                        a,
                        if rem != 0 {
                            make_ands_explicit(rem)?
                        } else {
                            0
                        },
                    );
                } else {
                    let rarg = read::join_right(a);
                    set::join_args(a, b, rarg);
                }
            }
            407 => {
                let (e_rti, e_att, cjrti, av) = (
                    in_u64[0] as u32,
                    in_u64[1] as i16,
                    in_u64[2] as u32,
                    in_u64[3],
                );
                set::jointree(a, b);
                let flags = QTW_DONT_COPY_QUERY | QTW_IGNORE_JOINALIASES;
                let mut depth = 0i32;
                let mut kids = query_kids(a, true, flags)?;
                for k in kids.remaining() {
                    *k = replace_var_mut(*k, a, e_rti, cjrti, e_att, av, &mut depth)?;
                }
                let _ = query_replace_kids(a, kids.remaining(), flags)?;
                for &rte in crate::plan::cte::leaf::p_list_slice(read::query_rtable(a)) {
                    if read::rte_kind(rte) == 3 {
                        let jv = nodes::rte_join(rte)[0];
                        if jv != 0 {
                            let njv = replace_var_mut(jv, a, e_rti, cjrti, e_att, av, &mut depth)?;
                            set::join_alias_vars(rte, njv, u64::MAX);
                        }
                    }
                }
                let gep = group_exprs_ptr(a as *const sift_pg_sys::Query);
                if !gep.is_null() {
                    let ge = *gep as u64;
                    if ge != 0 {
                        let nge = replace_var_mut(ge, a, e_rti, cjrti, e_att, av, &mut depth)?;
                        *gep = nge as *mut sift_pg_sys::List;
                    }
                }
                if c != 0 {
                    let nt = make_null_test(copy_object(av)?, true, -1)?;
                    let jt = read::query_jointree(a);
                    let q0 = read::from_quals(jt);
                    let nq = make_ands_explicit(lappend(make_ands_implicit(q0)?, nt)?)?;
                    set::query_quals(a, nq);
                }
            }
            408 => {
                let name = nodes::cte(b)[0];
                let (mut read, mut all) = (0u64, false);
                cte_read_query(a, name, None, &mut read, &mut all)?;
                out[0] = u64::from(all);
                out[1] = read;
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
                let mut pairs = 0u64;
                let _ = cte_rte_walk(a, &mut depth, &mut pairs)?;
                out[0] = pairs;
            }
            411 => {
                let expr = read::tle_expr(a);
                if c == 0 {
                    out[0] = u64::from(pg_try(55, &[expr, 6, 0])?[0] == 0);
                } else {
                    let (et, etm, ec) = expr_type_mod_coll(expr)?;
                    set::target_expr(a, make_null_const(et, etm, ec)?);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub unsafe extern "C" fn sift_agg_pk_strip(q: *mut c_void) -> bool {
    if q.is_null() || (nodes::query(p2u(q))[0] & 1) == 0 {
        return false;
    }
    // SAFETY: zero live Drop locals across `run_pg`.
    unsafe {
        run_pg(false, || {
            PlanRestHost::run_query_entry(6, &pk_ext_dispatch, p2u(q))
        })
    }
}
