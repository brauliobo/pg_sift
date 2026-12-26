//! Direct Rust implementation of all `cb_pipe` ops (replacing `sift_cb_pipe_op`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;

use crate::agg::exec::abi::agg::SIFT_AGG_MAX_COLS;
use crate::agg::exec::abi::core_args::SiftCoreBArgs;
use crate::agg::exec::abi::pg_leaves::{
    c_try, fn_ptr, invariant_check, list_len, list_nth_ptr, mcxt_alloc, mcxt_alloc0,
    mcxt_create_small, mcxt_cur, node_fields,
};
use crate::agg::exec::abi::pg_sys::{exprType, get_typlenbyval, getBaseType, pull_var_clause};
use crate::agg::exec::abi::spec::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeBatch, SIFT_AGG_RESID_COLS,
};
use crate::agg::exec::abi::vec::{CSiftBatchSel, CSiftVec};
use crate::agg::exec::filter::eval::CSiftClause;
use crate::agg::exec::group::abi::CSiftAggGroup;
use crate::agg::exec::pipe::callbacks::sift_cb_raise_ed;
use crate::agg::exec::vexpr::expr_str::{CSiftVxOut, sift_vx_out_init};
use crate::agg_core::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM};
use crate::f2::agg::two::core::abi::CSiftAggPgIn;
use crate::r3_apv_ffi::core_a::misc::CSiftAggExec;
use crate::r3_core_ffi::expr_eval_ffi::CSiftAggPgExpr;
use crate::unnest_pg::abi::{PVC_RECURSE_PLACEHOLDERS, SIFT_AGG_PGX_RELID};

#[repr(C)]
struct CSiftAggKeyExpr {
    x: *mut CSiftAggPgExpr,
    nin: c_int,
    col: [c_int; SIFT_AGG_MAX_COLS],
    out: CSiftVxOut,
}

#[inline]
pub(crate) fn try_cb_pipe(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    match op {
        1 => Some((|| unsafe {
            let x = &*a.p2.cast::<CSiftAggExt>();
            let cx = a.p0.cast();
            let ke = mcxt_alloc0(cx, size_of::<CSiftAggKeyExpr>())?.cast::<CSiftAggKeyExpr>();
            let mut vars = ptr::null_mut();
            let ok = c_try(|| {
                crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_vars(
                    a.p3,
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
            for j in 0..(nin as usize) {
                let v = list_nth_ptr(vars, j as c_int);
                let attno = node_fields(0, v)?[1] as i64;
                let col_idx = (attno - 1) as usize;
                let c = &x.rcol[col_idx];
                (*ke).col[j] = col_idx as c_int;
                pin[j] = CSiftAggPgIn {
                    typid: c.typid,
                    scale: c.scale,
                };
            }
            let ren = c_try(|| {
                crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_renumber(
                    a.p3,
                    SIFT_AGG_PGX_RELID,
                    0,
                    vars,
                )
            })?;
            (*ke).x = c_try(|| {
                crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_open(
                    a.p0,
                    a.p1,
                    ren,
                    nin,
                    pin.as_ptr().cast(),
                )
            })?
            .cast();
            (*(*ke).x).restype = c_try(|| getBaseType(exprType(a.p3)))?;
            c_try(|| sift_vx_out_init(&raw mut (*ke).out, cx))?;
            a.p4 = ke.cast();
            Ok(())
        })()),
        2 => Some(unsafe {
            let ke = &*a.p0.cast::<CSiftAggKeyExpr>();
            c_try(|| crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_reset_cache(ke.x.cast()))
        }),
        3 => Some((|| unsafe {
            let p = &*a.p0.cast::<CSiftAggPipe>();
            let ke = &mut *a.p1.cast::<CSiftAggKeyExpr>();
            let b = &*a.p2.cast::<CSiftAggPipeBatch>();
            let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
            for j in 0..(ke.nin as usize) {
                inp[j] = b.vec.add(p.rslot[ke.col[j] as usize] as usize);
            }
            c_try(|| {
                crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_derive(
                    ke.x.cast(),
                    inp.as_ptr().cast(),
                    a.p3,
                    (&raw mut ke.out).cast(),
                );
            })?;
            a.p4 = (&raw mut ke.out.vec).cast();
            Ok(())
        })()),
        4 => Some(unsafe {
            let ke = &*a.p0.cast::<CSiftAggKeyExpr>();
            a.u0 = u64::from((*ke.x).restype);
            Ok(())
        }),
        6 => Some((|| unsafe {
            let mut tl = 0i16;
            let mut tbv = false;
            c_try(|| get_typlenbyval(a.u0 as u32, &raw mut tl, &raw mut tbv))?;
            a.i0 = i64::from(tl);
            a.b0 = tbv;
            Ok(())
        })()),
        9 => Some((|| unsafe {
            a.p2 = c_try(|| {
                crate::r3_ajsp_ffi::join_lookup_found::sift_agg_resid_new(a.p0, a.p1.cast())
            })?
            .cast();
            Ok(())
        })()),
        10 => Some((|| unsafe {
            let x = &*a.p0.cast::<CSiftAggExt>();
            let vars = c_try(|| pull_var_clause(a.p1, PVC_RECURSE_PLACEHOLDERS))?;
            let nvars = list_len(vars);
            let mut n = 0i32;
            for j in 0..nvars {
                let v = list_nth_ptr(vars, j);
                let attno = node_fields(0, v)?[1] as i64;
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
            a.i0 = i64::from(n);
            Ok(())
        })()),
        11 => Some(unsafe {
            a.p1 = if !a.p0.is_null() {
                let ex = &*a.p0.cast::<CSiftAggExec>();
                if !ex.joined.is_null() {
                    *ex.joined.add(a.i0 as usize)
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            };
            Ok(())
        }),
        12 => Some((|| unsafe {
            let p = &mut *a.p0.cast::<CSiftAggPipe>();
            let sp = &*p.spec;
            if p.group.is_null() && p.fclause.is_null() && sp.nfilters > 0 {
                p.fclause = mcxt_alloc(p.cx, (sp.nfilters as usize) * size_of::<CSiftClause>())?;
                for f in 0..sp.nfilters {
                    let q = list_nth_ptr(sp.filter, f);
                    let ok = c_try(|| {
                        crate::r3_apv_ffi::s1_exports::sift_agg_clause_bind(
                            p.cx.cast(),
                            q,
                            p.spec.cast(),
                            p.fclause.cast::<CSiftClause>().add(f as usize).cast(),
                        )
                    })?;
                    invariant_check(
                        ok,
                        "the FILTER clause of the aggregate pipe is not compiled",
                    )?;
                }
            }
            a.p1 = if !p.group.is_null() {
                (*p.group.cast::<CSiftAggGroup>()).clause.cast()
            } else {
                p.fclause
            };
            Ok(())
        })()),
        13 => Some(unsafe {
            let p = &*a.p0.cast::<CSiftAggPipe>();
            let g = &*p.gate;
            let (u0, i0, p0, p1) = (a.u0, a.i0 as c_int, a.p0, a.p1);
            c_try(|| match u0 {
                1 => {
                    let f: unsafe extern "C" fn(*const c_void, c_int) = fn_ptr(g.raise);
                    f(g.raise_arg, i0);
                }
                2 => {
                    let f: unsafe extern "C" fn(*const c_void, *mut c_void, *mut c_void) =
                        fn_ptr(g.raise_jexpr);
                    f(g.raise_arg, p0, p1);
                }
                3 => sift_cb_raise_ed(g.late_row, false),
                _ => sift_cb_raise_ed(g.exists_err, false),
            })
        }),
        14 => Some(unsafe {
            let ke = &mut *a.p0.cast::<CSiftAggKeyExpr>();
            c_try(|| {
                crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_derive_begin(
                    ke.x.cast(),
                    (&raw mut ke.out).cast(),
                );
            })
        }),
        15 => Some(unsafe {
            let p = &*a.p0.cast::<CSiftAggPipe>();
            let ke = &mut *a.p1.cast::<CSiftAggKeyExpr>();
            let b = &*a.p2.cast::<CSiftAggPipeBatch>();
            let mut inp = [ptr::null::<CSiftVec>(); SIFT_AGG_MAX_COLS];
            for i in 0..(ke.nin as usize) {
                inp[i] = b.vec.add(p.rslot[ke.col[i] as usize] as usize);
            }
            let r = a.u0 as u16;
            let av = a.p3.cast();
            c_try(|| {
                crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_derive_row(
                    ke.x.cast(),
                    inp.as_ptr().cast(),
                    r,
                    (&raw mut ke.out).cast(),
                    av,
                );
            })
        }),
        16 => Some((|| unsafe {
            let ke = &mut *a.p0.cast::<CSiftAggKeyExpr>();
            let (bs, av) = (a.p1, a.b0);
            c_try(|| {
                crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_derive_end(
                    ke.x.cast(),
                    bs,
                    av,
                    (&raw mut ke.out).cast(),
                );
            })?;
            a.p2 = (&raw mut ke.out.vec).cast();
            Ok(())
        })()),
        17 => Some(unsafe {
            let p = &*a.p0.cast::<CSiftAggPipe>();
            let b = &*a.p1.cast::<CSiftAggPipeBatch>();
            c_try(|| {
                if !(*p.gate).reach.is_null() {
                    let f: unsafe extern "C" fn(
                        *mut c_void,
                        *mut CSiftBatchSel,
                        *const *mut CSiftVec,
                        *const *mut CSiftVec,
                    ) = fn_ptr((*p.gate).reach);
                    f((*p.gate).reach_arg, b.bs, p.keyvec, p.argvec);
                } else if !p.sink.is_null() {
                    let f: unsafe extern "C" fn(
                        *mut c_void,
                        *mut CSiftBatchSel,
                        *const *mut CSiftVec,
                        *const *mut CSiftVec,
                    ) = fn_ptr(p.sink);
                    f(p.sink_arg, b.bs, p.keyvec, p.argvec);
                } else {
                    if !p.rows.is_null() {
                        let addrs = (*b.vec.add((p.nfact - 1) as usize)).data.cast::<u64>();
                        crate::agg::exec::abi::entry::sift_agg_rows_update(
                            p.rows.cast(),
                            b.bs,
                            p.keyvec,
                            addrs,
                        );
                    }
                    if !p.group.is_null() {
                        crate::r3_apv_ffi::core_a::group_node::sift_agg_group_update(
                            p.group.cast(),
                            b.bs,
                            p.keyvec.cast(),
                            p.argvec.cast(),
                        );
                    }
                }
            })
        }),
        18 => Some((|| {
            a.p0 = mcxt_create_small(mcxt_cur(), c"sift late jexpr")?.cast();
            Ok(())
        })()),
        19 => Some(unsafe {
            let p = &*a.p0.cast::<CSiftAggPipe>();
            let b = &*a.p1.cast::<CSiftAggPipeBatch>();
            let nrcol = (*(*p.spec).ext).nrcol as usize;
            let mut rv = [ptr::null::<CSiftVec>(); SIFT_AGG_RESID_COLS];
            for i in 0..nrcol {
                rv[i] = b.vec.add(p.rslot[i] as usize);
            }
            let (b0, i0, i1, p2) = (a.b0, a.i0 as c_int, a.i1 as c_int, a.p2.cast());
            c_try(|| {
                if b0 {
                    crate::r3_ajsp_ffi::join_lookup_found::sift_agg_resid_filter_head(
                        p.resid.cast(),
                        i0,
                        i1,
                        rv.as_ptr(),
                        p2,
                    );
                } else {
                    crate::r3_ajsp_ffi::join_lookup_found::sift_agg_resid_filter(
                        p.resid.cast(),
                        i0,
                        rv.as_ptr(),
                        p2,
                    );
                }
            })
        }),
        20 => Some(unsafe {
            let p = &mut *a.p0.cast::<CSiftAggPipe>();
            crate::r3_ajsp_ffi::join_lookup_found::sift_agg_resid_free(p.resid.cast());
            p.resid = ptr::null_mut();
            Ok(())
        }),
        _ => None,
    }
}
