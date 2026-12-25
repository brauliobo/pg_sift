//! Safe Rust implementation of column resolution, derivations, table/index
//! schema setup, and refusal reporting (`sift_planner::plan_rewrites::cols`),
//! replacing `src/host_pg/agg_plan_pl_cols.c`.

#![cfg(feature = "host-pg")]
#![allow(unused_imports)]

use core::ffi::{c_int, c_void};

use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, NUMERICOID,
    TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_plan_ir::pg_ast::PgPtr;
use sift_planner::plan_rewrites::{PlanHost, dispatch_entry};

use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive};
use crate::agg2_planner_ffi::plan_rewrites_ffi::{add_derive_rs, remap_parent_schema_rs};
use crate::guard::host_try;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::tbc_rest_ffi::agg_join_ffi::invoke_ext;

use super::pg_host::pg_equal;
use super::pl_cte_engines::pg_cb_rs;
use super::pl_cte_leaf::{
    FD_AGG_ARGS, FD_AGG_DIRECTARGS, FD_AGG_DISTINCT, FD_AGG_FILTER, FD_AGG_FNOID, FD_AGG_KIND,
    FD_AGG_ORDER, FD_AP_COLREL, FD_AP_DERIVE_RAISES, FD_AP_ELEM_REL, FD_AP_GEN, FD_AP_GEN_LOADED,
    FD_AP_INDEX, FD_AP_IS_TABLE, FD_AP_MEMBERS, FD_AP_NUM_PATHS, FD_AP_OPS, FD_AP_PAIR_DOC,
    FD_AP_PG_DERIVE, FD_AP_REL, FD_AP_RELID, FD_AP_ROOT, FD_AP_SCH, FD_AP_SPEC, FD_AP_TAB_ATT,
    FD_AP_UNMATCHED_NULL, FD_AP_WHY, FD_AP_WHY_AT, FD_AP_XSEED, FD_COL_ATTNO, FD_COL_JLEAF,
    FD_COL_JMEMBER, FD_COL_JSONB_CAST, FD_COL_TYPID, FD_COLREL_FIRST, FD_COLREL_JSON,
    FD_COLREL_NLEAVES, FD_COLREL_SCHEMA, FD_COLREL_STALE, FD_EXT_DIM, FD_EXT_ELEM_ATTNO,
    FD_EXT_ELEM_FN, FD_EXT_ELEM_KEY, FD_EXT_ELEM_LEFT, FD_EXT_ELEM_SEMI, FD_EXT_JEXPR,
    FD_EXT_KEXPR, FD_EXT_NDIMS, FD_EXT_ON, FD_EXT_RESID, FD_EXT_SERIES_LO, FD_EXT_UNNEST,
    FD_FE_ARGS, FD_FE_FUNCID, FD_IDXOPT_KEYS, FD_IDXOPT_NCOLS, FD_IDXOPT_OPFAM, FD_IDXOPT_PRS,
    FD_NTEST_ARG, FD_NTEST_ISROW, FD_REL_MAXATT, FD_REL_NOTNULL, FD_REL_RELID, FD_REL_RELIDS,
    FD_SCH_ATT_FIRST, FD_SCH_ATT_NLEAVES, FD_SCH_ATT_OPFAM, FD_SCH_ATTS, FD_SCH_LEAVES,
    FD_SCH_NATTS, FD_SPEC_GEN_WRITTEN, FD_SPEC_GENREF, FD_SPEC_JMEMBERS, FD_VAR_ATTNO,
    FD_VAR_LVLSUP, FD_VAR_NO, FD_VAR_TYPE, FD_XDIM_FIRST_ROW, FD_XDIM_MODE, FD_XDIM_PROBED,
    NK_CONST, NK_FUNC, NK_NULLTEST, NK_OP, NK_VAR, PG_AGGKIND_NORMAL, PL_IXPR_VATT,
    PL_JMEMBER_VATT, PL_JVIRT_VATT, PL_MAX_JMEMBERS, PL_MAX_TUPLE_ATTR, PL_SAGG_E_EACH,
    PL_SCALE_DATUM, PL_SVD_NUM_EXPR, arr_get, arr_set, fd_addr, fd_get, fd_set, leaf, node_tags,
    p_bms_add, p_bms_members, p_lappend, p_list_len, p_list_make2, p_list_make3, p_list_nth,
    p_list_vec, pred, pred_full, void_op, with_cstr,
};
use super::pl_cte_tree::{WalkCtrl, make_var, mutate_expr, walk_expr};

unsafe extern "C" {
    fn sift_plan_bridge_cb(
        ctx: *mut c_void,
        op: u32,
        a: u64,
        b: u64,
        c: c_int,
        in_u64: *const u64,
        n_u64: c_int,
        in_i32: *const i32,
        n_i32: c_int,
        io_u8: *mut u8,
        n_u8: c_int,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
pub(super) fn zero_col() -> CSiftAggCol {
    // SAFETY: `CSiftAggCol` is a POD `#[repr(C)]` struct where all-zeroes is valid.
    unsafe { core::mem::zeroed() }
}

#[inline]
fn zero_derive() -> CSiftAggDerive {
    // SAFETY: `CSiftAggDerive` is a POD `#[repr(C)]` struct where all-zeroes is valid.
    unsafe { core::mem::zeroed() }
}

#[inline]
pub(super) fn store_att(p: u64, att: i32) -> i32 {
    let tab_att = fd_get(p, FD_AP_TAB_ATT);
    if tab_att != 0 && att > 0 {
        arr_get(tab_att, 2, (att - 1) as u64, true) as i32
    } else {
        att
    }
}

pub(super) fn host_att(p: u64, attno: i16) -> i32 {
    if fd_get(p, FD_AP_IS_TABLE) != 0 {
        let natts = fd_get(fd_addr(p, FD_AP_SCH), FD_SCH_NATTS) as i32;
        return if attno > 0 && i32::from(attno) <= natts {
            i32::from(attno)
        } else {
            0
        };
    }
    let idx = fd_get(p, FD_AP_INDEX);
    if idx == 0 || attno <= 0 {
        return 0;
    }
    let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
    let keys = fd_get(idx, FD_IDXOPT_KEYS);
    for i in 0..ncols {
        if arr_get(keys, 4, i as u64, true) as i32 == i32::from(attno) {
            return (i + 1) as i32;
        }
    }
    0
}

fn unmatched_ns(p: u64, e: u64) -> Result<bool, SiftError> {
    let x = fd_get(p, FD_AP_XSEED);
    if x == 0 || fd_get(p, FD_AP_UNMATCHED_NULL) != 0 {
        return Ok(false);
    }
    let ndims = fd_get(x, FD_EXT_NDIMS) as usize;
    let dim_base = fd_addr(x, FD_EXT_DIM);
    let dim_sz = (pred(152, 0, 0, 0)? >> 16) & 0xffff;
    for d in 0..ndims {
        let mode = fd_get(dim_base + (d as u64) * dim_sz, FD_XDIM_MODE);
        if pred(54, mode, 0, 0)? != 0 {
            let above = pred(51, e, 0, 0)?;
            return Ok(pred(112, above, 0, 0)? != 0);
        }
    }
    Ok(false)
}

pub(super) fn col_mut_rs(p: u64, node: u64, mode: i32) -> Result<u64, SiftError> {
    if node == 0 {
        return Ok(0);
    }
    if mode == 3 {
        return Ok(leaf(14, &[6, p, node])?[0]);
    }
    mutate_expr(node, &mut |n| {
        let (_, k, _) = node_tags(n);
        if mode == 0 {
            let idx = fd_get(p, FD_AP_INDEX);
            if k == NK_VAR || idx == 0 || fd_get(idx, FD_IDXOPT_PRS) == 0 {
                return Ok(Some(n));
            }
            let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
            let keys = fd_get(idx, FD_IDXOPT_KEYS);
            let prs = fd_get(idx, FD_IDXOPT_PRS);
            let json = fd_get(fd_get(p, FD_AP_COLREL), FD_COLREL_JSON);
            let mut j = 0usize;
            for i in 0..ncols {
                if arr_get(keys, 4, i as u64, true) == 0 {
                    let pe = p_list_nth(prs, j);
                    j += 1;
                    if pg_equal(PgPtr(n), PgPtr(pe))?
                        && arr_get(json, 1, (i + 1) as u64, false) != 0
                        && !unmatched_ns(p, n)?
                    {
                        let relid = fd_get(fd_get(p, FD_AP_REL), FD_REL_RELID) as u32;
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
                let cp = core::ptr::from_mut(&mut col) as usize as u64;
                if plan_expr_column_rs(p, n, cp)? {
                    let relid = fd_get(fd_get(p, FD_AP_REL), FD_REL_RELID) as u32;
                    let ti = pred_full(71, &[n])?;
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
        } else if mode == 2 && k == NK_NULLTEST && fd_get(n, FD_NTEST_ISROW) == 0 {
            let pr = leaf(14, &[4, p, 0, fd_get(n, FD_NTEST_ARG), 9])?[0];
            if pr != 0 {
                let nt = pred(63, n, 0, 0)?;
                fd_set(nt, FD_NTEST_ARG, pr)?;
                return Ok(Some(nt));
            }
        }
        Ok(None)
    })
}

fn doc_check_rs(p: u64, node: u64, mode: i32) -> Result<bool, SiftError> {
    let relid = fd_get(fd_get(p, FD_AP_REL), FD_REL_RELID) as u32;
    let is_tab = fd_get(p, FD_AP_IS_TABLE) != 0;
    let jflags = pred(157, p, 0, 0)?;
    walk_expr(node, false, &mut |n| {
        if mode == 0 {
            let dc = leaf(14, &[4, p, 0, n, 8])?;
            let doc = dc[0];
            let path = dc[1];
            if doc == 0 || fd_get(doc, FD_VAR_NO) as u32 != relid || fd_get(doc, FD_VAR_LVLSUP) != 0
            {
                return Ok(WalkCtrl::Recurse);
            }
            let vatt = fd_get(doc, FD_VAR_ATTNO) as i32;
            if vatt >= PL_JMEMBER_VATT || (jflags & 16) == 0 || is_tab {
                return Ok(WalkCtrl::Skip);
            }
            let col = vatt - PL_IXPR_VATT;
            let idx = fd_get(p, FD_AP_INDEX);
            let ncols = if idx != 0 {
                fd_get(idx, FD_IDXOPT_NCOLS) as i32
            } else {
                0
            };
            let da = if !is_tab && col > 0 && col <= ncols {
                col
            } else {
                host_att(p, vatt as i16)
            };
            let decl = path != 0 && pred(156, p, store_att(p, da) as i64 as u64, path)? != 0;
            return Ok(if !decl {
                WalkCtrl::Stop
            } else {
                WalkCtrl::Skip
            });
        }
        if node_tags(n).1 == NK_FUNC {
            let args = fd_get(n, FD_FE_ARGS);
            if p_list_len(args) == 1
                && pred(49, fd_get(n, FD_FE_FUNCID), 0, 0)? != 0
                && leaf(14, &[4, p, 0, p_list_nth(args, 0), 8])?[0] != 0
            {
                return Ok(WalkCtrl::Stop);
            }
        }
        Ok(WalkCtrl::Recurse)
    })
}

pub(crate) fn plan_unnest_keys_rs(p: u64) -> Result<bool, SiftError> {
    let x = fd_get(p, FD_AP_XSEED);
    Ok(x != 0 && fd_get(x, FD_EXT_UNNEST) != 0 && (pred(157, p, 0, 0)? & 1) != 0)
}

pub(super) fn load_generated_cols_rs(p: u64) -> Result<u64, SiftError> {
    if fd_get(p, FD_AP_GEN_LOADED) != 0 {
        return Ok(fd_get(p, FD_AP_GEN));
    }
    let relid = fd_get(p, FD_AP_RELID);
    let rel = pred(142, relid, 0, 0)?; // NoLock = 0
    let res = (|| -> Result<u64, SiftError> {
        let natts = leaf(12, &[6, rel, 0])?[0] as usize;
        let mp = pred(145, natts as u64, 0, 0)?;
        let attnums = pred(160, mp, 0, 0)?;
        let tab_att = fd_get(p, FD_AP_TAB_ATT);
        for i in 1..=natts {
            arr_set(
                attnums,
                2,
                (i - 1) as u64,
                if tab_att != 0 { 0 } else { i as u64 },
            )?;
        }
        let prel = fd_get(p, FD_AP_REL);
        if tab_att != 0 {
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
            let ai = leaf(12, &[6, rel, i as u64])?;
            if ai[0] == 0 {
                continue;
            }
            let ex = pred(146, rel, i as u64, 0)?;
            let pv = leaf(12, &[7, ex])?;
            let ats = pv[0];
            let first_low = pv[1] as i64 as i32;
            let mut ok = true;
            for k in p_bms_members(ats) {
                let att = (k as i32) + first_low;
                if att <= 0 || arr_get(attnums, 2, (att - 1) as u64, true) == 0 {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let me = leaf(12, &[8, ex, mp])?[0];
            void_op(2, &[me, 1, u64::from(rti), 0])?;
            let v = make_var(rti, mapped_att, ai[1] as u32, ai[2] as i32, ai[3] as u32, 0)?;
            gen_list = p_lappend(gen_list, p_list_make2(me, v)?)?;
        }
        fd_set(p, FD_AP_GEN, gen_list)?;
        fd_set(p, FD_AP_GEN_LOADED, 1)?;
        Ok(gen_list)
    })();
    let _ = void_op(11, &[rel]);
    res
}

fn commit_derive_col(
    p: u64,
    expr: u64,
    d: &CSiftAggDerive,
    rt: u32,
    scale: i32,
    collid: u32,
    co: u64,
) -> Result<bool, SiftError> {
    let max_d = pred_full(70, &[])?[1] as c_int;
    let spec_ptr = fd_addr(p, FD_AP_SPEC) as usize as *mut CSiftAggSpec;
    // SAFETY: `spec_ptr` is `AggPlan.spec`, `d` is initialized.
    let at = unsafe { add_derive_rs(spec_ptr, d, max_d) };
    if at == 0 {
        return Ok(false);
    }
    let root = fd_get(p, FD_AP_ROOT);
    let raises = if root != 0 {
        pred(28, root, expr, 0)?
    } else {
        pred(108, expr, 0, 0)?
    };
    if raises != 0 {
        fd_set(p, FD_AP_DERIVE_RAISES, 1)?;
    }
    // SAFETY: `co` points to a valid caller-provided `CSiftAggCol`.
    let dst = unsafe { &mut *(co as usize as *mut CSiftAggCol) };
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

pub(super) struct ColsHost {
    pub(super) col_out: u64,
}

impl PlanHost for ColsHost {
    type Error = SiftError;

    fn pg(&self, op: u32, a: u64, b: u64, c: i32) -> Result<[u64; 4], SiftError> {
        pg_cb_rs(op, a, b, c)
    }

    fn br(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        in_u64: &[u64],
        in_i32: &[i32],
        io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        // SAFETY: `sift_plan_bridge_cb` is `SIFT_HOST_TRY`-guarded; slices and `out` are valid.
        host_try(|eb| unsafe {
            invoke_ext(
                sift_plan_bridge_cb,
                self.col_out as usize as *mut c_void,
                (op, a, b, c),
                in_u64,
                in_i32,
                io_u8,
                &mut out,
                eb,
            )
        })?;
        Ok(out)
    }

    fn ext(
        &self,
        op: u32,
        a: u64,
        b: u64,
        c: i32,
        _in_u64: &[u64],
        _in_i32: &[i32],
        _io_u8: &mut [u8],
    ) -> Result<[u64; 4], SiftError> {
        let mut out = [0u64; 4];
        let p = a;
        let co = self.col_out;
        match op {
            800 => {
                let x = fd_get(p, FD_AP_XSEED);
                out[0] = fd_get(fd_get(p, FD_AP_REL), FD_REL_RELID);
                out[1] = u64::from(x != 0)
                    | (u64::from(x != 0 && fd_get(x, FD_EXT_UNNEST) != 0) << 1)
                    | (u64::from(plan_unnest_keys_rs(p)?) << 2)
                    | (u64::from(x != 0 && pred(55, x, 0, 0)? != 0) << 3)
                    | (u64::from(fd_get(p, FD_AP_PG_DERIVE) != 0) << 4);
                let er = fd_get(p, FD_AP_ELEM_REL);
                out[2] = if er != 0 { fd_get(er, FD_REL_RELID) } else { 0 };
            }
            801 => {
                if c < 0 {
                    out[0] = pred(159, p, b, 0)?;
                } else {
                    out[0] = host_att(p, b as i16) as u32 as u64;
                    if c > 0 {
                        let satt = store_att(p, b as i32);
                        out[1] = u64::from(
                            (b as i32) > 0 && satt > 0 && pred(155, p, satt as u64, c as u64)? != 0,
                        );
                    }
                }
            }
            802 => {
                if co != 0 {
                    // SAFETY: `co` points to a valid `CSiftAggCol` provided by the caller.
                    let dst = unsafe { &mut *(co as usize as *mut CSiftAggCol) };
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
                    let vatt = fd_get(b, FD_VAR_ATTNO) as i32;
                    if vatt >= PL_JMEMBER_VATT {
                        leaf(14, &[3, p, co, vatt as u64])?;
                        out[0] = 1;
                        out[1] = 1;
                    } else if vatt >= PL_JVIRT_VATT {
                        out[0] = 1;
                        out[1] = leaf(14, &[4, p, co, b, 0])?[0];
                    }
                } else if c == 1 {
                    out[0] = leaf(14, &[4, p, co, b, 1])?[0];
                } else {
                    let ex = if fd_get(p, FD_AP_COLREL) == 0 {
                        b
                    } else {
                        col_mut_rs(p, b, 0)?
                    };
                    out[0] = leaf(14, &[4, p, co, ex, 2, 0])?[0];
                }
            }
            804 => {
                if c == 2 {
                    let rt = fd_get(p, FD_AP_ROOT);
                    out[0] = if rt != 0 {
                        pred(28, rt, b, 0)?
                    } else {
                        pred(108, b, 0, 0)?
                    };
                } else if c == 3 {
                    out[0] = u64::from(unmatched_ns(p, b)?);
                } else {
                    let mut d = zero_derive();
                    let dp = core::ptr::from_mut(&mut d) as usize as u64;
                    let r = leaf(14, &[5, p, dp, b, 0, u64::from(c != 0)])?;
                    if r[0] != 0 {
                        let scale = if u64::from(d.kind) == PL_SVD_NUM_EXPR {
                            d.aux as i32
                        } else {
                            0
                        };
                        if commit_derive_col(p, b, &d, r[1] as u32, scale, 0, co)? {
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
                        pred(136, attno, 0, 0)?,
                        pred(136, jleaf, 0, 0)?,
                        pred(136, typid, 0, 0)?,
                    )?;
                    let mem = pred(85, head, b, 0)?;
                    let spec = fd_addr(p, FD_AP_SPEC);
                    let jmembers = fd_get(spec, FD_SPEC_JMEMBERS);
                    let mut found = false;
                    for (idx, kn) in p_list_vec(jmembers).into_iter().enumerate() {
                        if pg_equal(PgPtr(kn), PgPtr(mem))? {
                            fd_set(co, FD_COL_JMEMBER, (idx + 1) as u64)?;
                            out[0] = 1;
                            found = true;
                            break;
                        }
                    }
                    if !found && p_list_len(jmembers) < PL_MAX_JMEMBERS {
                        let nj = p_lappend(jmembers, mem)?;
                        fd_set(spec, FD_SPEC_JMEMBERS, nj)?;
                        fd_set(co, FD_COL_JMEMBER, p_list_len(nj) as u64)?;
                        out[0] = 1;
                    }
                } else {
                    let jfl = pred(157, p, 0, 0)?;
                    let mut path = 0u64;
                    let mut len = false;
                    if c == 1 && (jfl & 4) != 0 {
                        let a0 = p_list_nth(fd_get(b, FD_FE_ARGS), 0);
                        let dc = leaf(14, &[4, p, 0, a0, 8])?;
                        let doc = dc[0];
                        path = dc[1];
                        if doc != 0 && p_list_len(path) <= 1 {
                            let s0 = if path != 0 { p_list_nth(path, 0) } else { 0 };
                            let dg = leaf(14, &[4, p, 0, doc, 5, s0])?;
                            let grp = dg[2] as i64 as i32;
                            if dg[0] != 0 && grp >= 0 {
                                // SAFETY: `co` points to a valid caller-provided `CSiftAggCol`.
                                let dst = unsafe { &mut *(co as usize as *mut CSiftAggCol) };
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
                            let mm = leaf(14, &[4, p, co, b, 4, 0])?;
                            path = mm[1];
                            mm[0] != 0
                        });
                    if matched {
                        let (lp, sk) = if !len {
                            let li = leaf(14, &[4, p, co, 0, 6])?;
                            (li[0] as u32, li[1])
                        } else {
                            ((-1i32) as u32, 0u64)
                        };
                        let plen = p_list_len(path);
                        let last_const =
                            plen > 0 && node_tags(p_list_nth(path, plen - 1)).1 == NK_CONST;
                        let ty = fd_get(co, FD_COL_TYPID);
                        let jc = fd_get(co, FD_COL_JSONB_CAST) != 0;
                        out[0] = 1;
                        out[1] = u64::from(len)
                            | (u64::from(last_const) << 1)
                            | (u64::from(jc) << 2)
                            | (u64::from(path == 0) << 3)
                            | (ty << 32);
                        out[2] = u64::from(lp) | (sk << 32);
                        out[3] = path;
                    }
                }
            }
            806 => {
                let x = fd_get(p, FD_AP_XSEED);
                if c == 0 {
                    let je = fd_get(x, FD_EXT_JEXPR);
                    let rt = fd_get(p, FD_AP_ROOT);
                    let jr = je != 0
                        && if rt != 0 {
                            pred(29, rt, je, 0)? != 0
                        } else {
                            pred(108, je, 0, 0)? != 0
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
                    let dim_sz = (pred(152, 0, 0, 0)? >> 16) & 0xffff;
                    let dptr = fd_addr(x, FD_EXT_DIM) + b * dim_sz;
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
                let args = fd_get(a, FD_AGG_ARGS);
                let dargs = fd_get(a, FD_AGG_DIRECTARGS);
                let raises = pred(108, args, 0, 0)? != 0
                    || pred(108, dargs, 0, 0)? != 0
                    || pred(108, fd_get(a, FD_AGG_FILTER), 0, 0)? != 0
                    || pred(27, fd_get(a, FD_AGG_ORDER), args, 0)? != 0
                    || pred(27, fd_get(a, FD_AGG_DISTINCT), args, 0)? != 0
                    || (fd_get(a, FD_AGG_KIND) != PG_AGGKIND_NORMAL && dargs != 0)
                    || pred(19, a, 0, 0)? != 0;
                out[0] = u64::from(raises);
                out[1] = fd_get(a, FD_AGG_FNOID);
            }
            808 => {
                let mut e = b;
                let idx = fd_get(p, FD_AP_INDEX);
                if idx != 0 && fd_get(idx, FD_IDXOPT_PRS) != 0 {
                    e = col_mut_rs(p, e, 1)?;
                }
                let x = fd_get(p, FD_AP_XSEED);
                if fd_get(p, FD_AP_ELEM_REL) != 0
                    && x != 0
                    && (fd_get(x, FD_EXT_ELEM_FN) as i32) >= PL_SAGG_E_EACH
                {
                    e = col_mut_rs(p, e, 3)?;
                }
                if pred(60, 0, 0, 0)? == 0 || !doc_check_rs(p, e, 1)? {
                    let sp = pred(58, p, e, 0)?;
                    let jv = leaf(14, &[4, p, 0, sp, 7, 1, 0])?[0];
                    let ev = pred(57, p, jv, 0)?;
                    e = col_mut_rs(p, ev, 2)?;
                    out[0] = u64::from(!doc_check_rs(p, e, 0)?);
                    out[1] = e;
                }
            }
            809 => {
                if c >= 2 {
                    let ok = fd_get(p, FD_AP_UNMATCHED_NULL) == 0
                        && pred(52, b, 0, 0)? == 0
                        && leaf(14, &[4, p, co, b, 3, u64::from(c == 3)])?[0] != 0;
                    out[0] = u64::from(ok);
                } else {
                    let key = c != 0;
                    let below = !pg_equal(PgPtr(b), PgPtr(pred(51, b, 0, 0)?))?;
                    let ex = pred(117, b, 0, 0)?;
                    let mut d = zero_derive();
                    let dp = core::ptr::from_mut(&mut d) as usize as u64;
                    let allow = !below && (key || fd_get(p, FD_AP_XSEED) != 0);
                    let r = leaf(14, &[5, p, dp, ex, 1, u64::from(allow)])?;
                    if r[0] != 0 {
                        let rt = r[1] as u32;
                        let tf = pred(116, u64::from(rt), 0, 0)?;
                        let native = (tf & 1) != 0;
                        let generic = (tf & 2) != 0;
                        let dkey = (tf & 4) != 0;
                        let genkey = (tf & 8) != 0;
                        let dm = !key && !native && dkey;
                        if native || dm || (key && generic && genkey) {
                            let coll = pred_full(71, &[ex])?[2] as u32;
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
                    out[0] = pred(53, 0, 0, 0)?;
                    out[1] = fd_get(p, FD_AP_WHY);
                    out[2] = fd_get(p, FD_AP_WHY_AT);
                }
                1 => out[0] = pred(161, p, b, 0)?,
                2 => {
                    out[0] = with_cstr(
                        "the condition calls a volatile function, which PostgreSQL evaluates for every row",
                        |s| pred(65, s, 0, 0),
                    )?;
                }
                _ => {
                    let mut dt = b;
                    let wa = fd_get(p, FD_AP_WHY_AT);
                    if dt == 0 && wa != 0 && pred(56, wa, 0, 0)? == 0 {
                        let vn = pred(104, wa, 0, 0)?;
                        let relids = fd_get(fd_get(p, FD_AP_REL), FD_REL_RELIDS);
                        if pred(92, vn, relids, 0)? != 0 {
                            dt = leaf(14, &[7, p, 1])?[0];
                        }
                    }
                    leaf(14, &[7, p, 2, dt])?;
                }
            },
            811 => {
                let mut e = b;
                let x = fd_get(p, FD_AP_XSEED);
                if (c & 2) == 0
                    && (c & 1) != 0
                    && fd_get(p, FD_AP_ELEM_REL) != 0
                    && x != 0
                    && (fd_get(x, FD_EXT_ELEM_FN) as i32) >= PL_SAGG_E_EACH
                    && pred(71, e, 0, 0)? as u32 == NUMERICOID
                {
                    e = col_mut_rs(p, e, 3)?;
                }
                if x != 0 && fd_get(x, FD_EXT_UNNEST) != 0 && !plan_unnest_keys_rs(p)? {
                    out[0] = e;
                } else {
                    let ex = if (x != 0 && fd_get(x, FD_EXT_UNNEST) != 0)
                        || fd_get(p, FD_AP_COLREL) == 0
                    {
                        e
                    } else {
                        col_mut_rs(p, e, 0)?
                    };
                    out[0] = leaf(
                        14,
                        &[
                            4,
                            p,
                            0,
                            ex,
                            7,
                            u64::from((c & 1) != 0),
                            u64::from((c & 2) != 0),
                        ],
                    )?[0];
                }
            }
            812 => {
                if c == 0 {
                    let idx = fd_get(p, FD_AP_INDEX);
                    if idx != 0 && fd_get(idx, FD_IDXOPT_PRS) != 0 {
                        let ncols = fd_get(idx, FD_IDXOPT_NCOLS) as usize;
                        let keys = fd_get(idx, FD_IDXOPT_KEYS);
                        let prs = fd_get(idx, FD_IDXOPT_PRS);
                        let mut k = 0usize;
                        for i in 0..ncols {
                            if arr_get(keys, 4, i as u64, true) == 0 {
                                let pe = p_list_nth(prs, k);
                                k += 1;
                                if pg_equal(PgPtr(b), PgPtr(pe))? {
                                    if !unmatched_ns(p, b)? {
                                        out[0] = 1;
                                        out[1] = (i + 1) as u64;
                                    }
                                    break;
                                }
                            }
                        }
                    }
                } else if c == 1 && fd_get(p, FD_AP_IS_TABLE) != 0 && node_tags(b).1 != NK_VAR {
                    let gens = load_generated_cols_rs(p)?;
                    for pair in p_list_vec(gens) {
                        if pg_equal(PgPtr(b), PgPtr(p_list_nth(pair, 0)))? && !unmatched_ns(p, b)? {
                            out[0] = 1;
                            out[1] = p_list_nth(pair, 1);
                            break;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

pub(crate) use super::pl_cte_cols_api::*;
