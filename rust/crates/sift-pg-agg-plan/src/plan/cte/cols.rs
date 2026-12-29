//! Safe Rust implementation of column resolution, derivations, table/index
//! schema setup, and refusal reporting (`plan_rewrites::cols`),
//! replacing `src/host_pg/agg_plan_pl_cols.c`.

#![cfg(feature = "host-pg")]

use crate::plan::bridge::ir::pg_ptr;
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::consts;
use crate::plan::cte::leaf::{fd_ptr, fd_set_ptr};
use crate::plan::host::client::read;
use crate::plan::host::cte;
use crate::plan::host::cte::expressions;
use crate::plan::host::scope::run;
use crate::plan::host::scope::shape::checks;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, pg};
use crate::plan::join::pg::u64_p;
use core::ffi::c_void;
use core::ptr;
use sift_abi::PgNode;
use sift_pg_base::zero::FromZeros;
use sift_plan_ir::pg_ast::PgPtr;

use sift_abi::pg::{INT4OID, JSONBOID, NUMERICOID};
use sift_host::SiftError;

use crate::plan::rewrites::planner::add_derive_rs;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::{CSiftAggCol, CSiftAggDerive};

use crate::plan::bridge::pg_ast::pg_equal;

use crate::plan::cte::leaf::{
    FD_AGG_DIRECTARGS, FD_AGG_DISTINCT, FD_AGG_FILTER, FD_AGG_KIND, FD_AGG_ORDER, FD_AP_COLREL,
    FD_AP_DERIVE_RAISES, FD_AP_ELEM_REL, FD_AP_GEN, FD_AP_GEN_LOADED, FD_AP_INDEX, FD_AP_IS_TABLE,
    FD_AP_MEMBERS, FD_AP_PG_DERIVE, FD_AP_REL, FD_AP_RELID, FD_AP_ROOT, FD_AP_SCH, FD_AP_SPEC,
    FD_AP_TAB_ATT, FD_AP_UNMATCHED_NULL, FD_AP_WHY, FD_AP_WHY_AT, FD_AP_XSEED, FD_COL_ATTNO,
    FD_COL_JLEAF, FD_COL_JMEMBER, FD_COL_JSONB_CAST, FD_COL_TYPID, FD_COLREL_JSON, FD_EXT_DIM,
    FD_EXT_ELEM_FN, FD_EXT_JEXPR, FD_EXT_KEXPR, FD_EXT_NDIMS, FD_EXT_ON, FD_EXT_RESID,
    FD_EXT_SERIES_LO, FD_EXT_UNNEST, FD_IDXOPT_KEYS, FD_IDXOPT_NCOLS, FD_IDXOPT_PRS, FD_NTEST_ARG,
    FD_NTEST_ISROW, FD_REL_MAXATT, FD_REL_RELID, FD_REL_RELIDS, FD_SCH_NATTS, FD_SPEC_GEN_WRITTEN,
    FD_SPEC_GENREF, FD_SPEC_JMEMBERS, FD_XDIM_FIRST_ROW, FD_XDIM_MODE, FD_XDIM_PROBED, NK_CONST,
    NK_FUNC, NK_NULLTEST, NK_OP, NK_VAR, PG_AGGKIND_NORMAL, PL_IXPR_VATT, PL_JMEMBER_VATT,
    PL_JVIRT_VATT, PL_MAX_JMEMBERS, PL_SAGG_E_EACH, PL_SCALE_DATUM, PL_SVD_NUM_EXPR, arr_get,
    arr_set, fd_addr, fd_get, fd_set, node_tags, p_bms_members, p_lappend, p_list_len,
    p_list_make2, p_list_make3, p_list_nth, with_cstr,
};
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
pub fn store_att(p: *mut sift_abi::PgNode, att: i32) -> i32 {
    let tab_att = fd_ptr(p, FD_AP_TAB_ATT);
    if !tab_att.is_null() && att > 0 {
        arr_get(tab_att, 2, (att - 1) as u64, true) as i32
    } else {
        att
    }
}

pub fn host_att(p: *mut sift_abi::PgNode, attno: i16) -> i32 {
    if fd_get(p, FD_AP_IS_TABLE) != 0 {
        let natts = fd_get(fd_addr(p, FD_AP_SCH), FD_SCH_NATTS) as i32;
        return if attno > 0 && i32::from(attno) <= natts {
            i32::from(attno)
        } else {
            0
        };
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

fn unmatched_ns(p: *mut sift_abi::PgNode, e: u64) -> Result<bool, SiftError> {
    let x = fd_ptr(p, FD_AP_XSEED);
    if x.is_null() || fd_get(p, FD_AP_UNMATCHED_NULL) != 0 {
        return Ok(false);
    }
    let ndims = fd_get(x, FD_EXT_NDIMS) as usize;
    let dim_base = fd_addr(x, FD_EXT_DIM);
    let dim_sz = (expressions::store_sizes()? >> 16) & 0xffff;
    for d in 0..ndims {
        let mode = fd_get(
            dim_base.wrapping_byte_add(d * dim_sz as usize),
            FD_XDIM_MODE,
        );
        if run::native_kind(mode)? != 0 {
            let above = checks::placeholder_above(e)?;
            return Ok(checks::nonstrict(PgPtr::new(above))? != 0);
        }
    }
    Ok(false)
}

pub fn col_mut_rs(p: *mut sift_abi::PgNode, node: u64, mode: i32) -> Result<u64, SiftError> {
    if node == 0 {
        return Ok(0);
    }
    if mode == 3 {
        return Ok(cte::columns(&[6, (p) as usize as u64, node, 0, 0, 0, 0, 0])?[0]);
    }
    mutate_expr(node as usize as *mut sift_abi::PgNode, &mut |n| {
        let (_, k, _) = node_tags(n as usize as *mut sift_abi::PgNode);
        if mode == 0 {
            let idx = fd_ptr(p, FD_AP_INDEX);
            if k == NK_VAR || idx.is_null() || fd_ptr(idx, FD_IDXOPT_PRS).is_null() {
                return Ok(Some(n));
            }
            let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
            let keys = fd_ptr(idx, FD_IDXOPT_KEYS);
            let prs = fd_ptr(idx, FD_IDXOPT_PRS);
            let json = fd_ptr(fd_ptr(p, FD_AP_COLREL), FD_COLREL_JSON);
            let mut j = 0usize;
            for i in 0..ncols {
                if arr_get(keys, 4, i as u64, true) == 0 {
                    let pe = p_list_nth(prs, j);
                    j += 1;
                    if pg_equal(pg_ptr(n), PgPtr::new(pe))?
                        && arr_get(json, 1, (i + 1) as u64, false) != 0
                        && !unmatched_ns(p, n)?
                    {
                        let relid = fd_get(fd_ptr(p, FD_AP_REL), FD_REL_RELID) as u32;
                        let v = make_var(
                            relid,
                            (PL_IXPR_VATT + (i as i32) + 1) as i16,
                            JSONBOID,
                            -1,
                            0,
                            0,
                        )?;
                        return Ok(Some(v));
                    }
                }
            }
        } else if mode == 1 {
            if k == NK_FUNC || k == NK_OP {
                let mut col = zero_col();
                let cp = ptr::from_mut(&mut col).cast::<c_void>();
                if plan_expr_column_rs(p, n, cp.cast())? {
                    let relid = fd_get(fd_ptr(p, FD_AP_REL), FD_REL_RELID) as u32;
                    let ti = expressions::expression_info(pg_ptr(n))?;
                    let v = make_var(
                        relid,
                        (PL_IXPR_VATT + col.attno) as i16,
                        ti[0] as u32,
                        ti[1] as i32,
                        ti[2] as u32,
                        0,
                    )?;
                    return Ok(Some(v));
                }
            }
        } else if mode == 2
            && k == NK_NULLTEST
            && fd_get(n as usize as *mut sift_abi::PgNode, FD_NTEST_ISROW) == 0
        {
            let pr = cte::columns(&[
                4,
                (p) as usize as u64,
                0,
                fd_get(n as usize as *mut sift_abi::PgNode, FD_NTEST_ARG),
                9,
                0,
                0,
                0,
            ])?[0] as usize as *mut sift_abi::PgNode;
            if !pr.is_null() {
                let nt = expressions::copy_node(pg_ptr(n))?.raw.cast::<c_void>();
                fd_set_ptr(nt, FD_NTEST_ARG, pr)?;
                return Ok(Some((nt) as usize as u64));
            }
        }
        Ok(None)
    })
}

fn doc_check_rs(p: *mut sift_abi::PgNode, node: u64, mode: i32) -> Result<bool, SiftError> {
    let relid = fd_get(fd_ptr(p, FD_AP_REL), FD_REL_RELID) as u32;
    let is_tab = fd_get(p, FD_AP_IS_TABLE) != 0;
    let jflags = expressions::json_features(p)?;
    walk_expr(node, false, &mut |n| {
        if mode == 0 {
            let dc = cte::columns(&[4, (p) as usize as u64, 0, n, 8, 0, 0, 0])?;
            let doc = dc[0] as usize as *mut sift_abi::PgNode;
            let path = dc[1] as usize as *mut sift_abi::PgNode;
            if doc.is_null() || read::var_no(doc) as u32 != relid || read::var_levelsup(doc) != 0 {
                return Ok(WalkCtrl::Recurse);
            }
            let vatt = read::var_attno(doc) as i32;
            if vatt >= PL_JMEMBER_VATT || (jflags & 16) == 0 || is_tab {
                return Ok(WalkCtrl::Skip);
            }
            let col = vatt - PL_IXPR_VATT;
            let idx = fd_ptr(p, FD_AP_INDEX);
            let ncols = if !idx.is_null() {
                fd_get(idx, FD_IDXOPT_NCOLS) as i32
            } else {
                0
            };
            let da = if !is_tab && col > 0 && col <= ncols {
                col
            } else {
                host_att(p, vatt as i16)
            };
            let decl = !path.is_null()
                && run::path_declared(p, store_att(p, da) as i64 as u64, path)? != 0;
            return Ok(if !decl {
                WalkCtrl::Stop
            } else {
                WalkCtrl::Skip
            });
        }
        if node_tags(n as usize as *mut sift_abi::PgNode).1 == NK_FUNC {
            let args = read::func_args(n as usize as *mut sift_abi::PgNode).cast::<c_void>();
            if p_list_len(args.cast()) == 1
                && checks::number_cast(read::func_id(n as usize as *mut sift_abi::PgNode))? != 0
                && cte::columns(&[
                    4,
                    (p) as usize as u64,
                    0,
                    (p_list_nth(args.cast(), 0)) as usize as u64,
                    8,
                    0,
                    0,
                    0,
                ])?[0]
                    != 0
            {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })
}

pub fn plan_unnest_keys_rs(p: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let x = fd_ptr(p, FD_AP_XSEED);
    Ok(!x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0 && (expressions::json_features(p)? & 1) != 0)
}

pub fn load_generated_cols_rs(p: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    if fd_get(p, FD_AP_GEN_LOADED) != 0 {
        return Ok(fd_get(p, FD_AP_GEN));
    }
    let relid = fd_get(p, FD_AP_RELID);
    let rel = expressions::table_open(relid, sift_pg_base::pg::LockMode::NO_LOCK)?;
    let res = (|| -> Result<u64, SiftError> {
        let natts = inspect::relation_info(rel.cast_const()).natts as usize;
        let mp = expressions::attrmap(natts as u64)?;
        let attnums = run::attr_numbers(mp)?;
        let tab_att = fd_ptr(p, FD_AP_TAB_ATT);
        for i in 1..=natts {
            arr_set(
                attnums,
                2,
                (i - 1) as u64,
                if !tab_att.is_null() { 0 } else { i as u64 },
            )?;
        }
        let prel = fd_ptr(p, FD_AP_REL);
        if !tab_att.is_null() {
            let max_attr = fd_get(prel, FD_REL_MAXATT) as usize;
            for i in 1..=max_attr {
                let ta = arr_get(tab_att, 2, (i - 1) as u64, true) as i32;
                if ta > 0 {
                    arr_set(attnums, 2, (ta - 1) as u64, i as u64)?;
                }
            }
        }
        let mut gen_list = fd_get(p, FD_AP_GEN);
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
            for k in p_bms_members(ats.cast()) {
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
            let v = make_var(
                rti,
                mapped_att,
                ai.ty as u32,
                ai.typmod as i32,
                ai.collation as u32,
                0,
            )?;
            gen_list = p_lappend(gen_list, p_list_make2(me, v)?)?;
        }
        fd_set(p, FD_AP_GEN, gen_list)?;
        fd_set(p, FD_AP_GEN_LOADED, 1)?;
        Ok(gen_list)
    })();
    let _ = pg::table_close(rel, sift_pg_base::pg::LockMode::NO_LOCK);
    res
}

fn commit_derive_col(
    p: *mut sift_abi::PgNode,
    expr: *mut PgNode,
    d: &CSiftAggDerive,
    rt: u32,
    scale: i32,
    collid: u32,
    co: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let max_d = snapshot::plan_limits().derived as i32;
    let spec_ptr = fd_addr(p, FD_AP_SPEC).cast::<CSiftAggSpec>();
    // SAFETY: `spec_ptr` is `AggPlan.spec`, `d` is initialized.
    let at = unsafe { add_derive_rs(spec_ptr, d, max_d) };
    if at == 0 {
        return Ok(false);
    }
    let root = fd_ptr(p, FD_AP_ROOT).cast::<PgNode>();
    let raises = if !root.is_null() {
        checks::planned_raises(PgPtr::new(root), PgPtr::new(expr))?
    } else {
        checks::may_raise(PgPtr::new(expr))?
    };
    if raises != 0 {
        fd_set(p, FD_AP_DERIVE_RAISES, 1)?;
    }
    // SAFETY: `co` points to a valid caller-provided `CSiftAggCol`.
    let dst = unsafe { &mut *co.cast::<CSiftAggCol>() };
    *dst = CSiftAggCol {
        attno: d.src.attno,
        typid: rt,
        scale,
        derive: at,
        collid,
        ..zero_col()
    };
    Ok(true)
}

fn cols_ext(
    co: *mut sift_abi::PgNode,
    op: u32,
    a: u64,
    b: u64,
    c: i32,
) -> Result<[u64; 4], SiftError> {
    let mut out = [0u64; 4];
    let p = a as usize as *mut sift_abi::PgNode;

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
            out[2] = if !er.is_null() {
                fd_get(er, FD_REL_RELID)
            } else {
                0
            };
        }
        801 => {
            if c < 0 {
                out[0] = expressions::column_scale(p, b)?;
            } else {
                out[0] = host_att(p, b as i16) as u32 as u64;
                if c > 0 {
                    let satt = store_att(p, b as i32);
                    out[1] = u64::from(
                        (b as i32) > 0
                            && satt > 0
                            && run::leaf_holds(p, satt as u64, c as u64)? != 0,
                    );
                }
            }
        }
        802 => {
            if !co.is_null() {
                // SAFETY: `co` points to a valid `CSiftAggCol` provided by the caller.
                let dst = unsafe { &mut *co.cast::<CSiftAggCol>() };
                *dst = CSiftAggCol {
                    attno: a as i32,
                    typid: b as u32,
                    scale: c,
                    ..zero_col()
                };
            }
        }
        803 => {
            if c == 0 {
                let vatt = read::var_attno(b as usize as *mut sift_abi::PgNode) as i32;
                if vatt >= PL_JMEMBER_VATT {
                    cte::columns(&[
                        3,
                        (p) as usize as u64,
                        (co) as usize as u64,
                        vatt as u64,
                        0,
                        0,
                        0,
                        0,
                    ])?;
                    out[0] = 1;
                    out[1] = 1;
                } else if vatt >= PL_JVIRT_VATT {
                    out[0] = 1;
                    out[1] = cte::columns(&[
                        4,
                        (p) as usize as u64,
                        (co) as usize as u64,
                        b,
                        0,
                        0,
                        0,
                        0,
                    ])?[0];
                }
            } else if c == 1 {
                out[0] =
                    cte::columns(&[4, (p) as usize as u64, (co) as usize as u64, b, 1, 0, 0, 0])?
                        [0];
            } else {
                let ex = if fd_ptr(p, FD_AP_COLREL).is_null() {
                    b
                } else {
                    col_mut_rs(p, b, 0)?
                };
                out[0] =
                    cte::columns(&[4, (p) as usize as u64, (co) as usize as u64, ex, 2, 0, 0, 0])?
                        [0];
            }
        }
        804 => {
            if c == 2 {
                let rt = fd_ptr(p, FD_AP_ROOT).cast::<PgNode>();
                out[0] = if !rt.is_null() {
                    checks::planned_raises(PgPtr::new(rt), pg_ptr(b))?
                } else {
                    checks::may_raise(pg_ptr(b))?
                };
            } else if c == 3 {
                out[0] = u64::from(unmatched_ns(p, b)?);
            } else {
                let mut d = zero_derive();
                let dp = ptr::from_mut(&mut d).cast::<c_void>();
                let r = cte::columns(&[
                    5,
                    (p) as usize as u64,
                    (dp) as usize as u64,
                    b,
                    0,
                    u64::from(c != 0),
                    0,
                    0,
                ])?;
                if r[0] != 0 {
                    let scale = if u64::from(d.kind) == PL_SVD_NUM_EXPR {
                        d.aux as i32
                    } else {
                        0
                    };
                    if commit_derive_col(
                        p,
                        b as usize as *mut PgNode,
                        &d,
                        r[1] as u32,
                        scale,
                        0,
                        co,
                    )? {
                        out[0] = 1;
                    }
                }
            }
        }
        805 => {
            if c == 2 {
                let attno = fd_get(co, FD_COL_ATTNO);
                let jleaf = (fd_get(co, FD_COL_JLEAF) as i32 - 1) as i64 as u64;
                let typid = fd_get(co, FD_COL_TYPID);
                let head = p_list_make3(
                    expressions::make_integer(attno)?.raw.cast(),
                    expressions::make_integer(jleaf)?.raw.cast(),
                    expressions::make_integer(typid)?.raw.cast(),
                )? as usize as *mut PgNode;
                let mem = expressions::concat(PgPtr::new(head), pg_ptr(b))?.raw;
                let spec = fd_addr(p, FD_AP_SPEC);
                let jmembers = fd_ptr(spec, FD_SPEC_JMEMBERS);
                let mut found = false;
                for (idx, &kn) in crate::plan::cte::leaf::p_list_slice(jmembers)
                    .iter()
                    .enumerate()
                {
                    if pg_equal(pg_ptr(kn), PgPtr::new(mem))? {
                        fd_set(co, FD_COL_JMEMBER, (idx + 1) as u64)?;
                        out[0] = 1;
                        found = true;
                        break;
                    }
                }
                if !found && p_list_len(jmembers) < PL_MAX_JMEMBERS {
                    let nj = p_lappend((jmembers) as usize as u64, (mem) as usize as u64)? as usize
                        as *mut sift_abi::PgNode;
                    fd_set_ptr(spec, FD_SPEC_JMEMBERS, nj)?;
                    fd_set(co, FD_COL_JMEMBER, p_list_len(nj) as u64)?;
                    out[0] = 1;
                }
            } else {
                let jfl = expressions::json_features(p)?;
                let mut path = ptr::null_mut::<sift_abi::PgNode>();
                let mut len = false;
                if c == 1 && (jfl & 4) != 0 {
                    let a0 = p_list_nth(
                        read::func_args(b as usize as *mut sift_abi::PgNode).cast(),
                        0,
                    )
                    .cast::<c_void>();
                    let dc = cte::columns(&[
                        4,
                        (p) as usize as u64,
                        0,
                        (a0) as usize as u64,
                        8,
                        0,
                        0,
                        0,
                    ])?;
                    let doc = dc[0];
                    path = (dc[1] as usize as *mut sift_abi::PgNode).cast();
                    if doc != 0 && p_list_len(path.cast()) <= 1 {
                        let s0 = if !path.is_null() {
                            p_list_nth(path.cast(), 0).cast::<c_void>()
                        } else {
                            ptr::null_mut()
                        };
                        let dg = cte::columns(&[
                            4,
                            (p) as usize as u64,
                            0,
                            doc,
                            5,
                            (s0) as usize as u64,
                            0,
                            0,
                        ])?;
                        let grp = dg[2] as i64 as i32;
                        if dg[0] != 0 && grp >= 0 {
                            // SAFETY: `co` points to a valid caller-provided `CSiftAggCol`.
                            let dst = unsafe { &mut *co.cast::<CSiftAggCol>() };
                            *dst = CSiftAggCol {
                                attno: dg[1] as i32,
                                typid: INT4OID,
                                jleaf: grp + 1,
                                ..zero_col()
                            };
                            len = true;
                        }
                    }
                }
                let matched = len
                    || ((fd_get(p, FD_AP_MEMBERS) != 0 || (jfl & 2) != 0) && {
                        let mm = cte::columns(&[
                            4,
                            (p) as usize as u64,
                            (co) as usize as u64,
                            b,
                            4,
                            0,
                            0,
                            0,
                        ])?;
                        path = (mm[1] as usize as *mut sift_abi::PgNode).cast();
                        mm[0] != 0
                    });
                if matched {
                    let (lp, sk) = if !len {
                        let li = cte::columns(&[
                            4,
                            (p) as usize as u64,
                            (co) as usize as u64,
                            0,
                            6,
                            0,
                            0,
                            0,
                        ])?;
                        (li[0] as u32, li[1])
                    } else {
                        ((-1i32) as u32, 0u64)
                    };
                    let plen = p_list_len(path.cast());
                    let last_const = plen > 0
                        && node_tags(p_list_nth(path.cast(), plen - 1).cast()).1 == NK_CONST;
                    let ty = fd_get(co, FD_COL_TYPID);
                    let jc = fd_get(co, FD_COL_JSONB_CAST) != 0;
                    out[0] = 1;
                    out[1] = u64::from(len)
                        | (u64::from(last_const) << 1)
                        | (u64::from(jc) << 2)
                        | (u64::from(path.is_null()) << 3)
                        | (ty << 32);
                    out[2] = u64::from(lp) | (sk << 32);
                    out[3] = (path) as usize as u64;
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
                        checks::virtual_opt(PgPtr::new(rt), PgPtr::new(je))? != 0
                    } else {
                        checks::may_raise(PgPtr::new(je))? != 0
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
                let dptr = (fd_addr(x, FD_EXT_DIM) as usize as u64) + b * dim_sz;
                let on_val = arr_get(fd_addr(x, FD_EXT_ON), 8, b, false);
                out = [
                    fd_get(dptr as usize as *mut sift_abi::PgNode, FD_XDIM_MODE),
                    u64::from(on_val != 0),
                    fd_get(dptr as usize as *mut sift_abi::PgNode, FD_XDIM_FIRST_ROW),
                    fd_get(dptr as usize as *mut sift_abi::PgNode, FD_XDIM_PROBED),
                ];
            }
        }
        807 => {
            let args = read::agg_args(a as usize as *mut sift_abi::PgNode).cast::<PgNode>();
            let dargs =
                fd_ptr(a as usize as *mut sift_abi::PgNode, FD_AGG_DIRECTARGS).cast::<PgNode>();
            let raises = checks::may_raise(PgPtr::new(args))? != 0
                || checks::may_raise(PgPtr::new(dargs))? != 0
                || checks::may_raise(PgPtr::new(
                    fd_ptr(a as usize as *mut sift_abi::PgNode, FD_AGG_FILTER).cast::<PgNode>(),
                ))? != 0
                || checks::sort_raises(
                    PgPtr::new(
                        fd_ptr(a as usize as *mut sift_abi::PgNode, FD_AGG_ORDER).cast::<PgNode>(),
                    ),
                    PgPtr::new(args),
                )? != 0
                || checks::sort_raises(
                    PgPtr::new(
                        fd_ptr(a as usize as *mut sift_abi::PgNode, FD_AGG_DISTINCT)
                            .cast::<PgNode>(),
                    ),
                    PgPtr::new(args),
                )? != 0
                || (fd_get(a as usize as *mut sift_abi::PgNode, FD_AGG_KIND) != PG_AGGKIND_NORMAL
                    && !dargs.is_null())
                || checks::transition_raises(a as usize as *mut sift_abi::PgNode)? != 0;
            out[0] = u64::from(raises);
            out[1] = read::agg_fnoid(a as usize as *mut sift_abi::PgNode);
        }
        808 => {
            let mut e = b;
            let idx = fd_ptr(p, FD_AP_INDEX);
            if !idx.is_null() && !fd_ptr(idx, FD_IDXOPT_PRS).is_null() {
                e = col_mut_rs(p, e, 1)?;
            }
            let x = fd_ptr(p, FD_AP_XSEED);
            if !fd_ptr(p, FD_AP_ELEM_REL).is_null()
                && !x.is_null()
                && (fd_get(x, FD_EXT_ELEM_FN) as i32) >= PL_SAGG_E_EACH
            {
                e = col_mut_rs(p, e, 3)?;
            }
            if expressions::planner_enabled()? == 0 || !doc_check_rs(p, e, 1)? {
                let sp = checks::tests_split(p, e as usize as *mut sift_abi::PgNode)?;
                let jv = cte::columns(&[
                    4,
                    (p) as usize as u64,
                    0,
                    (sp) as usize as u64,
                    7,
                    1,
                    0,
                    0,
                ])?[0] as usize as *mut sift_abi::PgNode;
                let ev = checks::elem_reads(p, jv)?;
                e = col_mut_rs(p, (ev) as usize as u64, 2)?;
                out[0] = u64::from(!doc_check_rs(p, e, 0)?);
                out[1] = e;
            }
        }
        809 => {
            if c >= 2 {
                let ok = fd_get(p, FD_AP_UNMATCHED_NULL) == 0
                    && checks::placeholder_below(b as usize as *mut sift_abi::PgNode)? == 0
                    && cte::columns(&[
                        4,
                        (p) as usize as u64,
                        (co) as usize as u64,
                        b,
                        3,
                        u64::from(c == 3),
                        0,
                        0,
                    ])?[0]
                        != 0;
                out[0] = u64::from(ok);
            } else {
                let key = c != 0;
                let below = !pg_equal(pg_ptr(b), PgPtr::new(checks::placeholder_above(b)?))?;
                let ex = expressions::strip_below_join(b as usize as *mut sift_abi::PgNode)?
                    .cast::<PgNode>();
                let mut d = zero_derive();
                let dp = ptr::from_mut(&mut d).cast::<c_void>();
                let allow = !below && (key || !fd_ptr(p, FD_AP_XSEED).is_null());
                let r = cte::columns(&[
                    5,
                    (p) as usize as u64,
                    (dp) as usize as u64,
                    u64_p(ex),
                    1,
                    u64::from(allow),
                    0,
                    0,
                ])?;
                if r[0] != 0 {
                    let rt = r[1] as u32;
                    let tf = checks::type_support(u64::from(rt))?;
                    let native = (tf & 1) != 0;
                    let generic = (tf & 2) != 0;
                    let dkey = (tf & 4) != 0;
                    let genkey = (tf & 8) != 0;
                    let dm = !key && !native && dkey;
                    if native || dm || (key && generic && genkey) {
                        let coll = expressions::expression_info(PgPtr::new(ex))?[2] as u32;
                        let sc = if dm { PL_SCALE_DATUM } else { 0 };
                        if commit_derive_col(p, ex, &d, rt, sc, coll, co)? {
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
                    let vn = expressions::varnos(PgPtr::new(wa))?.raw;
                    let relids = fd_ptr(fd_ptr(p, FD_AP_REL), FD_REL_RELIDS).cast::<PgNode>();
                    if expressions::bitmap_subset(PgPtr::new(vn), PgPtr::new(relids))? != 0 {
                        dt = cte::columns(&[7, u64_p(p), 1, 0, 0, 0, 0, 0])?[0];
                    }
                }
                cte::columns(&[7, u64_p(p), 2, dt, 0, 0, 0, 0])?;
            }
        },
        811 => {
            let mut e = b;
            let x = fd_ptr(p, FD_AP_XSEED);
            if (c & 2) == 0
                && (c & 1) != 0
                && !fd_ptr(p, FD_AP_ELEM_REL).is_null()
                && !x.is_null()
                && (fd_get(x, FD_EXT_ELEM_FN) as i32) >= PL_SAGG_E_EACH
                && expressions::expression_info(pg_ptr(e))?[0] as u32 == NUMERICOID
            {
                e = col_mut_rs(p, e, 3)?;
            }
            if !x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0 && !plan_unnest_keys_rs(p)? {
                out[0] = e;
            } else {
                let ex = if (!x.is_null() && fd_get(x, FD_EXT_UNNEST) != 0)
                    || fd_ptr(p, FD_AP_COLREL).is_null()
                {
                    e
                } else {
                    col_mut_rs(p, e, 0)?
                };
                out[0] = cte::columns(&[
                    4,
                    u64_p(p),
                    0,
                    ex,
                    7,
                    u64::from((c & 1) != 0),
                    u64::from((c & 2) != 0),
                    0,
                ])?[0];
            }
        }
        812 => {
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
                            if pg_equal(pg_ptr(b), PgPtr::new(pe))? {
                                if !unmatched_ns(p, b)? {
                                    out[0] = 1;
                                    out[1] = (i + 1) as u64;
                                }
                                break;
                            }
                        }
                    }
                }
            } else if c == 1
                && fd_get(p, FD_AP_IS_TABLE) != 0
                && node_tags(b as usize as *mut sift_abi::PgNode).1 != NK_VAR
            {
                let gens = load_generated_cols_rs(p)? as usize as *mut sift_abi::PgNode;
                for &pair in crate::plan::cte::leaf::p_list_slice(gens) {
                    if pg_equal(
                        pg_ptr(b),
                        PgPtr::new(p_list_nth(pair as usize as *mut sift_abi::PgNode, 0)),
                    )? && !unmatched_ns(p, b)?
                    {
                        out[0] = 1;
                        out[1] = u64_p(p_list_nth(pair as usize as *mut sift_abi::PgNode, 1));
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
pub fn with_cols_host<R>(co: *mut sift_abi::PgNode, f: impl FnOnce(&PlanRestHost<'_>) -> R) -> R {
    let ext = PlanRestHost::bind(move |op, a, b, c, _, _, _| cols_ext(co, op, a, b, c));
    let host = PlanRestHost::new(&ext);
    f(&host)
}

pub use crate::plan::cte::cols_api::*;
