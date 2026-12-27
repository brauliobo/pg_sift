//! `cat` backend for `agg::plan::scope::pg`, including the Rust-migrated
//! AST walkers (`reads_rel`, `sublink_id`, `scope_var_mutator`), `sift_int_key`
//! array loop, and `JsonPath` lax filter matcher.

#![cfg(feature = "host-pg")]

use crate::plan::host::inlines::read_fields;
use crate::plan::host::pg_leaf;
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{fd_batch, fd_set, list_length, list_ptr, node_tags};
use crate::plan::host::fields::*;

#[derive(Debug)]
pub struct ReadsRelCtx {
    pub rel: u32,
}

pub unsafe extern "C" fn reads_rel_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n.is_null() {
            return false;
        }
        let c = &mut *ctx.cast::<ReadsRelCtx>();
        let tag = node_tags(n, false).1;
        let res = (|| -> Result<bool, SiftError> {
            if tag == 1 {
                return Ok(pg_leaf::walk_query(n, reads_rel_cb as *mut c_void, ctx, 1 << 4)? != 0);
            }
            if tag == 23 {
                let [rk, rid] = fd_batch(n, [FD_RANGETBLENTRY_RTEKIND, FD_RANGETBLENTRY_RELID]);
                return Ok(rk == 0 && rid as u32 == c.rel);
            }
            Ok(pg_leaf::walk_expr(n, reads_rel_cb as *mut c_void, ctx)? != 0)
        })();
        res.unwrap_or_else(|e| {
            if let Some(eb) = err.as_mut() {
                e.write_to_buf(eb);
            }
            *st = e.status();

            true
        })
    }
}

#[derive(Debug)]
pub struct SublinkIdCtx {
    pub target_id: i32,
    pub found_type: i32,
}

pub unsafe extern "C" fn sublink_id_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if n.is_null() {
            return false;
        }
        let c = &mut *ctx.cast::<SublinkIdCtx>();
        if node_tags(n, false).1 == 27 {
            let [pid, slt] = fd_batch(n, [FD_SUBPLAN_PLAN_ID, FD_SUBPLAN_SUBLINKTYPE]);
            if pid as i32 == c.target_id {
                c.found_type = slt as i32;
                return true;
            }
        }
        match pg_leaf::walk_expr(n, sublink_id_cb as *mut c_void, ctx) {
            Ok(hit) => hit != 0,
            Err(e) => {
                if let Some(eb) = err.as_mut() {
                    e.write_to_buf(eb);
                }
                *st = e.status();

                true
            }
        }
    }
}

#[derive(Debug)]
pub struct VarMutCtx {
    pub mode: i32,
    pub varno: u32,
    pub attno: i16,
    pub repl: *mut c_void,
    pub row: *const c_void,
    pub origs: *const u64,
    pub vals: *const u64,
    pub npairs: i32,
    pub ok: bool,
}

pub unsafe extern "C" fn var_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let m = &mut *ctx.cast::<VarMutCtx>();
        if n.is_null() || !m.ok {
            return ptr::null_mut();
        }
        let res = (|| -> Result<*mut c_void, SiftError> {
            if m.mode == 4 {
                for i in 0..m.npairs {
                    let (o, v) = (*m.origs.add(i as usize), *m.vals.add(i as usize));
                    if pg_leaf::ast_equal(n, u2p(o))? != 0 {
                        return Ok(pg_leaf::ast_copy(u2p(v))?);
                    }
                }
            }
            if node_tags(n, false).1 == 6 {
                if m.mode == 0 {
                    let nv = pg_leaf::ast_copy(n)?;
                    fd_set(nv, FD_VAR_VARNULLINGRELS, 0);
                    return Ok(nv);
                }
                read_fields!(
                    n,
                    vno = FD_VAR_VARNO,
                    att = FD_VAR_VARATTNO,
                    lvl = FD_VAR_VARLEVELSUP,
                    ty = FD_VAR_VARTYPE,
                    tm = FD_VAR_VARTYPMOD,
                    co = FD_VAR_VARCOLLID
                );
                if vno as u32 == m.varno && lvl == 0 {
                    if m.mode == 1 {
                        return pg_leaf::null_const(ty, tm as i64, co);
                    }
                    if m.mode == 2 && (m.attno == 0 || att as i16 == m.attno) {
                        return Ok(pg_leaf::ast_copy(m.repl)?);
                    }
                    if m.mode == 3 || (m.mode == 4 && !m.row.is_null()) {
                        let len = list_length(m.row.cast()) as i32;
                        let att_i = att as i16 as i32;
                        let k = if att_i > 0 && att_i <= len {
                            u2p(list_ptr(m.row.cast(), i64::from(att_i - 1)))
                        } else {
                            ptr::null_mut()
                        };
                        if k.is_null() || node_tags(k, false).1 != 7 {
                            m.ok = false;
                            return Ok(n);
                        }
                        let ta = pg_leaf::expression_info(k)?;
                        if ta.ty != ty {
                            m.ok = false;
                            return Ok(n);
                        }
                        return Ok(pg_leaf::ast_copy(k)?);
                    }
                }
            }
            pg_leaf::mutate_expr(n, var_mut_cb as *mut c_void, ctx)
        })();
        match res {
            Ok(p) => p,
            Err(e) => {
                if let Some(eb) = err.as_mut() {
                    e.write_to_buf(eb);
                }
                *st = e.status();

                n
            }
        }
    }
}

pub fn match_lax_jsonpath_filter(
    jp_datum: u64,
    vars_node: u64,
    out: &mut [u64; 4],
) -> Result<u64, SiftError> {
    let mut vars = ptr::null_mut();
    if vars_node != 0 {
        let a = pg_leaf::path_vars(u2p(vars_node))?;
        if a.ok == 0 {
            return Ok(0);
        }
        vars = a.vars;
    }

    let a = pg_leaf::json_path(jp_datum)?;
    let jp = a.path;
    if (a.header & 0x8000_0000) == 0 {
        return Ok(0);
    }
    let mut rt = [0u64; 8];
    let mut any = [0u64; 8];
    let mut flt = [0u64; 8];
    let mut cmp = [0u64; 8];
    let mut lhs = [0u64; 8];
    let mut rhs = [0u64; 8];
    let mut cur = [0u64; 8];
    // jspInit(&rt, jp)

    let a = pg_leaf::path_init(jp, rt.as_mut_ptr().cast())?;
    if a != 1 {
        return Ok(0);
    }
    // jspGetNext(&rt, &any)
    let step = pg_leaf::path_next(rt.as_mut_ptr().cast(), any.as_mut_ptr().cast())?;
    if step.found == 0 {
        return Ok(0);
    }
    let mut ak = ptr::null_mut();
    let mut any_t = step.kind;
    if any_t == 2 {
        let a = pg_leaf::path_string(any.as_mut_ptr().cast())?;
        ak = pg_leaf::duplicate_n(a.data, a.len as u64)?;
        cur.copy_from_slice(&any);
        let step = pg_leaf::path_next(cur.as_mut_ptr().cast(), any.as_mut_ptr().cast())?;
        if step.found == 0 {
            return Ok(0);
        }
        any_t = step.kind;
    }
    if any_t != 3 {
        return Ok(0);
    }
    let step = pg_leaf::path_next(any.as_mut_ptr().cast(), flt.as_mut_ptr().cast())?;
    if step.found == 0 || step.kind != 4 {
        return Ok(0);
    }
    let step = pg_leaf::path_next(flt.as_mut_ptr().cast(), cur.as_mut_ptr().cast())?;
    if step.found != 0 {
        return Ok(0);
    }
    pg_leaf::path_arg(flt.as_mut_ptr().cast(), cmp.as_mut_ptr().cast())?;

    let a = pg_leaf::path_compare(cmp.as_mut_ptr().cast())?;
    if a as i32 != sift_abi::agg::SCMP_EQ {
        return Ok(0);
    }

    let _args = pg_leaf::path_args(
        cmp.as_mut_ptr().cast(),
        lhs.as_mut_ptr().cast(),
        rhs.as_mut_ptr().cast(),
    )?;
    let mut lit = crate::plan::abi::unnest::CLit {
        kind: 0,
        s: ptr::null(),
        len: 0,
        num: ptr::null_mut(),
        b: false,
    };
    let try_side = |k_buf: &mut [u64],
                    l_buf: &mut [u64],
                    lit: &mut crate::plan::abi::unnest::CLit|
     -> Result<*mut c_void, SiftError> {
        let ka = pg_leaf::path_key(k_buf.as_mut_ptr().cast())?;
        if ka.is_null() {
            return Ok(ptr::null_mut());
        }
        let la = pg_leaf::path_literal(
            l_buf.as_mut_ptr().cast(),
            vars,
            core::ptr::from_mut(lit).cast(),
        )?;
        Ok(if la != 0 { ka } else { ptr::null_mut() })
    };
    let mut fld = try_side(&mut lhs, &mut rhs, &mut lit)?;
    if fld.is_null() {
        fld = try_side(&mut rhs, &mut lhs, &mut lit)?;
    }
    if fld.is_null() || lit.kind != b's' as c_char {
        return Ok(0);
    }
    let val_dup = pg_leaf::duplicate_n(lit.s.cast_mut().cast(), lit.len as u64)?;
    out[1] = p2u(ak);
    out[2] = p2u(fld);
    out[3] = p2u(val_dup);
    Ok(1)
}
