//! Safe Rust implementation of column resolution, derivations, table/index
//! schema setup, and refusal reporting (`plan_rewrites::cols`),
//! replacing `src/host_pg/agg_plan_pl_cols.c`.

#![cfg(feature = "host-pg")]

use crate::pg::NodeOpt;
use crate::pg::borrow_node;
use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pg_ast::{NodePtr, pg_equal};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::consts;
use crate::plan::cte::leaf::{
    FD_AGG_DIRECTARGS, FD_AGG_DISTINCT, FD_AGG_FILTER, FD_AGG_KIND, FD_AGG_ORDER, FD_AP_COLREL, FD_AP_ELEM_REL,
    FD_AP_GEN, FD_AP_GEN_LOADED, FD_AP_INDEX, FD_AP_IS_TABLE, FD_AP_MEMBERS, FD_AP_PG_DERIVE, FD_AP_REL, FD_AP_RELID,
    FD_AP_ROOT, FD_AP_SCH, FD_AP_SPEC, FD_AP_TAB_ATT, FD_AP_UNMATCHED_NULL, FD_AP_WHY, FD_AP_WHY_AT, FD_AP_XSEED,
    FD_COLREL_JSON, FD_EXT_DIM, FD_EXT_ELEM_FN, FD_EXT_JEXPR, FD_EXT_KEXPR, FD_EXT_NDIMS, FD_EXT_ON, FD_EXT_RESID,
    FD_EXT_SERIES_LO, FD_EXT_UNNEST, FD_IDXOPT_KEYS, FD_IDXOPT_NCOLS, FD_IDXOPT_PRS, FD_NTEST_ARG, FD_NTEST_ISROW,
    FD_REL_MAXATT, FD_REL_RELID, FD_REL_RELIDS, FD_SCH_NATTS, FD_SPEC_GEN_WRITTEN, FD_SPEC_GENREF, FD_SPEC_JMEMBERS,
    FD_XDIM_FIRST_ROW, FD_XDIM_MODE, FD_XDIM_PROBED, NK_CONST, NK_FUNC, NK_NULLTEST, NK_OP, NK_VAR, PG_AGGKIND_NORMAL,
    PL_IXPR_VATT, PL_JMEMBER_VATT, PL_JVIRT_VATT, PL_MAX_JMEMBERS, PL_SAGG_E_EACH, PL_SCALE_DATUM, PL_SVD_NUM_EXPR,
    arr_get, arr_set, fd_addr, fd_get, fd_ptr, fd_set, fd_set_ptr, node_tags, p_bms_members, p_lappend, p_list_len,
    p_list_nth, p_list_of, with_cstr,
};
use crate::plan::host::client::read;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::run;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::{cte, inspect, pg, snapshot};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;

use sift_abi::pg::{INT4OID, JSONBOID, NUMERICOID};
use sift_host::SiftError;

use crate::plan::rewrites::planner::add_derive_rs;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};

use crate::plan::cte::tree::{WalkCtrl, make_var, mutate_expr, walk_expr};

#[inline]
pub fn zero_col() -> CSiftAggCol {
    // SAFETY: `CSiftAggCol` is a POD `#[repr(C)]` struct where all-zeroes is valid.
    FromZeros::new_zeroed()
}

#[inline]
fn zero_derive() -> CSiftAggDerive {
    // SAFETY: `CSiftAggDerive` is a POD `#[repr(C)]` struct where all-zeroes is valid.
    FromZeros::new_zeroed()
}

#[inline]
pub fn store_att(p: *mut PgNode, att: i32) -> i32 {
    let tab_att = fd_ptr(p, FD_AP_TAB_ATT);
    if !tab_att.is_null() && att > 0 { arr_get(tab_att, 2, (att - 1) as u64, true) as i32 } else { att }
}

pub fn host_att(p: *mut PgNode, attno: i16) -> i32 {
    if fd_get(p, FD_AP_IS_TABLE) != 0 {
        let natts = fd_get(fd_addr(p, FD_AP_SCH), FD_SCH_NATTS) as i32;
        return if attno > 0 && i32::from(attno) <= natts { i32::from(attno) } else { 0 };
    }
    let idx = fd_ptr(p, FD_AP_INDEX);
    if idx.is_null() || attno <= 0 {
        return 0;
    }
    let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
    let keys = fd_ptr(idx, FD_IDXOPT_KEYS);
    for i in 0..ncols {
        if arr_get(keys, 4, i as u64, true) as i32 == i32::from(attno) {
            return (i + 1) as i32;
        }
    }
    0
}

fn unmatched_ns(p: NodeOpt<'_>, e: NodeOpt<'_>) -> Result<bool, SiftError> {
    let x = fd_ptr(p.node(), FD_AP_XSEED);
    if x.is_null() || fd_get(p.node(), FD_AP_UNMATCHED_NULL) != 0 {
        return Ok(false);
    }
    let ndims = fd_get(x, FD_EXT_NDIMS) as usize;
    let dim_base = fd_addr(x, FD_EXT_DIM);
    let dim_sz = (expressions::store_sizes()? >> 16) & 0xffff;
    for d in 0..ndims {
        let mode = fd_get(dim_base.wrapping_byte_add(d * dim_sz as usize), FD_XDIM_MODE);
        if run::native_kind(mode)? != 0 {
            let above = checks::placeholder_above(u64_p(e.node()))?;
            return Ok(checks::nonstrict(unsafe { borrow_node(above) })? != 0);
        }
    }
    Ok(false)
}

pub fn col_mut_rs<'pg>(p: NodeOpt<'pg>, node: NodeOpt<'pg>, mode: i32) -> Result<NodeOpt<'pg>, SiftError> {
    if node.is_none() {
        return Ok(None);
    }
    if mode == 3 {
        return Ok(unsafe {
            borrow_node(crate::pg::node_ptr(cte::columns(&[6, u64_p(p.node()), u64_p(node.node()), 0, 0, 0, 0, 0])?[0]))
        });
    }
    mutate_expr(node.node(), &mut |n| {
        let (_, k, _) = node_tags(n);
        if mode == 0 {
            let idx = fd_ptr(p.node(), FD_AP_INDEX);
            if k == NK_VAR || idx.is_null() || fd_ptr(idx, FD_IDXOPT_PRS).is_null() {
                return Ok(Some(n));
            }
            let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
            let keys = fd_ptr(idx, FD_IDXOPT_KEYS);
            let prs = fd_ptr(idx, FD_IDXOPT_PRS);
            let json = fd_ptr(fd_ptr(p.node(), FD_AP_COLREL), FD_COLREL_JSON);
            let mut j = 0usize;
            for i in 0..ncols {
                if arr_get(keys, 4, i as u64, true) == 0 {
                    let pe = p_list_nth(prs, j);
                    j += 1;
                    if pg_equal(unsafe { borrow_node(n) }, unsafe { borrow_node(pe) })?
                        && arr_get(json, 1, (i + 1) as u64, false) != 0
                        && !unmatched_ns(p, unsafe { borrow_node(n) })?
                    {
                        let relid = fd_get(fd_ptr(p.node(), FD_AP_REL), FD_REL_RELID) as u32;
                        let v = make_var(relid, (PL_IXPR_VATT + (i as i32) + 1) as i16, JSONBOID, -1, 0, 0)?;
                        return Ok(Some(crate::pg::node_ptr(v)));
                    }
                }
            }
        } else if mode == 1 {
            if k == NK_FUNC || k == NK_OP {
                let mut col = zero_col();
                if plan_expr_column_rs(p.node(), u64_p(n), &mut col)? {
                    let relid = fd_get(fd_ptr(p.node(), FD_AP_REL), FD_REL_RELID) as u32;
                    let ti = expressions::expression_info(unsafe { borrow_node(n) })?;
                    let v = make_var(
                        relid,
                        (PL_IXPR_VATT + col.attno) as i16,
                        ti[0] as u32,
                        ti[1] as i32,
                        ti[2] as u32,
                        0,
                    )?;
                    return Ok(Some(crate::pg::node_ptr(v)));
                }
            }
        } else if mode == 2 && k == NK_NULLTEST && fd_get(n, FD_NTEST_ISROW) == 0 {
            let pr =
                crate::pg::node_ptr(cte::columns(&[4, u64_p(p.node()), 0, fd_get(n, FD_NTEST_ARG), 9, 0, 0, 0])?[0]);
            if !pr.is_null() {
                let nt = expressions::copy_node(unsafe { borrow_node(n) })?.node();
                fd_set_ptr(nt, FD_NTEST_ARG, pr);
                return Ok(Some(nt));
            }
        }
        Ok(None)
    })
    .map(|p| unsafe { borrow_node(p) })
}

fn doc_check_rs(p: NodeOpt<'_>, node: NodeOpt<'_>, mode: i32) -> Result<bool, SiftError> {
    let relid = fd_get(fd_ptr(p.node(), FD_AP_REL), FD_REL_RELID) as u32;
    let is_tab = fd_get(p.node(), FD_AP_IS_TABLE) != 0;
    let jflags = expressions::json_features(p.node())?;
    walk_expr(node.node(), false, &mut |n| {
        if mode == 0 {
            let dc = cte::columns(&[4, u64_p(p.node()), 0, u64_p(n), 8, 0, 0, 0])?;
            let doc = crate::pg::node_ptr(dc[0]);
            let path = crate::pg::node_ptr(dc[1]);
            if doc.is_null() || read::var_no(doc) as u32 != relid || read::var_levelsup(doc) != 0 {
                return Ok(WalkCtrl::Recurse);
            }
            let vatt = read::var_attno(doc) as i32;
            if vatt >= PL_JMEMBER_VATT || (jflags & 16) == 0 || is_tab {
                return Ok(WalkCtrl::Skip);
            }
            let col = vatt - PL_IXPR_VATT;
            let idx = fd_ptr(p.node(), FD_AP_INDEX);
            let ncols = if !idx.is_null() { fd_get(idx, FD_IDXOPT_NCOLS) as i32 } else { 0 };
            let da = if !is_tab && col > 0 && col <= ncols { col } else { host_att(p.node(), vatt as i16) };
            let decl =
                !path.is_null() && run::path_declared(p.node(), store_att(p.node(), da) as i64 as u64, path)? != 0;
            return Ok(if !decl { WalkCtrl::Stop } else { WalkCtrl::Skip });
        }
        if node_tags(n).1 == NK_FUNC {
            let args = read::func_args(n).cast::<PgNode>();
            if p_list_len(args) == 1
                && checks::number_cast(read::func_id(n))? != 0
                && cte::columns(&[4, u64_p(p.node()), 0, u64_p(p_list_nth(args, 0)), 8, 0, 0, 0])?[0] != 0
            {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })
}

pub fn plan_unnest_keys_rs(p: *mut PgNode) -> Result<bool, SiftError> {
    let x = fd_ptr(p, FD_AP_XSEED);
    Ok(!x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0 && (expressions::json_features(p)? & 1) != 0)
}

pub fn load_generated_cols_rs<'pg>(p: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    if fd_get(p.node(), FD_AP_GEN_LOADED) != 0 {
        return Ok(crate::plan::cte::leaf::child(p, FD_AP_GEN));
    }
    let relid = fd_get(p.node(), FD_AP_RELID);
    let rel = expressions::table_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let res = (|| -> Result<NodeOpt<'_>, SiftError> {
        let natts = inspect::relation_info(rel.cast_const()).natts as usize;
        let mp = expressions::attrmap(natts as u64)?;
        let attnums = run::attr_numbers(unsafe { PgRef::from_raw(mp) })?;
        let tab_att = fd_ptr(p.node(), FD_AP_TAB_ATT);
        for i in 1..=natts {
            arr_set(attnums, 2, (i - 1) as u64, if !tab_att.is_null() { 0 } else { i as u64 })?;
        }
        let prel = fd_ptr(p.node(), FD_AP_REL);
        if !tab_att.is_null() {
            let max_attr = fd_get(prel, FD_REL_MAXATT) as usize;
            for i in 1..=max_attr {
                let ta = arr_get(tab_att, 2, (i - 1) as u64, true) as i32;
                if ta > 0 {
                    arr_set(attnums, 2, (ta - 1) as u64, i as u64)?;
                }
            }
        }
        let mut gen_list = fd_ptr(p.node(), FD_AP_GEN);
        let rti = fd_get(prel, FD_REL_RELID) as u32;
        for i in 1..=natts {
            let mapped_att = arr_get(attnums, 2, (i - 1) as u64, true) as i16;
            if mapped_att == 0 {
                continue;
            }
            let ai = inspect::relation_attr(rel.cast_const(), i as i64);
            if ai.flags & 4 == 0 {
                continue;
            }
            let ex = expressions::column_default(rel, i as u64)?;
            let ats = pg::ast_varattnos(ex, 1)?;
            let first_low = consts::FIRST_LOW_INVALID_HEAP_ATT;
            let mut ok = true;
            for k in p_bms_members(unsafe { borrow_node(ats) }) {
                let att = (k as i32) + first_low;
                if att <= 0 || arr_get(attnums, 2, (att - 1) as u64, true) == 0 {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let me = pg::ast_map_attnos(ex, mp, 0, 1, 0)?;
            pg::ast_change_vars(me, 1, u64::from(rti), 0)?;
            let v =
                crate::pg::node_ptr(make_var(rti, mapped_att, ai.ty as u32, ai.typmod as i32, ai.collation as u32, 0)?);
            gen_list = p_lappend(gen_list, p_list_of(&[unsafe { borrow_node(me) }, unsafe { borrow_node(v) }])?)?;
        }
        fd_set_ptr(p.node(), FD_AP_GEN, gen_list);
        fd_set(p.node(), FD_AP_GEN_LOADED, 1);
        Ok(unsafe { borrow_node(gen_list) })
    })();
    let _ = pg::table_close(rel, sift_pg_base::pg::LockMode::NO_LOCK);
    res
}

fn commit_derive_col(
    ap: &mut crate::plan::abi::rewrite::CAggPlan,
    expr: NodeOpt<'_>,
    d: &CSiftAggDerive,
    rt: u32,
    scale: i32,
    collid: u32,
    dst: &mut CSiftAggCol,
) -> Result<bool, SiftError> {
    let max_d = snapshot::plan_limits().derived as i32;
    let at = add_derive_rs(&mut ap.spec, d, max_d);
    if at == 0 {
        return Ok(false);
    }
    let root = ap.root.cast::<PgNode>();
    let raises = if !root.is_null() {
        checks::planned_raises(unsafe { borrow_node(root) }, expr)?
    } else {
        checks::may_raise(expr)?
    };
    if raises != 0 {
        ap.derive_raises = true;
    }
    *dst = CSiftAggCol { attno: d.src.attno, typid: rt, scale, derive: at, collid, ..zero_col() };
    Ok(true)
}

fn cols_ext(mut co: Option<&mut CSiftAggCol>, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = crate::pg::node_ptr(a);
    let plan = || unsafe { borrow_node(p) };
    let co_u = co.as_deref_mut().map_or(0, |r| crate::plan::join::pg::u64_pm(ptr::from_mut(r)));

    match op {
        800 => {
            let x = fd_ptr(p, FD_AP_XSEED);
            out[0] = fd_get(fd_ptr(p, FD_AP_REL), FD_REL_RELID);
            out[1] = u64::from(!x.is_null())
                | (u64::from(!x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0) << 1)
                | (u64::from(plan_unnest_keys_rs(p)?) << 2)
                | (u64::from(!x.is_null() && expressions::ext_piped(x)? != 0) << 3)
                | (u64::from(fd_get(p, FD_AP_PG_DERIVE) != 0) << 4);
            let er = fd_ptr(p, FD_AP_ELEM_REL);
            out[2] = if !er.is_null() { fd_get(er, FD_REL_RELID) } else { 0 };
        }
        801 => {
            if c < 0 {
                out[0] = expressions::column_scale(p, b)?;
            } else {
                out[0] = u64::from(host_att(p, b as i16) as u32);
                if c > 0 {
                    let satt = store_att(p, b as i32);
                    out[1] = u64::from((b as i32) > 0 && satt > 0 && run::leaf_holds(p, satt as u64, c as u64)? != 0);
                }
            }
        }
        802 => {
            if let Some(dst) = co.as_deref_mut() {
                *dst = CSiftAggCol { attno: a as i32, typid: b as u32, scale: c, ..zero_col() };
            }
        }
        803 => {
            if c == 0 {
                let vatt = read::var_attno(crate::pg::node_ptr(b)) as i32;
                if vatt >= PL_JMEMBER_VATT {
                    cte::columns(&[3, u64_p(p), co_u, vatt as u64, 0, 0, 0, 0])?;
                    out[0] = 1;
                    out[1] = 1;
                } else if vatt >= PL_JVIRT_VATT {
                    out[0] = 1;
                    out[1] = cte::columns(&[4, u64_p(p), co_u, b, 0, 0, 0, 0])?[0];
                }
            } else if c == 1 {
                out[0] = cte::columns(&[4, u64_p(p), co_u, b, 1, 0, 0, 0])?[0];
            } else {
                let ex = if fd_ptr(p, FD_AP_COLREL).is_null() {
                    b
                } else {
                    u64_p(col_mut_rs(plan(), unsafe { borrow_node(crate::pg::node_ptr(b)) }, 0)?.node())
                };
                out[0] = cte::columns(&[4, u64_p(p), co_u, ex, 2, 0, 0, 0])?[0];
            }
        }
        804 => {
            if c == 2 {
                let rt = fd_ptr(p, FD_AP_ROOT).cast::<PgNode>();
                out[0] = if !rt.is_null() {
                    checks::planned_raises(unsafe { borrow_node(rt) }, pg_ptr(b))?
                } else {
                    checks::may_raise(pg_ptr(b))?
                };
            } else if c == 3 {
                out[0] = u64::from(unmatched_ns(plan(), unsafe { borrow_node(crate::pg::node_ptr(b)) })?);
            } else {
                let mut d = zero_derive();
                let dp = ptr::from_mut(&mut d).cast::<c_void>();
                let r = cte::columns(&[5, u64_p(p), u64_p(dp), b, 0, u64::from(c != 0), 0, 0])?;
                if r[0] != 0
                    && let Some(dst) = co.as_deref_mut()
                {
                    let scale = if u64::from(d.kind) == PL_SVD_NUM_EXPR { d.aux as i32 } else { 0 };
                    // SAFETY: `p` is the live `CAggPlan` passed by `cols_api`.
                    if commit_derive_col(
                        unsafe { &mut *p.cast() },
                        unsafe { borrow_node(crate::pg::node_ptr(b)) },
                        &d,
                        r[1] as u32,
                        scale,
                        0,
                        dst,
                    )? {
                        out[0] = 1;
                    }
                }
            }
        }
        805 => {
            if c == 2 {
                let Some(dst) = co.as_deref_mut() else {
                    return Ok(out);
                };
                let attno = dst.attno as i64 as u64;
                let jleaf = (dst.jleaf - 1) as i64 as u64;
                let typid = u64::from(dst.typid);
                let head = p_list_of(&[
                    expressions::make_integer(attno)?,
                    expressions::make_integer(jleaf)?,
                    expressions::make_integer(typid)?,
                ])?;
                let mem_node = expressions::concat(unsafe { borrow_node(head) }, pg_ptr(b))?;

                let spec = fd_addr(p, FD_AP_SPEC);
                let jmembers = fd_ptr(spec, FD_SPEC_JMEMBERS);
                let mut found = false;
                for (idx, &kn) in crate::plan::cte::leaf::p_list_slice(jmembers).iter().enumerate() {
                    if pg_equal(unsafe { borrow_node(kn) }, mem_node)? {
                        dst.jmember = (idx + 1) as i32;
                        out[0] = 1;
                        found = true;
                        break;
                    }
                }
                if !found && p_list_len(jmembers) < PL_MAX_JMEMBERS {
                    let nj = p_lappend(jmembers, mem_node.node())?;
                    fd_set_ptr(spec, FD_SPEC_JMEMBERS, nj);
                    dst.jmember = p_list_len(nj) as i32;
                    out[0] = 1;
                }
            } else {
                let jfl = expressions::json_features(p)?;
                let mut path = ptr::null_mut::<PgNode>();
                let mut len = false;
                if c == 1 && (jfl & 4) != 0 {
                    let a0 = p_list_nth(read::func_args(crate::pg::node_ptr(b)).cast(), 0).cast::<c_void>();
                    let dc = cte::columns(&[4, u64_p(p), 0, u64_p(a0), 8, 0, 0, 0])?;
                    let doc = dc[0];
                    path = crate::pg::node_ptr(dc[1]).cast();
                    if doc != 0 && p_list_len(path.cast()) <= 1 {
                        let s0 =
                            if !path.is_null() { p_list_nth(path.cast(), 0).cast::<c_void>() } else { ptr::null_mut() };
                        let dg = cte::columns(&[4, u64_p(p), 0, doc, 5, u64_p(s0), 0, 0])?;
                        let grp = dg[2] as i64 as i32;
                        if dg[0] != 0
                            && grp >= 0
                            && let Some(dst) = co.as_deref_mut()
                        {
                            *dst = CSiftAggCol { attno: dg[1] as i32, typid: INT4OID, jleaf: grp + 1, ..zero_col() };
                            len = true;
                        }
                    }
                }
                let matched = len
                    || ((fd_get(p, FD_AP_MEMBERS) != 0 || (jfl & 2) != 0) && {
                        let mm = cte::columns(&[4, u64_p(p), co_u, b, 4, 0, 0, 0])?;
                        path = crate::pg::node_ptr(mm[1]).cast();
                        mm[0] != 0
                    });
                if matched {
                    let (lp, sk) = if !len {
                        let li = cte::columns(&[4, u64_p(p), co_u, 0, 6, 0, 0, 0])?;
                        (li[0] as u32, li[1])
                    } else {
                        ((-1i32) as u32, 0u64)
                    };
                    let plen = p_list_len(path.cast());
                    let last_const = plen > 0 && node_tags(p_list_nth(path.cast(), plen - 1).cast()).1 == NK_CONST;
                    let (ty, jc) = co.as_deref().map_or((0u64, false), |r| (u64::from(r.typid), r.jsonb_cast));
                    out[0] = 1;
                    out[1] = u64::from(len)
                        | (u64::from(last_const) << 1)
                        | (u64::from(jc) << 2)
                        | (u64::from(path.is_null()) << 3)
                        | (ty << 32);
                    out[2] = u64::from(lp) | (sk << 32);
                    out[3] = u64_p(path);
                }
            }
        }
        806 => {
            let x = fd_ptr(p, FD_AP_XSEED);
            if c == 0 {
                let je = fd_ptr(x, FD_EXT_JEXPR).cast::<PgNode>();
                let rt = fd_ptr(p, FD_AP_ROOT).cast::<PgNode>();
                let jr = !je.is_null()
                    && if !rt.is_null() {
                        checks::virtual_opt(unsafe { borrow_node(rt) }, unsafe { borrow_node(je) })? != 0
                    } else {
                        checks::may_raise(unsafe { borrow_node(je) })? != 0
                    };
                let ok = (fd_get(x, FD_EXT_SERIES_LO) as i32) <= 0
                    && fd_get(x, FD_EXT_RESID) == 0
                    && fd_get(x, FD_EXT_KEXPR) == 0
                    && !jr;
                let spec = fd_addr(p, FD_AP_SPEC);
                out = [
                    u64::from(ok),
                    fd_get(spec, FD_SPEC_GEN_WRITTEN),
                    fd_get(spec, FD_SPEC_GENREF),
                    fd_get(x, FD_EXT_NDIMS),
                ];
            } else {
                let dim_sz = (expressions::store_sizes()? >> 16) & 0xffff;
                let dptr = fd_addr(x, FD_EXT_DIM).wrapping_byte_add((b * dim_sz) as usize);
                let on_val = arr_get(fd_addr(x, FD_EXT_ON), 8, b, false);
                out = [
                    fd_get(dptr, FD_XDIM_MODE),
                    u64::from(on_val != 0),
                    fd_get(dptr, FD_XDIM_FIRST_ROW),
                    fd_get(dptr, FD_XDIM_PROBED),
                ];
            }
        }
        807 => {
            let args = read::agg_args(p).cast::<PgNode>();
            let dargs = fd_ptr(p, FD_AGG_DIRECTARGS);
            let raises = checks::may_raise(unsafe { borrow_node(args) })? != 0
                || checks::may_raise(unsafe { borrow_node(dargs) })? != 0
                || checks::may_raise(unsafe { borrow_node(fd_ptr(p, FD_AGG_FILTER)) })? != 0
                || checks::sort_raises(unsafe { borrow_node(fd_ptr(p, FD_AGG_ORDER)) }, unsafe { borrow_node(args) })?
                    != 0
                || checks::sort_raises(unsafe { borrow_node(fd_ptr(p, FD_AGG_DISTINCT)) }, unsafe {
                    borrow_node(args)
                })? != 0
                || (fd_get(p, FD_AGG_KIND) != PG_AGGKIND_NORMAL && !dargs.is_null())
                || checks::transition_raises(unsafe { borrow_node(p) })? != 0;
            out[0] = u64::from(raises);
            out[1] = read::agg_fnoid(p);
        }
        808 => {
            let mut e = unsafe { borrow_node(crate::pg::node_ptr(b)) };
            let idx = fd_ptr(p, FD_AP_INDEX);
            if !idx.is_null() && !fd_ptr(idx, FD_IDXOPT_PRS).is_null() {
                e = col_mut_rs(plan(), e, 1)?;
            }
            let x = fd_ptr(p, FD_AP_XSEED);
            if !fd_ptr(p, FD_AP_ELEM_REL).is_null()
                && !x.is_null()
                && (fd_get(x, FD_EXT_ELEM_FN) as i32) >= PL_SAGG_E_EACH
            {
                e = col_mut_rs(plan(), e, 3)?;
            }
            if expressions::planner_enabled()? == 0 || !doc_check_rs(plan(), e, 1)? {
                let sp = checks::tests_split(plan(), e)?;
                let jv = crate::pg::node_ptr(cte::columns(&[4, u64_p(p), 0, u64_p(sp), 7, 1, 0, 0])?[0]);
                let ev = checks::elem_reads(plan(), unsafe { borrow_node(jv) })?;
                e = col_mut_rs(plan(), unsafe { borrow_node(ev) }, 2)?;
                out[0] = u64::from(!doc_check_rs(plan(), e, 0)?);
                out[1] = u64_p(e.node());
            }
        }
        809 => {
            if c >= 2 {
                let ok = fd_get(p, FD_AP_UNMATCHED_NULL) == 0
                    && checks::placeholder_below(crate::pg::node_ptr(b))? == 0
                    && cte::columns(&[4, u64_p(p), co_u, b, 3, u64::from(c == 3), 0, 0])?[0] != 0;
                out[0] = u64::from(ok);
            } else {
                let key = c != 0;
                let below = !pg_equal(pg_ptr(b), unsafe { borrow_node(checks::placeholder_above(b)?) })?;
                let ex = expressions::strip_below_join(crate::pg::node_ptr(b))?.cast::<PgNode>();
                let mut d = zero_derive();
                let dp = ptr::from_mut(&mut d).cast::<c_void>();
                let allow = !below && (key || !fd_ptr(p, FD_AP_XSEED).is_null());
                let r = cte::columns(&[5, u64_p(p), u64_p(dp), u64_p(ex), 1, u64::from(allow), 0, 0])?;
                if r[0] != 0 {
                    let rt = r[1] as u32;
                    let tf = checks::type_support(u64::from(rt))?;
                    let native = (tf & 1) != 0;
                    let generic = (tf & 2) != 0;
                    let dkey = (tf & 4) != 0;
                    let genkey = (tf & 8) != 0;
                    let dm = !key && !native && dkey;
                    if (native || dm || (key && generic && genkey))
                        && let Some(dst) = co.as_deref_mut()
                    {
                        let coll = expressions::expression_info(unsafe { borrow_node(ex) })?[2] as u32;
                        let sc = if dm { PL_SCALE_DATUM } else { 0 };
                        // SAFETY: `p` is the live `CAggPlan` passed by `cols_api`.
                        if commit_derive_col(
                            unsafe { &mut *p.cast() },
                            unsafe { borrow_node(ex) },
                            &d,
                            rt,
                            sc,
                            coll,
                            dst,
                        )? {
                            out[0] = 1;
                        }
                    }
                }
            }
        }
        810 => match c {
            0 => {
                out[0] = expressions::arms_noted()?;
                out[1] = fd_get(p, FD_AP_WHY);
                out[2] = fd_get(p, FD_AP_WHY_AT);
            }
            1 => out[0] = u64_p(run::missing_column(p, b)?),
            2 => {
                out[0] = u64_p(with_cstr(
                    "the condition calls a volatile function, which PostgreSQL evaluates for every row",
                    |s| expressions::copy_string(s.cast()),
                )?);
            }
            _ => {
                let mut dt = b;
                let wa = fd_ptr(p, FD_AP_WHY_AT).cast::<PgNode>();
                if dt == 0 && !wa.is_null() && checks::pgexpr_exec(wa.cast())? == 0 {
                    let vn_node = expressions::varnos(unsafe { borrow_node(wa) })?;

                    let relids = fd_ptr(fd_ptr(p, FD_AP_REL), FD_REL_RELIDS).cast::<PgNode>();
                    if expressions::bitmap_subset(vn_node, unsafe { borrow_node(relids) })? != 0 {
                        dt = cte::columns(&[7, u64_p(p), 1, 0, 0, 0, 0, 0])?[0];
                    }
                }
                cte::columns(&[7, u64_p(p), 2, dt, 0, 0, 0, 0])?;
            }
        },
        811 => {
            let mut e = unsafe { borrow_node(crate::pg::node_ptr(b)) };
            let x = fd_ptr(p, FD_AP_XSEED);
            if (c & 2) == 0
                && (c & 1) != 0
                && !fd_ptr(p, FD_AP_ELEM_REL).is_null()
                && !x.is_null()
                && (fd_get(x, FD_EXT_ELEM_FN) as i32) >= PL_SAGG_E_EACH
                && expressions::expression_info(e)?[0] as u32 == NUMERICOID
            {
                e = col_mut_rs(plan(), e, 3)?;
            }
            if !x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0 && !plan_unnest_keys_rs(p)? {
                out[0] = u64_p(e.node());
            } else {
                let ex = if (!x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0) || fd_ptr(p, FD_AP_COLREL).is_null() {
                    e
                } else {
                    col_mut_rs(plan(), e, 0)?
                };
                out[0] = cte::columns(&[
                    4,
                    u64_p(p),
                    0,
                    u64_p(ex.node()),
                    7,
                    u64::from((c & 1) != 0),
                    u64::from((c & 2) != 0),
                    0,
                ])?[0];
            }
        }
        812 => {
            let b_ptr = crate::pg::node_ptr(b);
            let input = unsafe { borrow_node(b_ptr) };
            if c == 0 {
                let idx = fd_ptr(p, FD_AP_INDEX);
                if !idx.is_null() && !fd_ptr(idx, FD_IDXOPT_PRS).is_null() {
                    let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
                    let keys = fd_ptr(idx, FD_IDXOPT_KEYS);
                    let prs = fd_ptr(idx, FD_IDXOPT_PRS);
                    let mut k = 0usize;
                    for i in 0..ncols {
                        if arr_get(keys, 4, i as u64, true) == 0 {
                            let pe = p_list_nth(prs, k);
                            k += 1;
                            if pg_equal(input, unsafe { borrow_node(pe) })? {
                                if !unmatched_ns(plan(), input)? {
                                    out[0] = 1;
                                    out[1] = (i + 1) as u64;
                                }
                                break;
                            }
                        }
                    }
                }
            } else if c == 1 && fd_get(p, FD_AP_IS_TABLE) != 0 && node_tags(b_ptr).1 != NK_VAR {
                let gens = load_generated_cols_rs(plan())?;
                for &pair in crate::plan::cte::leaf::p_list_slice(gens.node()) {
                    if pg_equal(input, unsafe { borrow_node(p_list_nth(pair, 0)) })? && !unmatched_ns(plan(), input)? {
                        out[0] = 1;
                        out[1] = u64_p(p_list_nth(pair, 1));
                        break;
                    }
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

#[inline]
pub fn with_cols_host<R>(co: Option<&mut CSiftAggCol>, f: impl FnOnce(&PlanRestHost<'_>) -> R) -> R {
    let cell = core::cell::RefCell::new(co);
    let ext = PlanRestHost::bind(|op, a, b, c, _, _, _| cols_ext(cell.borrow_mut().as_deref_mut(), op, a, b, c));
    let host = PlanRestHost::new(&ext);
    f(&host)
}

pub use crate::plan::cte::cols_api::*;
