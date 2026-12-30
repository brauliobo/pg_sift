#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::abi::unnest;
use crate::plan::host::client::{fd_get, fd_set_ptr, list_node};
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
pub(super) fn reads_rel(n: *mut sift_abi::PgNode, c: &mut ReadsRelCtx) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }

    let tag = node_tags(n, false).1;

    if tag == 1 {
        return Ok(pg::walk_query(
            n,
            (reads_rel_cb as *mut u8).cast(),
            core::ptr::from_mut(c).cast(),
            1 << 4,
        )? != 0);
    }
    if tag == 23 {
        let rk = fd_get(n, FD_RANGETBLENTRY_RTEKIND);
        let rid = fd_get(n, FD_RANGETBLENTRY_RELID);
        return Ok(rk == 0 && rid as u32 == c.rel);
    }
    Ok(pg::walk_expr(
        n,
        (reads_rel_cb as *mut u8).cast(),
        core::ptr::from_mut(c).cast(),
    )? != 0)
}
pub unsafe extern "C" fn reads_rel_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        crate::plan::unnest::host::cb_finish(reads_rel(n.cast(), &mut *ctx.cast()), true, st, err)
    }
}
#[derive(Debug)]
pub struct SublinkIdCtx {
    pub target_id: i32,
    pub found_type: i32,
}
pub(super) fn sublink_id(
    n: *mut sift_abi::PgNode,
    c: &mut SublinkIdCtx,
) -> Result<bool, SiftError> {
    if n.is_null() {
        return Ok(false);
    }

    if unsafe { sift_pg_base::pg::ast::node_tag(n.cast()) } == sift_pg_sys::pg_layout().t_subplan {
        let pid = fd_get(n, FD_SUBPLAN_PLAN_ID);
        let slt = fd_get(n, FD_SUBPLAN_SUBLINKTYPE);
        if pid as i32 == c.target_id {
            c.found_type = slt as i32;
            return Ok(true);
        }
    }
    Ok(pg::walk_expr(
        n,
        (sublink_id_cb as *mut u8).cast(),
        core::ptr::from_mut(c).cast(),
    )? != 0)
}
pub unsafe extern "C" fn sublink_id_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        crate::plan::unnest::host::cb_finish(sublink_id(n.cast(), &mut *ctx.cast()), true, st, err)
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
pub(super) fn var_mut(
    n: *mut sift_abi::PgNode,
    m: &mut VarMutCtx,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    if n.is_null() || !m.ok {
        return Ok(ptr::null_mut());
    }

    if m.mode == 4 {
        let len = m.npairs as usize;
        let (origs, vals) = unsafe {
            (
                crate::guard::opt_slice(m.origs, len),
                crate::guard::opt_slice(m.vals, len),
            )
        };
        for (&orig, &val) in origs.iter().zip(vals) {
            let (o, v) = (crate::pg::node_ptr(orig), crate::pg::node_ptr(val));
            if pg::ast_equal(n, o)? != 0 {
                return Ok(pg::ast_copy(v)?);
            }
        }
    }
    if let Some(var) = unsafe { sift_pg_base::pg::ast::var_info(n.cast()) } {
        if m.mode == 0 {
            let nv = pg::ast_copy(n)?;
            fd_set_ptr(
                nv,
                FD_VAR_VARNULLINGRELS,
                ptr::null_mut::<sift_abi::PgNode>(),
            );
            return Ok(nv);
        }
        let (vno, att, lvl) = (var.varno, var.varattno, var.varlevelsup);
        let (ty, tm, co) = (
            u64::from(var.vartype),
            var.vartypmod,
            u64::from(var.varcollid),
        );
        if vno as u32 == m.varno && lvl == 0 {
            if m.mode == 1 {
                return pg::null_const(ty, tm as i64, co);
            }
            if m.mode == 2 && (m.attno == 0 || att == m.attno) {
                return Ok(pg::ast_copy(m.repl.cast())?);
            }
            if m.mode == 3 || (m.mode == 4 && !m.row.is_null()) {
                let len = list_length(m.row.cast()) as i32;
                let att_i = i32::from(att);
                let k = if att_i > 0 && att_i <= len {
                    list_node(m.row.cast(), i64::from(att_i - 1))
                } else {
                    ptr::null_mut()
                };
                if k.is_null() || node_tags(k.cast(), false).1 != 7 {
                    m.ok = false;
                    return Ok(n);
                }
                let ta = pg::expression_info(k.cast())?;
                if ta.ty != ty {
                    m.ok = false;
                    return Ok(n);
                }
                return Ok(pg::ast_copy(k.cast())?);
            }
        }
    }
    pg::mutate_expr(
        n,
        (var_mut_cb as *mut u8).cast(),
        core::ptr::from_mut(m).cast(),
    )
}
pub unsafe extern "C" fn var_mut_cb(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        crate::plan::unnest::host::cb_finish(
            var_mut(n.cast(), &mut *ctx.cast()).map(|p| p.cast()),
            n,
            st,
            err,
        )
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
    let val_dup = pg::duplicate_n(lit.s.cast(), lit.len as u64)?;
    out[1] = (ak) as usize as u64;
    out[2] = (fld) as usize as u64;
    out[3] = (val_dup) as usize as u64;
    Ok(1)
}
