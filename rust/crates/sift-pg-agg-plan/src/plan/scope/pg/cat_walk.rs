#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::abi::unnest;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::list_node;
use crate::plan::host::client::{list_length, node_tags};
use crate::plan::host::fields::*;
use crate::plan::host::pg;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::agg;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
    unsafe {
        if n.is_null() {
            return false;
        }
        let c = &mut *ctx.cast::<ReadsRelCtx>();
        let tag = node_tags(n.cast_const().cast(), false).1;
        let res = (|| -> Result<bool, SiftError> {
            if tag == 1 {
                return Ok(pg::walk_query(
                    n.cast(),
                    (reads_rel_cb as *mut u8).cast(),
                    ctx.cast(),
                    1 << 4,
                )? != 0);
            }
            if tag == 23 {
                let rk = fd_get(n.cast_const().cast(), FD_RANGETBLENTRY_RTEKIND);
                let rid = fd_get(n.cast_const().cast(), FD_RANGETBLENTRY_RELID);
                return Ok(rk == 0 && rid as u32 == c.rel);
            }
            Ok(pg::walk_expr(n.cast(), (reads_rel_cb as *mut u8).cast(), ctx.cast())? != 0)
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
    unsafe {
        if n.is_null() {
            return false;
        }
        let c = &mut *ctx.cast::<SublinkIdCtx>();
        if node_tags(n.cast_const().cast(), false).1 == 27 {
            let pid = fd_get(n.cast_const().cast(), FD_SUBPLAN_PLAN_ID);
            let slt = fd_get(n.cast_const().cast(), FD_SUBPLAN_SUBLINKTYPE);
            if pid as i32 == c.target_id {
                c.found_type = slt as i32;
                return true;
            }
        }
        match pg::walk_expr(n.cast(), (sublink_id_cb as *mut u8).cast(), ctx.cast()) {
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
    pub repl: *mut sift_abi::PgNode,
    pub row: *const sift_abi::PgList,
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
    unsafe {
        let m = &mut *ctx.cast::<VarMutCtx>();
        if n.is_null() || !m.ok {
            return ptr::null_mut();
        }
        let res = (|| -> Result<*mut sift_abi::PgNode, SiftError> {
            if m.mode == 4 {
                for i in 0..m.npairs {
                    let (o, v) = (
                        (*m.origs.add(i as usize)) as usize as *mut sift_abi::PgNode,
                        (*m.vals.add(i as usize)) as usize as *mut sift_abi::PgNode,
                    );
                    if pg::ast_equal(n.cast(), o)? != 0 {
                        return Ok(pg::ast_copy(v)?);
                    }
                }
            }
            if node_tags(n.cast_const().cast(), false).1 == 6 {
                if m.mode == 0 {
                    let nv = pg::ast_copy(n.cast())?;
                    fd_set_ptr(
                        nv,
                        FD_VAR_VARNULLINGRELS,
                        ptr::null_mut::<sift_abi::PgNode>(),
                    );
                    return Ok(nv);
                }
                let vno = fd_get(n.cast_const().cast(), FD_VAR_VARNO);
                let att = fd_get(n.cast_const().cast(), FD_VAR_VARATTNO);
                let lvl = fd_get(n.cast_const().cast(), FD_VAR_VARLEVELSUP);
                let ty = fd_get(n.cast_const().cast(), FD_VAR_VARTYPE);
                let tm = fd_get(n.cast_const().cast(), FD_VAR_VARTYPMOD);
                let co = fd_get(n.cast_const().cast(), FD_VAR_VARCOLLID);
                if vno as u32 == m.varno && lvl == 0 {
                    if m.mode == 1 {
                        return pg::null_const(ty, tm as i64, co);
                    }
                    if m.mode == 2 && (m.attno == 0 || att as i16 == m.attno) {
                        return Ok(pg::ast_copy(m.repl.cast())?);
                    }
                    if m.mode == 3 || (m.mode == 4 && !m.row.is_null()) {
                        let len = list_length(m.row.cast()) as i32;
                        let att_i = att as i16 as i32;
                        let k = if att_i > 0 && att_i <= len {
                            list_node(m.row.cast(), i64::from(att_i - 1))
                        } else {
                            ptr::null_mut()
                        };
                        if k.is_null() || node_tags(k.cast(), false).1 != 7 {
                            m.ok = false;
                            return Ok(n.cast());
                        }
                        let ta = pg::expression_info(k.cast())?;
                        if ta.ty != ty {
                            m.ok = false;
                            return Ok(n.cast());
                        }
                        return Ok(pg::ast_copy(k.cast())?);
                    }
                }
            }
            pg::mutate_expr(n.cast(), (var_mut_cb as *mut u8).cast(), ctx.cast())
        })();
        match res {
            Ok(p) => p.cast(),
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
        let a = pg::path_vars(u2p(vars_node))?;
        if a.ok == 0 {
            return Ok(0);
        }
        vars = a.vars;
    }
    let a = pg::json_path(jp_datum)?;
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
    let a = pg::path_init(jp, rt.as_mut_ptr().cast())?;
    if a != 1 {
        return Ok(0);
    }
    let step = pg::path_next(rt.as_mut_ptr().cast(), any.as_mut_ptr().cast())?;
    if step.found == 0 {
        return Ok(0);
    }
    let mut ak = ptr::null_mut();
    let mut any_t = step.kind;
    if any_t == 2 {
        let a = pg::path_string(any.as_mut_ptr().cast())?;
        ak = pg::duplicate_n(a.data, a.len as u64)?;
        cur.copy_from_slice(&any);
        let step = pg::path_next(cur.as_mut_ptr().cast(), any.as_mut_ptr().cast())?;
        if step.found == 0 {
            return Ok(0);
        }
        any_t = step.kind;
    }
    if any_t != 3 {
        return Ok(0);
    }
    let step = pg::path_next(any.as_mut_ptr().cast(), flt.as_mut_ptr().cast())?;
    if step.found == 0 || step.kind != 4 {
        return Ok(0);
    }
    let step = pg::path_next(flt.as_mut_ptr().cast(), cur.as_mut_ptr().cast())?;
    if step.found != 0 {
        return Ok(0);
    }
    pg::path_arg(flt.as_mut_ptr().cast(), cmp.as_mut_ptr().cast())?;
    let a = pg::path_compare(cmp.as_mut_ptr().cast())?;
    if a as i32 != agg::SCMP_EQ {
        return Ok(0);
    }
    let _args = pg::path_args(
        cmp.as_mut_ptr().cast(),
        lhs.as_mut_ptr().cast(),
        rhs.as_mut_ptr().cast(),
    )?;
    let mut lit = unnest::CLit {
        kind: 0,
        s: ptr::null(),
        len: 0,
        num: ptr::null_mut(),
        b: false,
    };
    let try_side = |k_buf: &mut [u64],
                    l_buf: &mut [u64],
                    lit: &mut unnest::CLit|
     -> Result<*mut sift_abi::PgNode, SiftError> {
        let ka = pg::path_key(k_buf.as_mut_ptr().cast())?;
        if ka.is_null() {
            return Ok(ptr::null_mut());
        }
        let la = pg::path_literal(l_buf.as_mut_ptr().cast(), vars, ptr::from_mut(lit).cast())?;
        Ok(if la != 0 { ka } else { ptr::null_mut() })
    };
    let mut fld = try_side(&mut lhs, &mut rhs, &mut lit)?;
    if fld.is_null() {
        fld = try_side(&mut rhs, &mut lhs, &mut lit)?;
    }
    if fld.is_null() || lit.kind != b's' as c_char {
        return Ok(0);
    }
    let val_dup = pg::duplicate_n(lit.s.cast_mut().cast(), lit.len as u64)?;
    out[1] = (ak) as usize as u64;
    out[2] = (fld) as usize as u64;
    out[3] = (val_dup) as usize as u64;
    Ok(1)
}
