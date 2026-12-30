use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::pg_leaves::{
    c_try, fn_ptr, invariant_check, list_iter_ptr, list_len, mcxt_alloc0, mcxt_create_small,
    mcxt_cur, node_fields,
};
use crate::abi::pg_sys::{exprType, get_typlenbyval, getBaseType, pull_var_clause};
use crate::abi::spec::{CSiftAggExt, CSiftAggPipe, CSiftAggPipeBatch, SIFT_AGG_RESID_COLS};
use crate::abi::vec::CSiftBatchSel;
use crate::filter::eval::CSiftClause;
use crate::group::abi::CSiftAggGroup;
use crate::pipe::callbacks::sift_cb_raise_ed;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::f2::two::CSiftAggPgIn;
use crate::shared::plan::consts::SIFT_AGG_PGX_RELID;
use crate::shared::plan::node_exec::CSiftAggExec;
use crate::shared::sys::crt_expr_eval::CSiftAggPgExpr;
use crate::vexpr::expr_str::{CSiftVxOut, sift_vx_out_init};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM};
use sift_pg_base::sys::pg_layout;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggKeyExpr {
    x: *mut CSiftAggPgExpr,
    nin: c_int,
    col: [c_int; SIFT_AGG_MAX_COLS],
    out: CSiftVxOut,
}
pub(super) unsafe fn key_expr_new(
    context: *mut u8,
    state: *mut u8,
    ext: *const CSiftAggExt,
    expr: *mut u8,
) -> Result<*mut u8, SiftError> {
    unsafe {
        let (x, cx) = (&*ext, context.cast());
        let ke = mcxt_alloc0(cx, size_of::<CSiftAggKeyExpr>())?.cast::<CSiftAggKeyExpr>();
        let mut vars = ptr::null_mut();
        let ok = c_try(|| {
            crate::host::sift_agg_pgexpr_vars(
                expr.cast_const().cast(),
                SIFT_AGG_PGX_RELID,
                0,
                &raw mut vars,
            )
        })?;
        invariant_check(
            ok,
            "a key of the join is an expression of at most 8 columns",
        )?;
        let nin = list_len(vars);
        (*ke).nin = nin;
        let mut pin = [CSiftAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
        for (j, v) in list_iter_ptr::<u8>(vars.cast())
            .take(nin as usize)
            .enumerate()
        {
            let attno = node_fields(0, v)?[1] as i64;
            invariant_check(
                attno >= 1 && (attno as usize) <= x.rcol.len(),
                "join key attribute number out of bounds",
            )?;
            let col_idx = (attno - 1) as usize;
            let c = &x.rcol[col_idx];
            (*ke).col[j] = col_idx as i32;
            pin[j] = CSiftAggPgIn {
                typid: c.typid,
                scale: c.scale,
            };
        }
        let ren = c_try(|| {
            crate::host::sift_agg_pgexpr_renumber(
                expr.cast_const().cast(),
                SIFT_AGG_PGX_RELID,
                0,
                vars,
            )
        })?;
        (*ke).x = c_try(|| {
            crate::host::sift_agg_pgexpr_open(
                context.cast(),
                state.cast(),
                ren,
                nin,
                pin.as_ptr().cast(),
            )
        })?
        .cast();
        (*(*ke).x).restype = c_try(|| getBaseType(exprType(expr.cast())))?;
        c_try(|| sift_vx_out_init(&raw mut (*ke).out, cx))?;
        Ok(ke.cast())
    }
}
pub(super) unsafe fn key_expr_reset(key: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let ke = &*key.cast::<CSiftAggKeyExpr>();
        c_try(|| crate::host::sift_agg_pgexpr_reset_cache(ke.x.cast()))
    }
}
pub(super) unsafe fn key_expr_derive(
    pipe: *mut CSiftAggPipe,
    key: *mut u8,
    batch: *mut CSiftAggPipeBatch,
    selection: *mut CSiftBatchSel,
) -> Result<*mut CSiftVec, SiftError> {
    unsafe {
        let p = &*pipe;
        let ke = &mut *key.cast::<CSiftAggKeyExpr>();
        let b = &*batch;
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for j in 0..(ke.nin as usize) {
            inp[j] = b.vec.add(p.rslot[ke.col[j] as usize] as usize);
        }
        c_try(|| {
            crate::host::sift_agg_pgexpr_derive(
                ke.x.cast(),
                inp.as_ptr().cast(),
                selection.cast(),
                (&raw mut ke.out).cast(),
            );
        })?;
        Ok(&raw mut ke.out.vec)
    }
}
pub(super) unsafe fn key_expr_restype(key: *mut u8) -> u32 {
    unsafe {
        let ke = &*key.cast::<CSiftAggKeyExpr>();
        (*ke.x).restype
    }
}
pub(super) fn type_layout(typid: u32) -> Result<(i16, bool), SiftError> {
    unsafe {
        let (mut tl, mut tbv) = (0i16, false);
        c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut tbv))?;
        Ok((tl, tbv))
    }
}
pub(super) unsafe fn resid_new(
    context: *mut u8,
    ext: *const CSiftAggExt,
) -> Result<*mut u8, SiftError> {
    unsafe {
        Ok(c_try(|| {
            crate::host::sift_agg_resid_new(context.cast(), ext.cast_mut()).cast()
        })?)
    }
}
pub(super) unsafe fn resid_cond_dim(
    ext: *const CSiftAggExt,
    expr: *mut u8,
) -> Result<i32, SiftError> {
    unsafe {
        let x = &*ext;
        let vars = c_try(|| pull_var_clause(expr.cast(), pg_layout().pvc_recurse_placeholders))?;
        let mut n = 0i32;
        for v in list_iter_ptr::<u8>(vars.cast()) {
            let attno = node_fields(0, v)?[1] as i64;
            invariant_check(
                attno >= 1 && (attno as usize) <= x.rcol.len(),
                "residual condition attribute number out of bounds",
            )?;
            let c = &x.rcol[(attno - 1) as usize];
            let d = if c.src == SAGG_SRC_ELEM {
                x.ndims
            } else if c.src == SAGG_SRC_DIM {
                c.dim + 1
            } else {
                0
            };
            if d > n {
                n = d;
            }
        }
        Ok(n)
    }
}
pub(super) unsafe fn joined_key(exec: *mut CSiftAggExec, index: usize) -> Option<*mut u8> {
    unsafe {
        let keys = exec.as_ref()?.joined;
        if keys.is_null() {
            return None;
        }
        let key = *keys.add(index);
        (!key.is_null()).then_some(key.cast())
    }
}
pub(super) unsafe fn clause_bind_all(
    pipe: *mut CSiftAggPipe,
) -> Result<*mut CSiftClause, SiftError> {
    unsafe {
        let p = &mut *pipe;
        let sp = &*p.spec;
        if p.group.is_null() && p.fclause.is_null() && sp.nfilters > 0 {
            p.fclause = crate::group::filter_derive::bind_filters(
                p.cx,
                p.spec,
                "the FILTER clause of the aggregate pipe is not compiled",
            )?
            .cast();
        }
        Ok(if !p.group.is_null() {
            (*p.group.cast::<CSiftAggGroup>()).clause.cast()
        } else {
            p.fclause.cast()
        })
    }
}
pub(super) unsafe fn gate_raise(pipe: *mut CSiftAggPipe, column: i32) -> Result<(), SiftError> {
    unsafe {
        let p = &*pipe;
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        c_try(|| {
            let f: unsafe extern "C" fn(*const c_void, c_int) = fn_ptr(g.raise.cast());
            f(g.raise_arg, column);
        })
    }
}
pub(super) unsafe fn gate_raise_expression(
    pipe: *mut CSiftAggPipe,
    arg: *mut u8,
) -> Result<(), SiftError> {
    unsafe {
        let p = &*pipe;
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        c_try(|| {
            let f: unsafe extern "C" fn(*const c_void, *mut c_void, *mut c_void) =
                fn_ptr(g.raise_jexpr.cast());
            f(g.raise_arg, pipe.cast(), arg.cast());
        })
    }
}
pub(super) unsafe fn gate_raise_late_row(pipe: *mut CSiftAggPipe) -> Result<(), SiftError> {
    unsafe {
        let p = &*pipe;
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        c_try(|| sift_cb_raise_ed(g.late_row.cast(), false))
    }
}
pub(super) unsafe fn gate_raise_exists(pipe: *mut CSiftAggPipe) -> Result<(), SiftError> {
    unsafe {
        let p = &*pipe;
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        c_try(|| sift_cb_raise_ed(g.exists_err.cast(), false))
    }
}

pub(super) unsafe fn derive_row_begin(key: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let ke = &mut *key.cast::<CSiftAggKeyExpr>();
        c_try(|| {
            crate::host::sift_agg_pgexpr_derive_begin(ke.x.cast(), (&raw mut ke.out).cast());
        })
    }
}
pub(super) unsafe fn derive_row_step(
    pipe: *mut CSiftAggPipe,
    key: *mut u8,
    batch: *mut CSiftAggPipeBatch,
    valid: *mut bool,
    row: u16,
) -> Result<(), SiftError> {
    unsafe {
        let p = &*pipe;
        let ke = &mut *key.cast::<CSiftAggKeyExpr>();
        let b = &*batch;
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for i in 0..(ke.nin as usize) {
            inp[i] = b.vec.add(p.rslot[ke.col[i] as usize] as usize);
        }
        let (r, av) = (row, valid);
        c_try(|| {
            crate::host::sift_agg_pgexpr_derive_row(
                ke.x.cast(),
                inp.as_ptr().cast(),
                r,
                (&raw mut ke.out).cast(),
                av,
            );
        })
    }
}
pub(super) unsafe fn derive_row_end(
    key: *mut u8,
    selection: *mut CSiftBatchSel,
    valid_flag: bool,
) -> Result<*mut CSiftVec, SiftError> {
    unsafe {
        let ke = &mut *key.cast::<CSiftAggKeyExpr>();
        let (bs, av) = (selection.cast(), valid_flag);
        c_try(|| {
            crate::host::sift_agg_pgexpr_derive_end(ke.x.cast(), bs, av, (&raw mut ke.out).cast());
        })?;
        Ok(&raw mut ke.out.vec)
    }
}
pub(super) unsafe fn reach_sink_group(
    pipe: *mut CSiftAggPipe,
    batch: *mut CSiftAggPipeBatch,
) -> Result<(), SiftError> {
    unsafe {
        let (p, b) = (&*pipe, &*batch);
        c_try(|| {
            if let Some(g) = p.gate.as_ref().filter(|g| !g.reach.is_null()) {
                let f: unsafe extern "C" fn(
                    *mut u8,
                    *mut CSiftBatchSel,
                    *const *mut CSiftVec,
                    *const *mut CSiftVec,
                ) = fn_ptr(g.reach.cast());
                f(g.reach_arg.cast(), b.bs, p.keyvec, p.argvec);
            } else if !p.sink.is_null() {
                let f: unsafe extern "C" fn(
                    *mut u8,
                    *mut CSiftBatchSel,
                    *const *mut CSiftVec,
                    *const *mut CSiftVec,
                ) = fn_ptr(p.sink.cast());
                f(p.sink_arg.cast(), b.bs, p.keyvec, p.argvec);
            } else {
                if !p.rows.is_null() {
                    let addrs = (*b.vec.add((p.nfact - 1) as usize)).data.cast::<u64>();
                    crate::abi::entry::sift_agg_rows_update(p.rows.cast(), b.bs, p.keyvec, addrs);
                }
                if !p.group.is_null() {
                    crate::host::sift_agg_group_update(
                        p.group.cast(),
                        b.bs,
                        p.keyvec.cast(),
                        p.argvec.cast(),
                    );
                }
            }
        })
    }
}
pub(super) fn tmp_mcxt_new() -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    Ok(mcxt_create_small(mcxt_cur(), c"sift late jexpr")?)
}
pub(super) unsafe fn resid_filter(
    pipe: *mut CSiftAggPipe,
    batch: *mut CSiftAggPipeBatch,
    target: *mut CSiftBatchSel,
    start: i32,
    end: i32,
    head: bool,
) -> Result<(), SiftError> {
    unsafe {
        let (p, b) = (&*pipe, &*batch);
        let nrcol = (*(*p.spec).ext).nrcol as usize;
        let mut rv = [ptr::null::<CSiftVec>(); SIFT_AGG_RESID_COLS];
        for i in 0..nrcol {
            rv[i] = b.vec.add(p.rslot[i] as usize);
        }
        let (b0, i0, i1, p2) = (head, start, end, target);
        c_try(|| {
            if b0 {
                crate::host::sift_agg_resid_filter_head(p.resid, i0, i1, rv.as_ptr(), p2);
            } else {
                crate::host::sift_agg_resid_filter(p.resid.cast(), i0, rv.as_ptr(), p2);
            }
        })
    }
}
pub(super) fn resid_free(p: &mut CSiftAggPipe) -> Result<(), SiftError> {
    {
        crate::host::sift_agg_resid_free(p.resid.cast());
        p.resid = ptr::null_mut();
        Ok(())
    }
}
