#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::abi::unnest;
use crate::plan::host::pg;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::agg;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::{exprs, planner};
use sift_pg_sys::pg::{Node, Var};
type Expr<'p> = PgRef<'p, Node>;

#[derive(Debug)]
pub enum Rewrite<'a, 'p> {
    StripNullingRels,
    NullRelation(u32),
    Column { relation: u32, attribute: i16, value: Expr<'p> },
    Pairs(&'a [(Expr<'p>, Expr<'p>)]),
}

impl<'p> Rewrite<'_, 'p> {
    pub fn apply(&self, expr: Expr<'p>) -> Result<Expr<'p>, SiftError> {
        if let Self::Pairs(pairs) = self {
            for &(from, to) in *pairs {
                if exprs::equal(Some(expr), Some(from))? {
                    return exprs::copy(to);
                }
            }
        }
        if let Some(var) = expr.cast::<Var>() {
            match *self {
                Self::StripNullingRels => {
                    let copy = exprs::copy(expr)?;
                    unsafe { (*copy.as_ptr().cast::<Var>()).varnullingrels = ptr::null_mut() };
                    return Ok(copy);
                }
                Self::NullRelation(rel) if var.varlevelsup() == 0 && var.varno() as u32 == rel => {
                    let null = pg::null_const(var.vartype().into(), var.vartypmod().into(), var.varcollid().into())?;
                    return unsafe { planner::live(null) };
                }
                Self::Column { relation, attribute, value }
                    if var.varlevelsup() == 0
                        && var.varno() as u32 == relation
                        && (attribute == 0 || attribute == var.varattno()) =>
                {
                    return exprs::copy(value);
                }
                _ => {}
            }
        }
        let context = ptr::from_ref(self).cast_mut().cast();
        let node = pg::mutate_expr(expr.as_ptr().cast(), (rewrite_child as *mut u8).cast(), context)?;
        unsafe { planner::live(node) }
    }
}

unsafe extern "C" fn rewrite_child(
    n: *mut c_void,
    ctx: *mut c_void,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        crate::plan::unnest::host::cb_finish(
            || {
                let rewrite = &*ctx.cast::<Rewrite<'_, '_>>();
                let node = PgRef::from_raw(n.cast()).map(|node| rewrite.apply(node)).transpose()?;
                Ok(node.as_ptr().cast())
            },
            n,
            st,
            err,
        )
    }
}
pub fn match_lax_jsonpath_filter(jp_datum: u64, vars_node: u64, out: &mut [u64; 4]) -> Result<u64, SiftError> {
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
    let _args = pg::path_args(cmp.as_mut_ptr().cast(), lhs.as_mut_ptr().cast(), rhs.as_mut_ptr().cast())?;
    let mut lit = unnest::CLit { kind: 0, s: ptr::null(), len: 0, num: ptr::null_mut(), b: false };
    let try_side =
        |k_buf: &mut [u64], l_buf: &mut [u64], lit: &mut unnest::CLit| -> Result<*mut sift_abi::PgNode, SiftError> {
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
