use crate::abi::agg::SIFT_AGG_MAX_COLS;
use crate::abi::pg_leaves::{c_try, fn_ptr, invariant_check, list_iter_ptr, list_len, mcxt_alloc0, node_fields};
use crate::abi::pg_sys::{exprType, getBaseType, pull_var_clause};
use crate::abi::spec::{CSiftAggExt, CSiftAggPipe, CSiftAggPipeBatch, SIFT_AGG_RESID_COLS};
use crate::abi::vec::CSiftBatchSel;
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
use sift_pg_sys::pg::get_typlenbyval;
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggKeyExpr {
    x: *mut CSiftAggPgExpr,
    nin: c_int,
    col: [c_int; SIFT_AGG_MAX_COLS],
    out: CSiftVxOut,
}
impl CSiftAggKeyExpr {
    pub(super) fn new<'a>(
        cx: McxtRef<'a>,
        state: Option<PgRef<'_, sift_pg_sys::pg::PlanState>>,
        ext: &CSiftAggExt,
        expr: PgRef<'_, sift_pg_sys::pg::Node>,
    ) -> Result<PgRef<'a, Self>, SiftError> {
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
            live(ke)
        }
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
                crate::host::sift_agg_pgexpr_derive_begin(
                    sift_pg_base::pg::borrow::PgRef::from_raw(self.x.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw((&raw mut self.out).cast()),
                );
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
        let mut inp = [ptr::null::<c_void>(); SIFT_AGG_MAX_COLS];
        for (dst, &c) in inp.iter_mut().zip(self.col.iter().take(self.nin as usize)) {
            *dst = (&raw const vecs[rslot[c as usize] as usize]).cast();
        }
        unsafe {
            c_try(|| {
                crate::host::sift_agg_pgexpr_derive_row(
                    &mut *self.x.cast(),
                    &inp,
                    row,
                    &mut *(&raw mut self.out).cast(),
                    valid,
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
                    sift_pg_base::pg::borrow::PgRef::from_raw(self.x.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(ptr::from_mut(selection).cast()),
                    valid_flag,
                    sift_pg_base::pg::borrow::PgRef::from_raw((&raw mut self.out).cast()),
                );
            })?;
        }
        Ok(&mut self.out.vec)
    }
}
pub fn sift_agg_key_expr_reset(key: Option<&CSiftAggKeyExpr>) -> Result<(), SiftError> {
    let Some(key) = key else { return Ok(()) };
    unsafe { c_try(|| crate::host::sift_agg_pgexpr_reset_cache(key.x.cast())) }
}
pub(super) fn type_layout(typid: u32) -> Result<(i16, bool), SiftError> {
    unsafe {
        let (mut tl, mut tbv) = (0i16, false);
        c_try(|| get_typlenbyval(typid, &raw mut tl, &raw mut tbv))?;
        Ok((tl, tbv))
    }
}
pub(super) fn resid_cond_dim(ext: &CSiftAggExt, expr: PgRef<'_, sift_pg_sys::pg::Node>) -> Result<i32, SiftError> {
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
pub(super) fn joined_key(exec: &CSiftAggExec, index: usize) -> Option<PgRef<'_, CSiftAggKeyExpr>> {
    if exec.joined.is_null() {
        return None;
    }
    unsafe { PgRef::from_raw(*exec.joined.add(index)) }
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
pub(super) fn gate_raise_expression(
    p: &mut CSiftAggPipe,
    arg: Option<PgRef<'_, CSiftAggPipeBatch>>,
) -> Result<(), SiftError> {
    unsafe {
        let Some(g) = p.gate.as_ref() else {
            return Ok(());
        };
        let arg_p = arg.map_or(ptr::null_mut(), PgRef::as_ptr);
        c_try(|| {
            let f: unsafe extern "C" fn(*const c_void, *mut c_void, *mut c_void) = fn_ptr(g.raise_jexpr.cast());
            f(g.raise_arg, ptr::from_mut(p).cast(), arg_p.cast());
        })
    }
}
pub(super) fn gate_raise_error(error: Option<PgRef<'_, sift_abi::PgErrorData>>) -> Result<(), SiftError> {
    let Some(error) = error else { return Ok(()) };
    unsafe { c_try(|| sift_cb_raise_ed(error.as_ptr().cast(), false)) }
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
                    let vecs = sift_pg_base::guard::opt_slice_mut(b.vec, p.nfact.max(0) as usize);
                    let addrs = vecs[(p.nfact - 1) as usize].data_mut_ptr().cast::<u64>();
                    crate::abi::entry::sift_agg_rows_update(p.rows.cast(), b.bs, p.keyvec, addrs);
                }
                if !p.group.is_null() {
                    crate::host::sift_agg_group_update(p.group.cast(), b.bs, p.keyvec.cast(), p.argvec.cast());
                }
            }
        })
    }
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
        let vecs = sift_pg_base::guard::opt_slice_mut(b.vec, p.nslots.max(0) as usize);
        let mut cols = [None; SIFT_AGG_RESID_COLS];
        for (col, &slot) in cols[..nrcol].iter_mut().zip(&p.rslot) {
            *col = PgRef::from_raw(&raw mut vecs[slot as usize]);
        }
        let resid = live(p.resid)?;
        c_try(|| crate::host::sift_agg_resid_filter(resid, start, head.then_some(end), &cols[..nrcol], target))
    }
}
