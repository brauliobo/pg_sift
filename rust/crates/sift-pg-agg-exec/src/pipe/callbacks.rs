use crate::abi::agg::CSiftAggVexpr;
use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::{
    c_try, list_len, list_nth_ptr, mcxt_alloc0, mcxt_cur, mcxt_switch, node_fields,
};
use crate::abi::pg_sys::{FunctionCall2Coll, float_overflow_error};
use crate::abi::spec::CSiftAggSpec;
use crate::abi::win_topn::{CSiftStoreOps, CSiftTournOps};
use crate::host::sift_datebin_raise;
use crate::host::sift_mem_allocset_create;
use crate::host::{
    sift_agg_input_bind, sift_agg_input_init_rel, sift_agg_input_init_table, sift_agg_vexpr_quals,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::externs::{InitMaterializedSRF, get_atttypetypmodcoll};
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::win::partsort::CSiftAggSource;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_AGG_BQ_RELID;
use sift_pg_base::abi::externs::MemoryContextDelete;
unsafe extern "C" {
    fn get_collation_name(oid: u32) -> *mut c_char;
    fn pull_varattnos(node: *const sift_abi::PgNode, varno: u32, varattnos: *mut *mut c_void);
    fn float_underflow_error() -> !;
    fn float_zero_divide_error() -> !;
    pub fn sift_cb_raise_ed(ed: *mut c_void, rethrow: bool) -> !;
}
pub(crate) fn invoke_u64(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, u64) = crate::abi::pg_leaves::fn_ptr(a.p0);
        let (p1, u0) = (a.p1, a.u0);
        c_try(|| f(p1, u0))
    }
}
pub(crate) fn invoke_u32_u64(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, u32, u64) = crate::abi::pg_leaves::fn_ptr(a.p0);
        let (p1, u0, u1) = (a.p1, a.u0 as u32, a.u1);
        c_try(|| f(p1, u0, u1))
    }
}
pub(crate) fn invoke_dictseen_emit(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32) =
            crate::abi::pg_leaves::fn_ptr(a.p0);
        let (p1, p2, u0) = (a.p1, a.p2, a.u0 as u32);
        c_try(|| f(p1, p2, u0))
    }
}
pub(crate) fn tourn_ops_call(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let ops = &*a.p0.cast::<CSiftTournOps>();
        let f_opt = match a.u0 {
            1 => ops.expand,
            2 => ops.frontier_next,
            _ => ops.scan,
        };
        let (p1, p2, p3) = (a.p1, a.p2, a.p3);
        c_try(|| {
            if let Some(f) = f_opt {
                f(p1, p2, p3);
            }
        })
    }
}
pub(crate) fn coll_info(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        if a.u1 == 1 {
            a.b0 = crate::abi::inline::sift_collate_is_c(a.u0 as u32);
            Ok(())
        } else {
            a.p0 = c_try(|| get_collation_name(a.u0 as u32))?.cast();
            Ok(())
        }
    }
}
pub(crate) fn vexpr_raise_special(fail: &crate::vexpr::kern::CVexprFail) -> Result<(), SiftError> {
    unsafe {
        use crate::vexpr::kern::{E_FDIV0, E_FOVF, E_FUNF};
        c_try(|| match fail.kind {
            E_FOVF => float_overflow_error(),
            E_FUNF => float_underflow_error(),
            E_FDIV0 => float_zero_divide_error(),
            _ => sift_cb_raise_ed(fail.host, true),
        })
    }
}
#[inline]
pub fn try_cb_scan(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    unsafe {
        match op {
            1 => Some((|| {
                let inp =
                    mcxt_alloc0(mcxt_cur(), size_of::<CSiftAggInput>())?.cast::<CSiftAggInput>();
                c_try(|| {
                    if !a.p2.is_null() {
                        sift_agg_input_init_rel(inp, a.p2.cast());
                    } else {
                        sift_agg_input_init_table(inp, a.p1);
                    }
                    sift_agg_input_bind(inp, a.p0.cast());
                })?;
                a.p0 = inp.cast();
                a.p1 = (*inp).col.as_mut_ptr().cast();
                a.u0 = u64::from((*inp).indexoid);
                a.i0 = i64::from((*inp).ncols);
                Ok(())
            })()),
            2 => Some((|| {
                let sp = &*a.p0.cast::<CSiftAggSpec>();
                let mut probe = *a.p1.cast::<CSiftAggInput>();
                probe.ncols = 0;
                a.p0 = c_try(|| {
                    crate::host::sift_agg_bq_open(
                        mcxt_cur().cast(),
                        sp.vqual,
                        (&raw const probe).cast(),
                        a.p2,
                        a.p3,
                        sp.exec,
                        sp.vqual_ordered,
                    )
                })?;
                Ok(())
            })()),
            3 => Some((|| {
                let inp = &mut *a.p2.cast::<CSiftAggInput>();
                inp.ncols = a.i0 as c_int;
                let ops = &*a.p0.cast::<CSiftStoreOps>();
                let open_fn: unsafe extern "C" fn(
                    *mut c_void,
                    *mut c_void,
                    *const c_void,
                    bool,
                ) -> *mut c_void = crate::abi::pg_leaves::fn_ptr(ops.open);
                let (p1, p2) = (a.p1, a.p2);
                a.p0 = c_try(|| open_fn(p1, p2, ptr::null(), false))?;
                Ok(())
            })()),
            4 => Some((|| {
                let src = &*a.p0.cast::<CSiftAggSource>();
                let mut b: crate::win::carry::CSiftAggBatch = core::mem::zeroed();
                let got = c_try(|| {
                    if let Some(f) = src.next {
                        f(a.p0.cast(), &raw mut b)
                    } else {
                        false
                    }
                })?;
                a.b0 = got;
                if got {
                    let dst = a.p1.cast::<CSiftVec>();
                    for i in 0..(a.i0 as usize) {
                        *dst.add(i) = *b.col.add(i);
                    }
                    a.u0 = u64::from(b.n);
                    a.p2 = b.mask.cast_mut().cast();
                }
                Ok(())
            })()),
            5 => Some(c_try(|| crate::host::sift_agg_bq_filter(a.p0, a.p1))),
            6 => Some({
                let src = &*a.p0.cast::<CSiftAggSource>();
                let p0 = a.p0;
                c_try(|| {
                    if let Some(f) = src.close {
                        f(p0.cast());
                    }
                })
            }),
            30 => Some((|| {
                if !a.b0 {
                    let cx = c_try(|| sift_mem_allocset_create(mcxt_cur(), a.p0.cast()))?;
                    a.p1 = mcxt_switch(cx.cast()).cast();
                    a.p0 = cx;
                    Ok(())
                } else {
                    mcxt_switch(a.p1.cast());
                    c_try(|| MemoryContextDelete(a.p0.cast()))
                }
            })()),
            41 => Some((|| {
                let mut nsrc: c_int = 0;
                a.p0 = c_try(|| {
                    crate::host::sift_agg_rel_sources_alloc(a.p0.cast(), a.p1.cast(), &raw mut nsrc)
                })?
                .cast();
                a.i0 = i64::from(nsrc);
                Ok(())
            })()),
            43 if a.b0 => Some((|| {
                let mut vx = MaybeUninit::<CSiftAggVexpr>::uninit();
                a.b0 = c_try(|| {
                    sift_agg_vexpr_quals(
                        mcxt_cur(),
                        a.p0.cast(),
                        a.u0 as u32,
                        ptr::null_mut(),
                        a.p1.cast(),
                        vx.as_mut_ptr().cast(),
                    )
                })?;
                Ok(())
            })()),
            44 if !a.b0 => Some((|| {
                let (mut ty, mut co, mut tm) = (0u32, 0u32, 0i32);
                c_try(|| {
                    get_atttypetypmodcoll(
                        a.u0 as u32,
                        a.i0 as i16,
                        &raw mut ty,
                        &raw mut tm,
                        &raw mut co,
                    );
                })?;
                a.u0 = u64::from(ty);
                a.i0 = i64::from(tm);
                a.u1 = u64::from(co);
                Ok(())
            })()),
            45 => Some((|| {
                let mut attrs = ptr::null_mut();
                c_try(|| pull_varattnos(a.p0.cast(), SIFT_AGG_BQ_RELID, &raw mut attrs))?;
                a.p0 = attrs;
                Ok(())
            })()),
            50 if a.u0 == 1 => Some((|| {
                let src = &*a.p0.cast::<CSiftAggSource>();
                let (p0, p1) = (a.p0, a.p1);
                a.b0 = c_try(|| {
                    if let Some(f) = src.next {
                        f(p0.cast(), p1.cast())
                    } else {
                        false
                    }
                })?;
                Ok(())
            })()),
            50 if a.u0 == 2 => Some(c_try(|| crate::host::sift_agg_bq_filter(a.p0, a.p1))),
            _ => None,
        }
    }
}
#[inline]
pub fn try_cb_sql_stream(op: u32, a: &mut SiftCoreBArgs) -> Option<Result<(), SiftError>> {
    unsafe {
        match op {
            9 => Some(c_try(|| InitMaterializedSRF(a.p0.cast(), 0))),
            14 => Some((|| {
                #[repr(C)]
                struct CApproxHashHead {
                    _kind: c_int,
                    collid: u32,
                    fn_off: u8,
                }
                let ah = a.p0.cast::<CApproxHashHead>();
                let collid = (*ah).collid;
                let finfo = (&raw mut (*ah).fn_off).cast::<c_void>();
                a.u0 = c_try(|| FunctionCall2Coll(finfo, collid, a.u0, 0))?;
                Ok(())
            })()),
            50 if a.u0 == 3 || a.u0 == 4 => Some((|| {
                if a.u0 == 4 {
                    let mut ns: c_int = 0;
                    a.p0 = c_try(|| {
                        crate::host::sift_agg_rel_sources_alloc(
                            a.p0.cast(),
                            a.p1.cast(),
                            &raw mut ns,
                        )
                    })?
                    .cast();
                    a.i0 = i64::from(ns);
                } else {
                    use crate::abi::pg_leaves::{fast, p_u64, u64_p};
                    use crate::host::{
                        sift_agg_group_methods, sift_agg_spec_unpack, sift_agg_stage_target,
                    };
                    let pl = u64_p::<c_void>(node_fields(18, a.p1)?[2]);
                    let mut ok = true;
                    for i in 0..list_len(pl.cast()) {
                        let path = list_nth_ptr(pl.cast(), i);
                        if fast(10, p_u64(path), 0, 0) == 15 {
                            let pf = node_fields(16, path)?;
                            if u64_p::<c_void>(pf[3]).cast_const() == sift_agg_group_methods()
                                && pf[5] != 0
                            {
                                let cpriv = u64_p::<c_void>(pf[5]);
                                let sp = c_try(|| {
                                    sift_agg_spec_unpack(
                                        list_nth_ptr(cpriv.cast(), 0).cast(),
                                        ptr::null_mut(),
                                    )
                                })?;
                                ok &= (*sp).derived_preagg == 0;
                                c_try(|| {
                                    if !(*sp).ext.is_null() {
                                        crate::pg::externs::pfree((*sp).ext.cast());
                                    }
                                    if !(*sp).route.is_null() {
                                        crate::host::sift_agg_scope_route_free((*sp).route.cast());
                                    }
                                    crate::pg::externs::pfree(sp.cast());
                                })?;
                            }
                        }
                    }
                    a.b0 = ok;
                    if ok {
                        c_try(|| sift_agg_stage_target(a.p0.cast(), a.i0 as u32, a.p1.cast()))?;
                    }
                }
                Ok(())
            })()),
            59 if a.u0 == 3 => Some((|| {
                use crate::abi::pg_leaves::{fast, p_u64, u64_p};
                let mut css_i = [0u64; 9];
                let _ = fast(18, p_u64(a.p0), p_u64(css_i.as_mut_ptr()), 0);
                let es = u64_p::<c_void>(css_i[2]);
                let qcx = u64_p::<sift_abi::HostMemCtx>(css_i[5]);
                let snap = u64_p::<c_void>(css_i[6]);
                let sr =
                    c_try(|| crate::host::sift_agg_source_open(a.u1 as u32, a.b0, 1, a.p1.cast()))?;
                let cx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg run".as_ptr()))?;
                c_try(|| {
                    crate::host::sift_agg_source_enter(sr, a.b0, snap.cast());
                    crate::host::sift_agg_source_close(sr, a.b0, 0);
                })?;
                a.p2 = mcxt_switch(cx.cast()).cast();
                a.p0 = cx;
                a.p1 = es;
                Ok(())
            })()),
            60 if a.b0 => Some((|| {
                a.b0 = c_try(|| crate::abi::entry::sift_stream_step(a.p0.cast()))?;
                Ok(())
            })()),
            61 if a.u0 == 1 => Some({
                let src = &*a.p0.cast::<CSiftAggSource>();
                let p0 = a.p0;
                c_try(|| {
                    if let Some(f) = src.close {
                        f(p0.cast());
                    }
                })
            }),
            61 if a.u0 == 2 => Some(c_try(|| crate::host::sift_agg_fifo_close(a.p1))),
            62 if a.u0 == 1 => Some((|| {
                let src = &*a.p0.cast::<CSiftAggSource>();
                let (p0, p1) = (a.p0, a.p1);
                a.b0 = c_try(|| {
                    if let Some(f) = src.next {
                        f(p0.cast(), p1.cast())
                    } else {
                        false
                    }
                })?;
                Ok(())
            })()),
            62 if a.u0 == 2 => Some(c_try(|| sift_datebin_raise(a.u1 as u32))),
            63 if a.u0 == 1 => {
                a.p0 = mcxt_switch(a.p0.cast()).cast();
                Some(Ok(()))
            }
            63 if a.u0 == 3 => Some((|| {
                let v = sift_abi::ffi::CSiftI128 { lo: a.u1, hi: a.i0 };
                let sc = a.i1 as c_int;
                a.u0 = c_try(|| crate::host::sift_agg_numeric_from_i128(v, sc))? as u64;
                Ok(())
            })()),
            63 if a.u0 == 4 => Some((|| {
                let p0 = a.p0;
                a.u0 = c_try(|| crate::host::sift_numavg_datum(p0))?;
                Ok(())
            })()),
            63 if a.u0 == 6 => Some((|| {
                let v = sift_abi::ffi::CSiftI128 {
                    lo: a.i0 as u64,
                    hi: if a.i0 < 0 { -1 } else { 0 },
                };
                let sc = a.i1 as c_int;
                a.u0 = c_try(|| crate::host::sift_agg_numeric_from_i128(v, sc))? as u64;
                Ok(())
            })()),
            _ => None,
        }
    }
}
