use crate::hooks::{sift_agg_group_update_cells, sift_agg_pipe_cells, sift_scope_members};
use crate::hooks::{sift_scope_changed, sift_scope_take};
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::inlines;
use crate::plan::host::{invoke, pg};
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
mod join_exec;
pub mod scope_join;
use super::u2p;
use crate::plan::host::client::{fd_addr, fd_batch, fd_get, fd_set, struct_size};
use crate::plan::host::fields::*;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
#[repr(C)]
#[derive(Debug)]
pub struct ScopeShow {
    a: *const c_void,
    b: *const c_void,
    c: *const c_void,
    d: i64,
    e: *const c_void,
}
use crate::hooks::{
    cachebudget_evict_sift_cache_tick as sift_cache_tick, group_filter_invalidate,
    runtime_ext_sift_mem_allocset_exact_create as sift_mem_allocset_exact_create,
    sift_agg_group_takes_cells, sift_agg_par_run, sift_agg_pipe_new, sift_agg_pipe_run,
    sift_agg_pipe_semi, sift_agg_scope_member_key,
};
use crate::plan::bridge::shells::sift_star_probe;
use crate::plan::fuse::show::{sift_agg_scope_show, sift_agg_scope_show_scan};
use crate::plan::group::node::{
    sift_agg_group_finish, sift_agg_group_free, sift_agg_group_new, sift_agg_group_next,
    sift_agg_group_update,
};
use crate::plan::host::externs::{
    CreateStandaloneExprContext, ExecPrepareExpr, ScanKeyInit, getTypeInputInfo,
    index_getnext_slot, index_rescan, tuplestore_tuple_count,
};
use crate::plan::node::datum::vec_datum_res;
use crate::plan::node::direct::tuplestore_gettupleslot;
use crate::plan::node::misc::{sift_agg_exec_begin, sift_agg_exec_reset};
use crate::plan::pb::exports::join::sift_agg_json_exception_read;
use crate::plan::qual::exports::sift_agg_qual_scankeys;
use crate::plan::s1::exports::{
    sift_agg_clause_bind, sift_agg_clause_make_exec, sift_agg_clause_make_params,
    sift_agg_pgexpr_derive, sift_agg_pgexpr_eval, sift_agg_pgexpr_exec, sift_agg_pgexpr_item,
    sift_agg_pgexpr_of, sift_agg_pgexpr_open, sift_agg_pgexpr_plan_ok, sift_agg_pgexpr_renumber,
    sift_agg_pgexpr_vars, sift_agg_pgexpr_vec_type,
};
use crate::plan::scope::route_plan::sift_agg_scope_router;
use crate::plan::star::run_exports::{sift_agg_star_attach, sift_agg_star_dim};
use sift_pg_agg_abi::externs::{
    CreateTemplateTupleDesc, ExecDropSingleTupleTableSlot, ExecIndexEvalRuntimeKeys,
    ExplainPropertyBool, ExplainPropertyInteger, ExplainPropertyUInteger, FreeExprContext,
    TupleDescInitEntry, TupleDescInitEntryCollation, fmgr_info, index_endscan, table_slot_create,
    tuplesort_begin_heap, tuplesort_end, tuplesort_gettupleslot, tuplesort_performsort,
    tuplesort_puttupleslot, tuplestore_end,
};
unsafe extern "C" {
    fn sift_agg_pipe_gated(p: *mut c_void, gt: *const c_void, cb: *mut c_void, arg: *mut c_void);
    fn ExecPrepareQual(qs: *mut c_void, es: *mut c_void) -> *mut c_void;
    pub(crate) fn ExecStoreVirtualTuple(sl: *mut sift_abi::HostSlot) -> *mut c_void;
    fn InstrEndLoop(ins: *mut c_void);
    fn planstate_tree_walker_impl(ps: *mut c_void, cb: *mut c_void, ctx: *mut c_void) -> bool;
    fn BlessTupleDesc(td: *mut sift_abi::PgTupleDesc) -> *mut sift_abi::PgTupleDesc;
    fn get_func_rettype(fnid: u32) -> u32;
    fn construct_empty_array(ty: u32) -> *mut c_void;
    fn pg_detoast_datum(d: *mut c_void) -> *mut c_void;
}
use crate::plan::unnest::host::requests;
pub(crate) fn record_function(a: &mut requests::RecordFunction) -> Result<(), SiftError> {
    unsafe {
        let f = a.arg0;
        let k = a.i32s[0];
        if !matches!(k, 4 | 9 | 11 | 12) {
            a.u64s[0] = u64::from(a.u32s[0]);
        }
        a.u64s[1] = u64::from(a.u32s[1]);
        match k {
            0 => {
                let nf = pg::alloc_zero(struct_size(SZ_SIFTAGGRECFN))?;
                let desc = pg_try_call(|| {
                    (CreateTemplateTupleDesc((a.i32s[1] as u64) as i32)).cast::<sift_abi::PgNode>()
                })?;
                fd_set_ptr(nf, FD_SIFTAGGRECFN_DESC, desc);
                a.arg0 = nf;
                a.arg1 = desc;
            }
            1 => {
                let desc = fd_ptr(f, FD_SIFTAGGRECFN_DESC);
                pg_try_call(|| {
                    TupleDescInitEntry(
                        desc.cast(),
                        (a.i32s[1] as u64) as i16,
                        (a.arg1).cast(),
                        (a.u64s[0]) as u32,
                        ((-1i64) as u64) as i32,
                        (0) as i32,
                    )
                })?;
                if a.u64s[1] != 0 {
                    pg_try_call(|| {
                        TupleDescInitEntryCollation(
                            desc.cast(),
                            (a.i32s[1] as u64) as i16,
                            (a.u64s[1]) as u32,
                        )
                    })?;
                }
            }
            2 => {
                let mut ti: u32 = 0;
                let vio = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_VIO).cast::<u32>();
                let vin = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_VIN)
                    .cast::<u8>()
                    .add(a.i32s[1] as usize * struct_size(SZ_FMGRINFO) as usize);
                pg_try_call(|| {
                    getTypeInputInfo(
                        (a.u64s[0]) as u32,
                        (&raw mut ti).cast(),
                        vio.add(a.i32s[1] as usize).cast(),
                    )
                })?;
                pg_try_call(|| fmgr_info((u64::from(ti)) as u32, vin.cast()))?;
            }
            3 => {
                let desc = fd_ptr(f, FD_SIFTAGGRECFN_DESC);
                inlines::sift_tupdesc_finalize(desc.cast())?;
                pg_try_call(|| (BlessTupleDesc(desc.cast())).cast::<sift_abi::PgNode>())?;
                if a.u64s[0] != 0 {
                    let vfn = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_VFN);
                    pg_try_call(|| fmgr_info((a.u64s[0]) as u32, vfn.cast()))?;
                    let rt = pg_try_call(|| (get_func_rettype((a.u64s[0]) as u32)) as u64)?;
                    fd_set(f, FD_SIFTAGGRECFN_VTYPE, rt);
                }
                if a.i32s[1] != 0 {
                    let ea = pg_try_call(|| {
                        (construct_empty_array((25) as u32)).cast::<sift_abi::PgNode>()
                    })?;
                    fd_set_ptr(f, FD_SIFTAGGRECFN_EMPTY_PATH, ea);
                }
                let fl = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_FLINFO);
                pg_try_call(|| fmgr_info((a.u64s[1]) as u32, fl.cast()))?;
                let ec =
                    pg_try_call(|| (CreateStandaloneExprContext()).cast::<sift_abi::PgNode>())?;
                let sa = pg::single_slot(desc, 1)?;
                fd_set_ptr(f, FD_SIFTAGGRECFN_ECONTEXT, ec);
                fd_set_ptr(f, FD_SIFTAGGRECFN_SLOT, sa);
            }
            13 => {
                let fa = crate::plan::host::client::fd_addr;
                let ptrs: [*mut PgNode; 23] = [
                    fa(f, FD_SIFTAGGRECFN_NCOLS),
                    fa(f, FD_SIFTAGGRECFN_ORD_SLOT),
                    fa(f, FD_SIFTAGGRECFN_KIND_SLOT),
                    fa(f, FD_SIFTAGGRECFN_ORD),
                    fa(f, FD_SIFTAGGRECFN_TYPE),
                    fa(f, FD_SIFTAGGRECFN_TYPLEN),
                    fa(f, FD_SIFTAGGRECFN_TYPBYVAL),
                    fa(f, FD_SIFTAGGRECFN_PRESENT),
                    fa(f, FD_SIFTAGGRECFN_FN),
                    fa(f, FD_SIFTAGGRECFN_VREAD),
                    fa(f, FD_SIFTAGGRECFN_MEMBER),
                    fa(f, FD_SIFTAGGRECFN_MKEY),
                    fa(f, FD_SIFTAGGRECFN_MKEYLEN),
                    fa(f, FD_SIFTAGGRECFN_HAS_LATE),
                    fa(f, FD_SIFTAGGRECFN_NEED_VAL),
                    fa(f, FD_SIFTAGGRECFN_JB),
                    fa(f, FD_SIFTAGGRECFN_JIT),
                    fa(f, FD_SIFTAGGRECFN_JREM),
                    fa(f, FD_SIFTAGGRECFN_ELEM_JBV),
                    fa(f, FD_SIFTAGGRECFN_VAL),
                    fa(f, FD_SIFTAGGRECFN_VAL_NULL),
                    fa(f, FD_SIFTAGGRECFN_KEY),
                    field_pointer(f, FD_SIFTAGGRECFN_DESC),
                ];
                sift_pg_base::guard::copy_opt(ptrs.as_ptr(), a.arg1.cast::<*mut PgNode>(), 23);
            }
            12 => {
                let doc = pg_try_call(|| {
                    (pg_detoast_datum((a.u64s[0] as usize as *mut PgNode).cast()))
                        .cast::<sift_abi::PgNode>()
                })?;
                let vsz = u32::from_ne_bytes([
                    *doc.cast::<u8>(),
                    *doc.cast::<u8>().add(1),
                    *doc.cast::<u8>().add(2),
                    *doc.cast::<u8>().add(3),
                ]) >> 2;
                let mut val = [0u64; 3]; // SiftAggJsonValue: { text: *const, tlen: u32, value: u64 } -> value at [2]
                let vt = fd_get(f, FD_SIFTAGGRECFN_VTYPE);
                let ex = pg_try_call(|| {
                    (sift_agg_json_exception_read(
                        (vt) as u32,
                        true,
                        doc.cast(),
                        (u64::from(vsz)) as u32,
                        (a.arg1).cast(),
                        val.as_mut_ptr().cast(),
                    )) as u64
                })?;
                *a = requests::RecordFunction::default();
                a.u32s[0] = ex as u32;
                a.u64s[0] = val[2];
            }
            5 => {
                let sr = fd_ptr(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT);
                let cnt = if !sr.is_null() {
                    pg_try_call(|| (tuplestore_tuple_count(sr.cast())) as u64)?
                } else {
                    0
                };
                *a = requests::RecordFunction::default();
                a.arg0 = sr;
                a.u64s[0] = cnt;
            }
            6 => {
                let sr = fd_ptr(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT);
                let sl = fd_ptr(f, FD_SIFTAGGRECFN_SLOT);
                let ok = !sr.is_null()
                    && pg_try_call(|| {
                        u64::from(tuplestore_gettupleslot(sr.cast(), true, false, sl.cast()))
                    })? != 0;
                a.u64s[0] = u64::from(ok);
                if ok {
                    let sa = pg::slot_info(sl, 1)?;
                    a.arg0 = sa.values;
                    a.arg1 = sa.nulls;
                }
            }
            7 => {
                let sr = fd_ptr(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT);
                let ec = fd_ptr(f, FD_SIFTAGGRECFN_ECONTEXT);
                if !sr.is_null() {
                    pg_try_call(|| tuplestore_end(sr.cast()))?;
                }
                fd_set_ptr(
                    f,
                    FD_SIFTAGGRECFN_RSINFO_SETRESULT,
                    ptr::null_mut::<PgNode>(),
                );
                inlines::reset_expr_context(ec)?;
            }
            8 => {
                let ec = fd_ptr(f, FD_SIFTAGGRECFN_ECONTEXT);
                let sl = fd_ptr(f, FD_SIFTAGGRECFN_SLOT);
                pg_try_call(|| FreeExprContext(ec.cast(), true))?;
                pg_try_call(|| ExecDropSingleTupleTableSlot(sl.cast()))?;
            }
            4 => pg::record_open(f, a.u64s[0], a.arg1, i64::from(a.i32s[1]), a.arg2)?,
            9 => a.arg0 = pg::record_check(f, a.u64s[0], a.arg1)?,
            10 => {
                let v = pg::record_input(f, a.arg1, i64::from(a.i32s[1]))?;
                *a = requests::RecordFunction::default();
                a.u64s[..2].copy_from_slice(&[v.ok, v.value]);
                a.arg0 = v.error;
            }
            11 => {
                let v = pg::record_value(f, a.u64s[0])?;
                a.u64s[..2].copy_from_slice(&[v.valid, v.value]);
            }
            _ => {}
        }
        Ok(())
    }
}
pub(crate) fn vector_expr(a: &mut requests::VectorExpr) -> Result<(), SiftError> {
    let k = a.i32s[0];
    a.u64s[0] = u64::from(a.u32s[0]);
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p);
    match k {
        0 => {
            a.u64s[0] = crate::plan::host::invoke::u32_ptr_ptr(
                sift_agg_pgexpr_vec_type as *mut PgNode,
                p0,
                p1,
            )?
        }
        1 => {
            unsafe { pg_try_call(|| sift_agg_pgexpr_item(p0.cast(), p1.cast(), p2.cast())) }?;
        }
        2 => {
            a.arg0 = unsafe {
                pg_try_call(|| {
                    (sift_agg_pgexpr_of(p0.cast(), p1.cast(), p2.cast(), p3.cast(), p4.cast()))
                        .cast::<sift_abi::PgNode>()
                })
            }?
        }
        3 => {
            let n = a.i32s[1];
            a.arg0 = unsafe {
                pg_try_call(|| {
                    sift_agg_pgexpr_open(p0.cast(), p1.cast(), p2.cast(), n, p3.cast()).cast()
                })
            }?;
        }
        4 => {
            unsafe { pg_try_call(|| sift_agg_pgexpr_eval(p0.cast(), p1.cast(), p2.cast())) }?;
        }
        5 => {
            unsafe {
                pg_try_call(|| sift_agg_pgexpr_derive(p0.cast(), p1.cast(), p2.cast(), p3.cast()))
            }?;
        }
        6 => {
            a.u64s[0] =
                unsafe { pg_try_call(|| u64::from(sift_agg_pgexpr_plan_ok(p0.cast(), p1.cast()))) }?
        }
        7 => a.u64s[0] = unsafe { pg_try_call(|| u64::from(sift_agg_pgexpr_exec(p0.cast()))) }?,
        8 => {
            a.u64s[0] = unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_pgexpr_vars(
                        p0.cast(),
                        a.u64s[0] as u32,
                        a.i32s[1] as u32,
                        p1.cast(),
                    ))
                })
            }?
        }
        9 => {
            a.arg0 = unsafe {
                pg_try_call(|| {
                    (sift_agg_pgexpr_renumber(
                        p0.cast(),
                        a.u64s[0] as u32,
                        a.i32s[1] as u32,
                        p1.cast(),
                    ))
                    .cast::<sift_abi::PgNode>()
                })
            }?
        }
        _ => {
            if !a.arg2.is_null() {
                let ec = field_pointer(a.arg0, FD_SIFTAGGPGEXPR_ECONTEXT);
                fd_set_ptr(ec, FD_EXPRCONTEXT_ECXT_PARAM_LIST_INFO, p2);
            }
            if a.u64s[0] != 0 {
                fd_set(a.arg0, FD_SIFTAGGPGEXPR_RESTYPE, a.u64s[0]);
            }
            let nl = fd_addr(a.arg0, FD_SIFTAGGPGEXPR_ISNULL);
            let vl = fd_addr(a.arg0, FD_SIFTAGGPGEXPR_VALS);
            let nin = fd_get(a.arg0, FD_SIFTAGGPGEXPR_NIN);
            *a = requests::VectorExpr::default();
            [a.arg0, a.arg1] = [nl, vl];
            a.i32s[0] = nin as i32;
        }
    }
    Ok(())
}
pub(crate) fn pipe_exec(a: &mut requests::PipeExec) -> Result<(), SiftError> {
    let k = a.i32s[0];
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p);
    match k {
        0 => {
            let n = a.i32s[1];
            a.arg0 = unsafe {
                pg_try_call(|| {
                    sift_agg_pipe_new(p0.cast(), p1.cast(), p2.cast(), p3.cast(), n, p4.cast())
                        .cast()
                })
            }?;
        }
        1 => {
            crate::plan::host::invoke::void_ptr_u32(
                sift_agg_pipe_semi as *mut PgNode,
                p0,
                a.i32s[1] as u64,
            )?;
        }
        2 => {
            unsafe { pg_try_call(|| sift_agg_star_attach(p0.cast(), p1.cast())) }?;
        }
        3 => {
            unsafe { pg_try_call(|| sift_agg_pipe_run(p0.cast(), p1.cast(), p2.cast())) }?;
        }
        4 => {
            crate::plan::host::invoke::void_ptr_ptr_ptr_ptr(
                sift_agg_pipe_cells as *mut PgNode,
                p0,
                p1,
                p2,
                p3,
            )?;
        }
        5 => {
            unsafe {
                pg_try_call(|| sift_agg_pipe_gated(p0.cast(), p1.cast(), p2.cast(), p3.cast()))
            }?;
        }
        7 => {
            unsafe {
                pg_try_call(|| sift_agg_group_update(p0.cast(), p1.cast(), p2.cast(), p3.cast()))
            }?;
        }
        8 => {
            invoke::void_ptr_ptr_ptr_ptr(a.arg0, p1, p2, p3, p4)?;
        }
        9 => {
            a.arg0 = crate::plan::host::invoke::ptr_ptr_int(
                sift_agg_star_dim as *mut PgNode,
                p0,
                a.i32s[1] as u64,
            )?
        }
        10 => {
            unsafe { pg_try_call(|| (sift_star_probe(p0.cast(), p1.cast(), p2.cast())) as u64) }?;
        }
        6 => a.arg0 = pg::pipe_filter(a.arg0, a.arg1, a.arg2)?,
        11 => {
            a.arg0 = unsafe { pg::sift_ap_raise_reader() };
        }
        12 => pg::raise_error(a.arg0)?,
        13 => a.arg0 = pg::own(a.arg0, a.arg1, a.arg2)?,
        14 => {
            pg::drop_owned(a.arg0)?;
        }
        _ => {}
    }
    Ok(())
}
pub(crate) fn tuple_exec(a: &mut requests::TupleExec) -> Result<(), SiftError> {
    let k = a.i32s[0];
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p);
    match k {
        0 => {
            a.u64s[0] = unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_clause_bind(
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                        p3.cast(),
                    ))
                })
            }?
        }
        1 => {
            a.u64s[0] = crate::plan::host::invoke::bool_ptr_ptr_ptr_ptr_ptr_bool_ptr(
                sift_agg_clause_make_exec as *mut PgNode,
                p0,
                p1,
                p2,
                p3,
                p4,
                u64::from(a.i32s[1] != 0),
                a.arg5,
            )?
        }
        2 => {
            a.u64s[0] = unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_clause_make_params(
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                        p3.cast(),
                        ptr::null_mut(),
                    ))
                })
            }?
        }
        3 | 4 => {
            let es = if k == 3 {
                a.arg0
            } else {
                let ex = fd_ptr(a.arg0, FD_SIFTAGGSPEC_EXEC);
                let ps = if !ex.is_null() {
                    fd_ptr(ex, FD_SIFTAGGEXEC_PS)
                } else {
                    ptr::null_mut::<PgNode>().cast()
                };
                if !ps.is_null() {
                    field_pointer(ps, FD_PLANSTATE_STATE)
                } else {
                    ptr::null_mut()
                }
            };
            let qc = if k == 3 {
                field_pointer(es, FD_ESTATE_ES_QUERY_CXT)
            } else {
                es
            };
            let pl = if !es.is_null() {
                field_pointer(es, FD_ESTATE_ES_PARAM_LIST_INFO)
            } else {
                ptr::null_mut()
            };
            *a = requests::TupleExec::default();
            [a.arg0, a.arg1] = [qc, pl];
        }
        6 => a.arg0 = prepare_qual(p0, p1)?,
        7 => {
            a.arg0 = unsafe {
                pg_try_call(|| (ExecPrepareExpr(p0.cast(), p1.cast())).cast::<sift_abi::PgNode>())
            }?
        }
        8 => a.u64s[0] = eval_qual(a.arg0, a.arg1)?,
        9 => {
            pg::eval_switch(a.arg0, a.arg1)?;
        }
        10 => {
            let sl = a.arg0;
            pg::clear_tuple(sl)?;
            let vals = fd_ptr(sl, FD_TUPLETABLESLOT_TTS_VALUES);
            let nulls = fd_ptr(sl, FD_TUPLETABLESLOT_TTS_ISNULL);
            if a.i32s[1] == 1 {
                unsafe {
                    core::ptr::write_unaligned(vals.cast::<u64>(), a.u64s[0]);
                    *nulls.cast::<bool>() = false;
                }
            }
            unsafe {
                core::ptr::write_unaligned(vals.cast::<u64>().add(a.i32s[1] as usize), a.u64s[1]);
                *nulls.cast::<bool>().add(a.i32s[1] as usize) = a.i32s[2] != 0;
            }
            let vs = unsafe {
                pg_try_call(|| (ExecStoreVirtualTuple(p0.cast())).cast::<sift_abi::PgNode>())
            }?;
            fd_set_ptr(a.arg1, FD_EXPRCONTEXT_ECXT_INNERTUPLE, vs);
        }
        5 => a.arg0 = pg::extra_slot(a.arg0, a.arg1)?,
        _ => {}
    }
    Ok(())
}
pub fn prepare_qual(expr: *mut PgNode, estate: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe {
        pg_try_call(|| (ExecPrepareQual(expr.cast(), estate.cast())).cast::<sift_abi::PgNode>())
    }
}
pub fn eval_qual(expr: *mut PgNode, context: *mut PgNode) -> Result<u64, SiftError> {
    pg::exec_qual(expr, context, ptr::null_mut())
}
