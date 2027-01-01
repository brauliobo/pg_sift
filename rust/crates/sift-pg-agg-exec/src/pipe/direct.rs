use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::pg_leaves::{c_try, fn_ptr, invariant_check, list_iter_ptr, list_len, mcxt_alloc0, node_fields};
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
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::planner::live;
use sift_pg_base::sys::pg_layout;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggKeyExpr {
    x: *mut CSiftAggPgExpr,
    nin: c_int,
    col: [c_int; SIFT_AGG_MAX_COLS],
    out: CSiftVxOut,
}
impl CSiftAggKeyExpr {
    pub(super) fn new(
        cx: McxtRef<'_>,
        state: Option<PgRef<'_, c_void>>,
        ext: &CSiftAggExt,
        expr: PgRef<'_, c_void>,
    ) -> Result<*mut Self, SiftError> {
        unsafe {
            let ke = mcxt_alloc0(cx, size_of::<Self>())?.cast::<Self>();
            let mut vars = ptr::null_mut();
            let ok = c_try(|| {
                crate::host::sift_agg_pgexpr_vars(
                    expr.as_ptr().cast_const().cast(),
                    SIFT_AGG_PGX_RELID,
                    0,
                    &raw mut vars,
                )
            })?;
            invariant_check(ok, "a key of the join is an expression of at most 8 columns")?;
            let nin = list_len(vars.cast::<sift_abi::PgList>().as_ref());
            (*ke).nin = nin;
            let mut pin = [CSiftAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
            for (j, v) in list_iter_ptr::<u8>(vars.cast()).take(nin as usize).enumerate() {
                let attno = node_fields::var(live(v)?)[1] as i64;
                invariant_check(
                    attno >= 1 && (attno as usize) <= ext.rcol.len(),
                    "join key attribute number out of bounds",
                )?;
                let col_idx = (attno - 1) as usize;
                let c = &ext.rcol[col_idx];
                (*ke).col[j] = col_idx as i32;
                pin[j] = CSiftAggPgIn { typid: c.typid, scale: c.scale };
            }
            let ren = c_try(|| {
                crate::host::sift_agg_pgexpr_renumber(expr.as_ptr().cast_const().cast(), SIFT_AGG_PGX_RELID, 0, vars)
            })?;
            let state_p = state.map_or(ptr::null_mut(), PgRef::as_ptr);
            (*ke).x = c_try(|| {
                crate::host::sift_agg_pgexpr_open(cx.as_ptr().cast(), state_p.cast(), ren, nin, pin.as_ptr().cast())
            })?
            .cast();
            (*(*ke).x).restype = c_try(|| getBaseType(exprType(expr.as_ptr().cast())))?;
            c_try(|| sift_vx_out_init(&raw mut (*ke).out, cx.as_ptr()))?;
            Ok(ke)
        }
    }
    pub(super) fn reset(&self) -> Result<(), SiftError> {
        unsafe { c_try(|| crate::host::sift_agg_pgexpr_reset_cache(self.x.cast())) }
    }
    pub(super) fn derive(
        &mut self,
        rslot: &[c_int],
        vecs: &[CSiftVec],
        selection: &mut CSiftBatchSel,
    ) -> Result<&mut CSiftVec, SiftError> {
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for (dst, &c) in inp.iter_mut().zip(self.col.iter().take(self.nin as usize)) {
            *dst = &raw const vecs[rslot[c as usize] as usize];
        }
        unsafe {
            c_try(|| {
                crate::host::sift_agg_pgexpr_derive(
                    self.x.cast(),
                    inp.as_ptr().cast(),
                    ptr::from_mut(selection).cast(),
                    (&raw mut self.out).cast(),
                );
            })?;
        }
        Ok(&mut self.out.vec)
    }
    pub(super) fn restype(&self) -> u32 {
        unsafe { (*self.x).restype }
    }
    pub(super) fn derive_row_begin(&mut self) -> Result<(), SiftError> {
        unsafe {
            c_try(|| {
                crate::host::sift_agg_pgexpr_derive_begin(self.x.cast(), (&raw mut self.out).cast());
            })
        }
    }
    pub(super) fn derive_row_step(
        &mut self,
        rslot: &[c_int],
        vecs: &[CSiftVec],
        valid: &mut bool,
        row: u16,
    ) -> Result<(), SiftError> {
        let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
        for (dst, &c) in inp.iter_mut().zip(self.col.iter().take(self.nin as usize)) {
            *dst = &raw const vecs[rslot[c as usize] as usize];
        }
        unsafe {
            c_try(|| {
                crate::host::sift_agg_pgexpr_derive_row(
                    self.x.cast(),
                    inp.as_ptr().cast(),
                    row,
                    (&raw mut self.out).cast(),
                    ptr::from_mut(valid),
                );
            })
        }
    }
    pub(super) fn derive_row_end(
        &mut self,
        selection: &mut CSiftBatchSel,
        valid_flag: bool,
    ) -> Result<&mut CSiftVec, SiftError> {
        unsafe {
            c_try(|| {
                crate::host::sift_agg_pgexpr_derive_end(
                    self.x.cast(),
                    ptr::from_mut(selection).cast(),
                    valid_flag,
                    (&raw mut self.out).cast(),
                );
            })?;
        }
        Ok(&mut self.out.vec)
    }
}
pub(super) fn type_layout(typid: u32) -> Result<(i16, bool), SiftError> {
    unsafe {
        let (mut tl, mut tbv) = (0i16, false);
        c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut tbv))?;
        Ok((tl, tbv))
    }
}
pub(super) fn resid_new(cx: McxtRef<'_>, ext: Option<&CSiftAggExt>) -> Result<*mut c_void, SiftError> {
    let ext_p = ext.map_or(ptr::null(), ptr::from_ref);
    unsafe { c_try(|| crate::host::sift_agg_resid_new(cx.as_ptr().cast(), ext_p).cast()) }
}
pub(super) fn resid_cond_dim(ext: &CSiftAggExt, expr: PgRef<'_, c_void>) -> Result<i32, SiftError> {
    unsafe {
        let vars = c_try(|| pull_var_clause(expr.as_ptr().cast(), pg_layout().pvc_recurse_placeholders))?;
        let mut n = 0i32;
        for v in list_iter_ptr::<u8>(vars.cast()) {
            let attno = node_fields::var(live(v)?)[1] as i64;
            invariant_check(
                attno >= 1 && (attno as usize) <= ext.rcol.len(),
                "residual condition attribute number out of bounds",
            )?;
            let c = &ext.rcol[(attno - 1) as usize];
            let d = if c.src == SAGG_SRC_ELEM {
                ext.ndims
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
pub(super) unsafe fn joined_key(exec: &CSiftAggExec, index: usize) -> Option<*mut CSiftAggKeyExpr> {
    if exec.joined.is_null() {
        return None;
    }
    let key = unsafe { *exec.joined.add(index) };
    (!key.is_null()).then_some(key)
}
pub(super) fn clause_bind_all(p: &mut CSiftAggPipe) -> Result<*mut CSiftClause, SiftError> {
    unsafe {
        let sp = &*p.spec;
        if p.group.is_null() && p.fclause.is_null() && sp.nfilters > 0 {
            p.fclause = crate::group::filter_derive::bind_filters(
                p.cx,
                p.spec,
                "the FILTER clause of the aggregate pipe is not compiled",
            )?
            .cast();
        }
        Ok(if !p.group.is_null() { (*p.group.cast::<CSiftAggGroup>()).clause.cast() } else { p.fclause.cast() })
    }
}
pub(super) fn gate_raise(p: &CSiftAggPipe, column: i32) -> Result<(), SiftError> {
    unsafe {
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        c_try(|| {
            let f: unsafe extern "C" fn(*const c_void, c_int) = fn_ptr(g.raise.cast());
            f(g.raise_arg, column);
        })
    }
}
pub(super) fn gate_raise_expression(p: &CSiftAggPipe, arg: Option<PgRef<'_, c_void>>) -> Result<(), SiftError> {
    unsafe {
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        let arg_p = arg.map_or(ptr::null_mut(), PgRef::as_ptr);
        c_try(|| {
            let f: unsafe extern "C" fn(*const c_void, *mut c_void, *mut c_void) = fn_ptr(g.raise_jexpr.cast());
            f(g.raise_arg, ptr::from_ref(p).cast_mut().cast(), arg_p);
        })
    }
}
pub(super) fn gate_raise_late_row(p: &CSiftAggPipe) -> Result<(), SiftError> {
    unsafe {
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        c_try(|| sift_cb_raise_ed(g.late_row.cast(), false))
    }
}
pub(super) fn gate_raise_exists(p: &CSiftAggPipe) -> Result<(), SiftError> {
    unsafe {
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        c_try(|| sift_cb_raise_ed(g.exists_err.cast(), false))
    }
}
pub(super) fn reach_sink_group(p: &CSiftAggPipe, b: &CSiftAggPipeBatch) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            if let Some(g) = p.gate.as_ref().filter(|g| !g.reach.is_null()) {
                let f: unsafe extern "C" fn(*mut u8, *mut CSiftBatchSel, *const *mut CSiftVec, *const *mut CSiftVec) =
                    fn_ptr(g.reach.cast());
                f(g.reach_arg.cast(), b.bs, p.keyvec, p.argvec);
            } else if !p.sink.is_null() {
                let f: unsafe extern "C" fn(*mut u8, *mut CSiftBatchSel, *const *mut CSiftVec, *const *mut CSiftVec) =
                    fn_ptr(p.sink.cast());
                f(p.sink_arg.cast(), b.bs, p.keyvec, p.argvec);
            } else {
                if !p.rows.is_null() {
                    let addrs = (*b.vec.add((p.nfact - 1) as usize)).data_mut_ptr().cast::<u64>();
                    crate::abi::entry::sift_agg_rows_update(p.rows.cast(), b.bs, p.keyvec, addrs);
                }
                if !p.group.is_null() {
                    crate::host::sift_agg_group_update(p.group.cast(), b.bs, p.keyvec.cast(), p.argvec.cast());
                }
            }
        })
    }
}
pub(super) fn tmp_mcxt_new() -> Result<*mut sift_abi::HostMemCtx, SiftError> {
    sift_pg_base::pg::mcxt::mcxt_create_small_here(c"sift late jexpr")
}
pub(super) fn resid_filter(
    p: &CSiftAggPipe,
    b: &CSiftAggPipeBatch,
    target: &mut CSiftBatchSel,
    start: i32,
    end: i32,
    head: bool,
) -> Result<(), SiftError> {
    unsafe {
        let nrcol = (*(*p.spec).ext).nrcol as usize;
        let mut rv = [ptr::null::<CSiftVec>(); SIFT_AGG_RESID_COLS];
        for i in 0..nrcol {
            rv[i] = b.vec.add(p.rslot[i] as usize);
        }
        let target_p = ptr::from_mut(target);
        c_try(|| {
            if head {
                crate::host::sift_agg_resid_filter_head(p.resid, start, end, rv.as_ptr(), target_p);
            } else {
                crate::host::sift_agg_resid_filter(p.resid.cast(), start, rv.as_ptr(), target_p);
            }
        })
    }
}
pub(super) fn resid_free(p: &mut CSiftAggPipe) -> Result<(), SiftError> {
    crate::host::sift_agg_resid_free(p.resid.cast());
    p.resid = ptr::null_mut();
    Ok(())
}
