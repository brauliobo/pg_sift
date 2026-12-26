//! `cat` backend for `agg::plan::scope::pg`, including the Rust-migrated
//! AST walkers (`reads_rel`, `sublink_id`, `scope_var_mutator`), `sift_int_key`
//! array loop, and `JsonPath` lax filter matcher.

#![cfg(feature = "host-pg")]

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg::plan::host::client as ap_host;
use crate::agg::plan::host::client::{
    SiftApArgs, ap_op, fd_batch, fd_set, list_q, make_node_op, mem_op, node_tags,
};
use crate::agg::plan::host::fields::*;

pub(crate) struct ReadsRelCtx {
    pub(crate) rel: u32,
}

pub(crate) unsafe extern "C" fn reads_rel_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    if n.is_null() {
        return false;
    }
    // SAFETY: `ctx` is `&mut ReadsRelCtx` passed by `run_reads_rel_walker`.
    let c = unsafe { &mut *ctx.cast::<ReadsRelCtx>() };
    let tag = node_tags(n, false).1;
    let res = (|| -> Result<bool, SiftError> {
        if tag == 1 {
            let mut a = SiftApArgs::default();
            a.u[0] = 4;
            a.u[1] = 1; // query_tree_walker
            a.i[0] = 1 << 4; // QTW_EXAMINE_RTES_BEFORE
            a.p[0] = n;
            a.p[1] = reads_rel_cb as *const () as *mut c_void;
            a.p[2] = ctx;
            ap_op(5, &mut a)?;
            return Ok(a.u[0] != 0);
        }
        if tag == 23 {
            let [rk, rid] = fd_batch(n, [FD_RANGETBLENTRY_RTEKIND, FD_RANGETBLENTRY_RELID]);
            return Ok(rk == 0 && rid as u32 == c.rel);
        }
        let mut a = SiftApArgs::default();
        a.u[0] = 4;
        a.p[0] = n;
        a.p[1] = reads_rel_cb as *const () as *mut c_void;
        a.p[2] = ctx;
        ap_op(5, &mut a)?;
        Ok(a.u[0] != 0)
    })();
    match res {
        Ok(v) => v,
        Err(e) => {
            // SAFETY: `st` and `err` are valid C callback error slots.
            unsafe {
                if let Some(eb) = err.as_mut() {
                    e.write_to_buf(eb);
                }
                *st = e.status();
            }
            true
        }
    }
}

pub(crate) struct SublinkIdCtx {
    pub(crate) target_id: i32,
    pub(crate) found_type: i32,
}

pub(crate) unsafe extern "C" fn sublink_id_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    if n.is_null() {
        return false;
    }
    // SAFETY: `ctx` is `&mut SublinkIdCtx`.
    let c = unsafe { &mut *ctx.cast::<SublinkIdCtx>() };
    if node_tags(n, false).1 == 27 {
        let [pid, slt] = fd_batch(n, [FD_SUBPLAN_PLAN_ID, FD_SUBPLAN_SUBLINKTYPE]);
        if pid as i32 == c.target_id {
            c.found_type = if slt == 5 { 5 } else { slt as i32 };
            return true;
        }
    }
    let mut a = SiftApArgs::default();
    a.u[0] = 4;
    a.p[0] = n;
    a.p[1] = sublink_id_cb as *const () as *mut c_void;
    a.p[2] = ctx;
    match ap_op(5, &mut a) {
        Ok(()) => a.u[0] != 0,
        Err(e) => {
            // SAFETY: `st` and `err` are valid C callback error slots.
            unsafe {
                if let Some(eb) = err.as_mut() {
                    e.write_to_buf(eb);
                }
                *st = e.status();
            }
            true
        }
    }
}

pub(crate) struct VarMutCtx {
    pub(crate) mode: i32,
    pub(crate) varno: u32,
    pub(crate) attno: i16,
    pub(crate) repl: *mut c_void,
    pub(crate) row: *const c_void,
    pub(crate) origs: *const u64,
    pub(crate) vals: *const u64,
    pub(crate) npairs: i32,
    pub(crate) ok: bool,
}

pub(crate) unsafe extern "C" fn var_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `ctx` is `&mut VarMutCtx`.
    let m = unsafe { &mut *ctx.cast::<VarMutCtx>() };
    if n.is_null() || !m.ok {
        return ptr::null_mut();
    }
    let res = (|| -> Result<*mut c_void, SiftError> {
        if m.mode == 4 {
            for i in 0..m.npairs {
                // SAFETY: `origs` and `vals` cover `npairs` entries per caller contract.
                let (o, v) = unsafe { (*m.origs.add(i as usize), *m.vals.add(i as usize)) };
                if ap_host::ast_op(0, n, u2p(o), ptr::null_mut(), 0, 0, 0, 0)?.u[0] != 0 {
                    return Ok(ap_host::ast_op(
                        20,
                        u2p(v),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                    )?
                    .p[0]);
                }
            }
        }
        if node_tags(n, false).1 == 6 {
            if m.mode == 0 {
                let nv = ap_host::ast_op(20, n, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                fd_set(nv, FD_VAR_VARNULLINGRELS, 0);
                return Ok(nv);
            }
            let [vno, att, lvl, ty, tm, co] = fd_batch(
                n,
                [
                    FD_VAR_VARNO,
                    FD_VAR_VARATTNO,
                    FD_VAR_VARLEVELSUP,
                    FD_VAR_VARTYPE,
                    FD_VAR_VARTYPMOD,
                    FD_VAR_VARCOLLID,
                ],
            );
            if vno as u32 == m.varno && lvl == 0 {
                if m.mode == 1 {
                    let mut ma = SiftApArgs::default();
                    ma.u[0] = 6;
                    ma.u[1] = ty;
                    ma.i[0] = tm as i64;
                    ma.u[2] = co;
                    return make_node_op(&mut ma);
                }
                if m.mode == 2 && (m.attno == 0 || att as i16 == m.attno) {
                    return Ok(ap_host::ast_op(
                        20,
                        m.repl,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                    )?
                    .p[0]);
                }
                if m.mode == 3 || (m.mode == 4 && !m.row.is_null()) {
                    let len = list_q(0, m.row, 0, ptr::null_mut(), 0) as i32;
                    let att_i = att as i16 as i32;
                    let k = if att_i > 0 && att_i <= len {
                        u2p(list_q(1, m.row, i64::from(att_i - 1), ptr::null_mut(), 0))
                    } else {
                        ptr::null_mut()
                    };
                    if k.is_null() || node_tags(k, false).1 != 7 {
                        m.ok = false;
                        return Ok(n);
                    }
                    let mut ta = SiftApArgs::default();
                    ta.p[0] = k;
                    ap_op(100, &mut ta)?;
                    if ta.u[0] != ty {
                        m.ok = false;
                        return Ok(n);
                    }
                    return Ok(ap_host::ast_op(
                        20,
                        k,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                    )?
                    .p[0]);
                }
            }
        }
        let mut a = SiftApArgs::default();
        a.u[0] = 3;
        a.p[0] = n;
        a.p[1] = var_mut_cb as *const () as *mut c_void;
        a.p[2] = ctx;
        ap_op(5, &mut a)?;
        Ok(a.p[0])
    })();
    match res {
        Ok(p) => p,
        Err(e) => {
            // SAFETY: `st` and `err` are valid C callback error slots.
            unsafe {
                if let Some(eb) = err.as_mut() {
                    e.write_to_buf(eb);
                }
                *st = e.status();
            }
            n
        }
    }
}

pub(crate) fn match_lax_jsonpath_filter(
    jp_datum: u64,
    vars_node: u64,
    out: &mut [u64; 4],
) -> Result<u64, SiftError> {
    let mut a = SiftApArgs::default();
    a.u[0] = 7;
    ap_op(109, &mut a)?;
    let jpi_sz = a.u[2] as usize;
    let mut vars = ptr::null_mut();
    if vars_node != 0 {
        a = SiftApArgs::default();
        a.u[0] = 15;
        a.p[0] = u2p(vars_node);
        ap_op(109, &mut a)?;
        if a.u[0] == 0 {
            return Ok(0);
        }
        vars = a.p[0];
    }
    a = SiftApArgs::default();
    a.u[0] = 8;
    a.u[1] = jp_datum;
    ap_op(109, &mut a)?;
    let jp = a.p[0];
    if (a.u[0] & 0x8000_0000) == 0 {
        return Ok(0);
    }
    let mut rt = vec![0u8; jpi_sz];
    let mut any = vec![0u8; jpi_sz];
    let mut flt = vec![0u8; jpi_sz];
    let mut cmp = vec![0u8; jpi_sz];
    let mut lhs = vec![0u8; jpi_sz];
    let mut rhs = vec![0u8; jpi_sz];
    let mut cur = vec![0u8; jpi_sz];
    // jspInit(&rt, jp)
    a = SiftApArgs::default();
    a.u[0] = 9;
    a.p[0] = jp;
    a.p[1] = rt.as_mut_ptr().cast();
    ap_op(109, &mut a)?;
    if a.i[0] != 1 {
        return Ok(0);
    }
    // jspGetNext(&rt, &any)
    a = SiftApArgs::default();
    a.u[0] = 10;
    a.p[0] = rt.as_mut_ptr().cast();
    a.p[1] = any.as_mut_ptr().cast();
    ap_op(109, &mut a)?;
    if a.u[0] == 0 {
        return Ok(0);
    }
    let mut ak = ptr::null_mut();
    let mut any_t = a.i[0];
    if any_t == 2 {
        a = SiftApArgs::default();
        a.u[0] = 13;
        a.p[0] = any.as_mut_ptr().cast();
        ap_op(109, &mut a)?;
        ak = mem_op(
            5,
            a.p[0],
            ptr::null_mut(),
            ptr::null_mut(),
            a.i[0] as u64,
            0,
            0,
        )?;
        cur.copy_from_slice(&any);
        a = SiftApArgs::default();
        a.u[0] = 10;
        a.p[0] = cur.as_mut_ptr().cast();
        a.p[1] = any.as_mut_ptr().cast();
        ap_op(109, &mut a)?;
        if a.u[0] == 0 {
            return Ok(0);
        }
        any_t = a.i[0];
    }
    if any_t != 3 {
        return Ok(0);
    }
    a = SiftApArgs::default();
    a.u[0] = 10;
    a.p[0] = any.as_mut_ptr().cast();
    a.p[1] = flt.as_mut_ptr().cast();
    ap_op(109, &mut a)?;
    if a.u[0] == 0 || a.i[0] != 4 {
        return Ok(0);
    }
    a = SiftApArgs::default();
    a.u[0] = 10;
    a.p[0] = flt.as_mut_ptr().cast();
    a.p[1] = cur.as_mut_ptr().cast();
    ap_op(109, &mut a)?;
    if a.u[0] != 0 {
        return Ok(0);
    }
    a = SiftApArgs::default();
    a.u[0] = 11;
    a.p[0] = flt.as_mut_ptr().cast();
    a.p[1] = cmp.as_mut_ptr().cast();
    ap_op(109, &mut a)?;
    a = SiftApArgs::default();
    a.u[0] = 17;
    a.p[0] = cmp.as_mut_ptr().cast();
    ap_op(109, &mut a)?;
    if a.u[0] as i64 != 3 {
        // BTEqualStrategyNumber == 3
        return Ok(0);
    }
    a = SiftApArgs::default();
    a.u[0] = 12;
    a.p[0] = cmp.as_mut_ptr().cast();
    a.p[1] = lhs.as_mut_ptr().cast();
    a.p[2] = rhs.as_mut_ptr().cast();
    ap_op(109, &mut a)?;
    let mut lit = crate::agg::plan::abi::unnest::CLit {
        kind: 0,
        s: ptr::null(),
        len: 0,
        num: ptr::null_mut(),
        b: false,
    };
    let try_side = |k_buf: &mut [u8],
                    l_buf: &mut [u8],
                    lit: &mut crate::agg::plan::abi::unnest::CLit|
     -> Result<*mut c_void, SiftError> {
        let mut ka = SiftApArgs::default();
        ka.u[0] = 14;
        ka.p[0] = k_buf.as_mut_ptr().cast();
        ap_op(109, &mut ka)?;
        if ka.p[0].is_null() {
            return Ok(ptr::null_mut());
        }
        let mut la = SiftApArgs::default();
        la.u[0] = 18;
        la.p[0] = l_buf.as_mut_ptr().cast();
        la.p[1] = vars;
        la.p[2] = (lit as *mut crate::agg::plan::abi::unnest::CLit).cast();
        ap_op(109, &mut la)?;
        Ok(if la.u[0] != 0 {
            ka.p[0]
        } else {
            ptr::null_mut()
        })
    };
    let mut fld = try_side(&mut lhs, &mut rhs, &mut lit)?;
    if fld.is_null() {
        fld = try_side(&mut rhs, &mut lhs, &mut lit)?;
    }
    if fld.is_null() || lit.kind != b's' as c_char {
        return Ok(0);
    }
    let val_dup = mem_op(
        5,
        lit.s.cast_mut().cast(),
        ptr::null_mut(),
        ptr::null_mut(),
        lit.len as u64,
        0,
        0,
    )?;
    out[1] = p2u(ak);
    out[2] = p2u(fld);
    out[3] = p2u(val_dup);
    Ok(1)
}
