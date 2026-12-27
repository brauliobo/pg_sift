//! Rust handlers for slimmed `agg_plan_pg_executor.c` ops `400..=406`
//! (`recfn`, `unnest_exec`, `pg_exec`, `scope_exec`, `join_exec`).

use crate::hooks::sift_agg_group_update_cells;
use crate::hooks::sift_agg_pipe_cells;
use crate::hooks::sift_scope_members;
use crate::hooks::{sift_scope_changed, sift_scope_take};
use crate::plan::host::invoke;

use crate::plan::host::pg_leaf;
#[cfg(feature = "host-pg")]
pub mod scope_join;

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{fd_addr, fd_batch, fd_get, fd_set, struct_size};
use crate::plan::host::fields::*;

#[repr(C)]
#[derive(Debug)]
pub struct ScopeShow {
    a: *const c_void,
    b: *const c_void,
    c: *const c_void,
    d: i64,
    e: *const c_void,
}

use crate::hooks::cachebudget_evict_sift_cache_tick as sift_cache_tick;
use crate::hooks::group_filter_invalidate;
use crate::hooks::runtime_ext_sift_mem_allocset_exact_create as sift_mem_allocset_exact_create;
use crate::hooks::sift_agg_group_takes_cells;
use crate::hooks::sift_agg_par_run;
use crate::hooks::sift_agg_pipe_new;
use crate::hooks::sift_agg_pipe_run;
use crate::hooks::sift_agg_pipe_semi;
use crate::hooks::sift_agg_scope_member_key;
use crate::plan::bridge::shells::sift_star_probe;
use crate::plan::fuse::show::sift_agg_scope_show;
use crate::plan::fuse::show::sift_agg_scope_show_scan;
use crate::plan::group::node::sift_agg_group_finish;
use crate::plan::group::node::sift_agg_group_free;
use crate::plan::group::node::sift_agg_group_new;
use crate::plan::group::node::sift_agg_group_next;
use crate::plan::group::node::sift_agg_group_update;
use crate::plan::node::datum::vec_datum_res;
use crate::plan::node::misc::sift_agg_exec_begin;
use crate::plan::node::misc::sift_agg_exec_reset;
use crate::plan::pb::exports::part3::sift_agg_json_exception_read;
use crate::plan::qual::exports::sift_agg_qual_scankeys;
use crate::plan::s1::exports::sift_agg_clause_bind;
use crate::plan::s1::exports::sift_agg_clause_make_exec;
use crate::plan::s1::exports::sift_agg_clause_make_params;
use crate::plan::s1::exports::sift_agg_pgexpr_derive;
use crate::plan::s1::exports::sift_agg_pgexpr_eval;
use crate::plan::s1::exports::sift_agg_pgexpr_exec;
use crate::plan::s1::exports::sift_agg_pgexpr_item;
use crate::plan::s1::exports::sift_agg_pgexpr_of;
use crate::plan::s1::exports::sift_agg_pgexpr_open;
use crate::plan::s1::exports::sift_agg_pgexpr_plan_ok;
use crate::plan::s1::exports::sift_agg_pgexpr_renumber;
use crate::plan::s1::exports::sift_agg_pgexpr_vars;
use crate::plan::s1::exports::sift_agg_pgexpr_vec_type;
use crate::plan::scope::route_plan::sift_agg_scope_router;
use crate::plan::star::run_exports::sift_agg_star_attach;
use crate::plan::star::run_exports::sift_agg_star_dim;

use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::externs::ExecPrepareExpr;
use crate::plan::host::externs::ScanKeyInit;
use crate::plan::host::externs::getTypeInputInfo;
use crate::plan::host::externs::index_getnext_slot;
use crate::plan::host::externs::index_rescan;
use crate::plan::host::externs::tuplestore_tuple_count;
use crate::plan::node::direct::tuplestore_gettupleslot;
use sift_pg_agg_abi::externs::CreateTemplateTupleDesc;
use sift_pg_agg_abi::externs::ExecDropSingleTupleTableSlot;
use sift_pg_agg_abi::externs::ExecIndexEvalRuntimeKeys;
use sift_pg_agg_abi::externs::ExplainPropertyBool;
use sift_pg_agg_abi::externs::ExplainPropertyInteger;
use sift_pg_agg_abi::externs::FreeExprContext;
use sift_pg_agg_abi::externs::TupleDescInitEntry;
use sift_pg_agg_abi::externs::TupleDescInitEntryCollation;
use sift_pg_agg_abi::externs::fmgr_info;
use sift_pg_agg_abi::externs::index_endscan;
use sift_pg_agg_abi::externs::table_slot_create;
use sift_pg_agg_abi::externs::tuplestore_end;

use sift_pg_agg_abi::externs::tuplesort_begin_heap;
use sift_pg_agg_abi::externs::tuplesort_end;
use sift_pg_agg_abi::externs::tuplesort_gettupleslot;
use sift_pg_agg_abi::externs::tuplesort_performsort;
use sift_pg_agg_abi::externs::tuplesort_puttupleslot;

use sift_pg_agg_abi::externs::ExplainPropertyUInteger;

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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let f = a.arg0;
        let k = a.i32s[0];
        if !matches!(k, 4 | 9 | 11 | 12) {
            a.u64s[0] = u64::from(a.u32s[0]);
        }
        a.u64s[1] = u64::from(a.u32s[1]);
        match k {
            0 => {
                let nf = pg_leaf::alloc_zero(struct_size(SZ_SIFTAGGRECFN))?;
                let desc = u2p(invoke::call!(
                    CreateTemplateTupleDesc,
                    ptr_int,
                    a.i32s[1] as u64
                )?);
                fd_set(nf, FD_SIFTAGGRECFN_DESC, p2u(desc));
                a.arg0 = nf;
                a.arg1 = desc;
            }
            1 => {
                let desc = fd_get(f, FD_SIFTAGGRECFN_DESC);
                invoke::call!(
                    TupleDescInitEntry,
                    void_ptr_i16_ptr_u32_i32_int,
                    desc,
                    a.i32s[1] as u64,
                    p2u(a.arg1),
                    a.u64s[0],
                    (-1i64) as u64,
                    0
                )?;
                if a.u64s[1] != 0 {
                    invoke::call!(
                        TupleDescInitEntryCollation,
                        void_ptr_i16_u32,
                        desc,
                        a.i32s[1] as u64,
                        a.u64s[1]
                    )?;
                }
            }
            2 => {
                let mut ti: u32 = 0;
                let vio = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_VIO).cast::<u32>();
                let vin = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_VIN)
                    .cast::<u8>()
                    .add(a.i32s[1] as usize * struct_size(SZ_FMGRINFO) as usize);
                invoke::call!(
                    getTypeInputInfo,
                    void_u32_ptr_ptr,
                    a.u64s[0],
                    p2u(&raw mut ti),
                    p2u(vio.add(a.i32s[1] as usize))
                )?;
                invoke::call!(fmgr_info, void_u32_ptr, u64::from(ti), p2u(vin))?;
            }
            3 => {
                let desc = fd_get(f, FD_SIFTAGGRECFN_DESC);
                crate::plan::host::inlines::sift_tupdesc_finalize(u2p(desc).cast())?;
                invoke::call!(BlessTupleDesc, ptr_ptr, desc)?;
                if a.u64s[0] != 0 {
                    let vfn = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_VFN);
                    invoke::call!(fmgr_info, void_u32_ptr, a.u64s[0], p2u(vfn))?;
                    let rt = invoke::call!(get_func_rettype, u32_u32, a.u64s[0])?;
                    fd_set(f, FD_SIFTAGGRECFN_VTYPE, rt);
                }
                if a.i32s[1] != 0 {
                    let ea = invoke::call!(construct_empty_array, ptr_u32, 25)?;
                    fd_set(f, FD_SIFTAGGRECFN_EMPTY_PATH, ea);
                }
                let fl = crate::plan::host::client::fd_addr(f, FD_SIFTAGGRECFN_FLINFO);
                invoke::call!(fmgr_info, void_u32_ptr, a.u64s[1], p2u(fl))?;
                let ec = invoke::call!(CreateStandaloneExprContext, ptr)?;
                let sa = pg_leaf::single_slot(u2p(desc), 1)?;
                fd_set(f, FD_SIFTAGGRECFN_ECONTEXT, ec);
                fd_set(f, FD_SIFTAGGRECFN_SLOT, p2u(sa));
            }
            13 => {
                let fa = crate::plan::host::client::fd_addr;
                let ptrs: [*mut c_void; 23] = [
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
                    u2p(fd_get(f, FD_SIFTAGGRECFN_DESC)),
                ];
                ptr::copy_nonoverlapping(ptrs.as_ptr(), a.arg1.cast::<*mut c_void>(), 23);
            }
            12 => {
                let doc = u2p(invoke::call!(pg_detoast_datum, ptr_ptr, a.u64s[0])?);
                let vsz = u32::from_ne_bytes([
                    *doc.cast::<u8>(),
                    *doc.cast::<u8>().add(1),
                    *doc.cast::<u8>().add(2),
                    *doc.cast::<u8>().add(3),
                ]) >> 2;
                let mut val = [0u64; 3]; // SiftAggJsonValue: { text: *const, tlen: u32, value: u64 } -> value at [2]
                let vt = fd_get(f, FD_SIFTAGGRECFN_VTYPE);
                let ex = invoke::call!(
                    sift_agg_json_exception_read,
                    u32_u32_bool_ptr_u32_ptr_ptr,
                    vt,
                    1,
                    p2u(doc),
                    u64::from(vsz),
                    p2u(a.arg1),
                    p2u(val.as_mut_ptr())
                )?;
                *a = requests::RecordFunction::default();
                a.u32s[0] = ex as u32;
                a.u64s[0] = val[2];
            }
            5 => {
                let sr = fd_get(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT);
                let cnt = if sr != 0 {
                    invoke::call!(tuplestore_tuple_count, u64_ptr, sr)?
                } else {
                    0
                };
                *a = requests::RecordFunction::default();
                a.arg0 = u2p(sr);
                a.u64s[0] = cnt;
            }
            6 => {
                let [sr, sl] =
                    fd_batch(f, [FD_SIFTAGGRECFN_RSINFO_SETRESULT, FD_SIFTAGGRECFN_SLOT]);
                let ok = sr != 0
                    && invoke::call!(
                        tuplestore_gettupleslot,
                        bool_ptr_bool_bool_ptr,
                        sr,
                        1,
                        0,
                        sl
                    )? != 0;
                a.u64s[0] = u64::from(ok);
                if ok {
                    let sa = pg_leaf::slot_info(u2p(sl), 1)?;
                    a.arg0 = sa.values;
                    a.arg1 = sa.nulls;
                }
            }
            7 => {
                let [sr, ec] = fd_batch(
                    f,
                    [FD_SIFTAGGRECFN_RSINFO_SETRESULT, FD_SIFTAGGRECFN_ECONTEXT],
                );
                if sr != 0 {
                    invoke::call!(tuplestore_end, void_ptr, sr)?;
                }
                fd_set(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT, 0);
                crate::plan::host::inlines::reset_expr_context(u2p(ec))?;
            }
            8 => {
                let [ec, sl] = fd_batch(f, [FD_SIFTAGGRECFN_ECONTEXT, FD_SIFTAGGRECFN_SLOT]);
                invoke::call!(FreeExprContext, void_ptr_bool, ec, 1)?;
                invoke::call!(ExecDropSingleTupleTableSlot, void_ptr, sl)?;
            }
            4 => pg_leaf::record_open(f, a.u64s[0], a.arg1, i64::from(a.i32s[1]), a.arg2)?,
            9 => a.arg0 = pg_leaf::record_check(f, a.u64s[0], a.arg1)?,
            10 => {
                let v = pg_leaf::record_input(f, a.arg1, i64::from(a.i32s[1]))?;
                *a = requests::RecordFunction::default();
                a.u64s[..2].copy_from_slice(&[v.ok, v.value]);
                a.arg0 = v.error;
            }
            11 => {
                let v = pg_leaf::record_value(f, a.u64s[0])?;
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
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p2u(p));
    match k {
        0 => a.u64s[0] = invoke::call!(sift_agg_pgexpr_vec_type, u32_ptr_ptr, p0, p1)?,
        1 => {
            invoke::call!(sift_agg_pgexpr_item, void_ptr_ptr_ptr, p0, p1, p2)?;
        }
        2 => {
            a.arg0 = u2p(invoke::call!(
                sift_agg_pgexpr_of,
                ptr_ptr_ptr_ptr_ptr_ptr,
                p0,
                p1,
                p2,
                p3,
                p4
            )?)
        }
        3 => {
            a.arg0 = u2p(invoke::call!(
                sift_agg_pgexpr_open,
                ptr_ptr_ptr_ptr_int_ptr,
                p0,
                p1,
                p2,
                a.i32s[1] as u64,
                p3
            )?)
        }
        4 => {
            invoke::call!(sift_agg_pgexpr_eval, void_ptr_ptr_ptr, p0, p1, p2)?;
        }
        5 => {
            invoke::call!(sift_agg_pgexpr_derive, void_ptr_ptr_ptr_ptr, p0, p1, p2, p3)?;
        }
        6 => a.u64s[0] = invoke::call!(sift_agg_pgexpr_plan_ok, bool_ptr_ptr, p0, p1)?,
        7 => a.u64s[0] = invoke::call!(sift_agg_pgexpr_exec, bool_ptr, p0)?,
        8 => {
            a.u64s[0] = invoke::call!(
                sift_agg_pgexpr_vars,
                bool_ptr_u32_int_ptr,
                p0,
                a.u64s[0],
                a.i32s[1] as u64,
                p1
            )?
        }
        9 => {
            a.arg0 = u2p(invoke::call!(
                sift_agg_pgexpr_renumber,
                ptr_ptr_u32_int_ptr,
                p0,
                a.u64s[0],
                a.i32s[1] as u64,
                p1
            )?)
        }
        _ => {
            if !a.arg2.is_null() {
                let ec = u2p(fd_get(a.arg0, FD_SIFTAGGPGEXPR_ECONTEXT));
                fd_set(ec, FD_EXPRCONTEXT_ECXT_PARAM_LIST_INFO, p2);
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
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p2u(p));
    match k {
        0 => {
            a.arg0 = u2p(invoke::call!(
                sift_agg_pipe_new,
                ptr_ptr_ptr_ptr_ptr_int_ptr,
                p0,
                p1,
                p2,
                p3,
                a.i32s[1] as u64,
                p4
            )?)
        }
        1 => {
            invoke::call!(sift_agg_pipe_semi, void_ptr_u32, p0, a.i32s[1] as u64)?;
        }
        2 => {
            invoke::call!(sift_agg_star_attach, void_ptr_ptr, p0, p1)?;
        }
        3 => {
            invoke::call!(sift_agg_pipe_run, void_ptr_ptr_ptr, p0, p1, p2)?;
        }
        4 => {
            invoke::call!(sift_agg_pipe_cells, void_ptr_ptr_ptr_ptr, p0, p1, p2, p3)?;
        }
        5 => {
            invoke::call!(sift_agg_pipe_gated, void_ptr_ptr_ptr_ptr, p0, p1, p2, p3)?;
        }
        7 => {
            invoke::call!(sift_agg_group_update, void_ptr_ptr_ptr_ptr, p0, p1, p2, p3)?;
        }
        8 => {
            invoke::void_ptr_ptr_ptr_ptr(a.arg0, p1, p2, p3, p4)?;
        }
        9 => {
            a.arg0 = u2p(invoke::call!(
                sift_agg_star_dim,
                ptr_ptr_int,
                p0,
                a.i32s[1] as u64
            )?)
        }
        10 => {
            invoke::call!(sift_star_probe, u32_ptr_ptr_ptr, p0, p1, p2)?;
        }
        6 => a.arg0 = pg_leaf::pipe_filter(a.arg0, a.arg1, a.arg2)?,
        11 => {
            // SAFETY: returns the static PostgreSQL error reader.
            a.arg0 = unsafe { pg_leaf::sift_ap_raise_reader() };
        }
        12 => pg_leaf::raise_error(a.arg0)?,
        13 => a.arg0 = pg_leaf::own(a.arg0, a.arg1, a.arg2)?,
        14 => {
            pg_leaf::drop_owned(a.arg0)?;
        }
        _ => {}
    }
    Ok(())
}
pub(crate) fn tuple_exec(a: &mut requests::TupleExec) -> Result<(), SiftError> {
    let k = a.i32s[0];
    let [p0, p1, p2, p3, p4] = [a.arg0, a.arg1, a.arg2, a.arg3, a.arg4].map(|p| p2u(p));
    match k {
        0 => a.u64s[0] = invoke::call!(sift_agg_clause_bind, bool_ptr_ptr_ptr_ptr, p0, p1, p2, p3)?,
        1 => {
            a.u64s[0] = invoke::call!(
                sift_agg_clause_make_exec,
                bool_ptr_ptr_ptr_ptr_ptr_bool_ptr,
                p0,
                p1,
                p2,
                p3,
                p4,
                u64::from(a.i32s[1] != 0),
                p2u(a.arg5)
            )?
        }
        2 => {
            a.u64s[0] = invoke::call!(
                sift_agg_clause_make_params,
                bool_ptr_ptr_ptr_ptr_ptr,
                p0,
                p1,
                p2,
                p3,
                0
            )?
        }
        3 | 4 => {
            let es = if k == 3 {
                a.arg0
            } else {
                let ex = fd_get(a.arg0, FD_SIFTAGGSPEC_EXEC);
                let ps = if ex != 0 {
                    fd_get(u2p(ex), FD_SIFTAGGEXEC_PS)
                } else {
                    0
                };
                if ps != 0 {
                    u2p(fd_get(u2p(ps), FD_PLANSTATE_STATE))
                } else {
                    ptr::null_mut()
                }
            };
            let qc = if k == 3 {
                u2p(fd_get(es, FD_ESTATE_ES_QUERY_CXT))
            } else {
                es
            };
            let pl = if !es.is_null() {
                u2p(fd_get(es, FD_ESTATE_ES_PARAM_LIST_INFO))
            } else {
                ptr::null_mut()
            };
            *a = requests::TupleExec::default();
            [a.arg0, a.arg1] = [qc, pl];
        }
        6 => a.arg0 = u2p(prepare_qual(p0, p1)?),
        7 => a.arg0 = u2p(invoke::call!(ExecPrepareExpr, ptr_ptr_ptr, p0, p1)?),
        8 => a.u64s[0] = eval_qual(a.arg0, a.arg1)?,
        9 => {
            pg_leaf::eval_switch(a.arg0, a.arg1)?;
        }
        10 => {
            let sl = a.arg0;
            pg_leaf::clear_tuple(sl)?;
            let [vals, nulls] = fd_batch(
                sl,
                [FD_TUPLETABLESLOT_TTS_VALUES, FD_TUPLETABLESLOT_TTS_ISNULL],
            );
            if a.i32s[1] == 1 {
                unsafe {
                    *u2p(vals).cast::<u64>() = a.u64s[0];
                    *u2p(nulls).cast::<bool>() = false;
                }
            }
            unsafe {
                *u2p(vals).cast::<u64>().add(a.i32s[1] as usize) = a.u64s[1];
                *u2p(nulls).cast::<bool>().add(a.i32s[1] as usize) = a.i32s[2] != 0;
            }
            let vs = invoke::call!(ExecStoreVirtualTuple, ptr_ptr, p0)?;
            fd_set(a.arg1, FD_EXPRCONTEXT_ECXT_INNERTUPLE, vs);
        }
        5 => a.arg0 = pg_leaf::extra_slot(a.arg0, a.arg1)?,
        _ => {}
    }
    Ok(())
}

pub fn prepare_qual(expr: u64, estate: u64) -> Result<u64, SiftError> {
    invoke::call!(ExecPrepareQual, ptr_ptr_ptr, expr, estate)
}
pub fn eval_qual(expr: *mut c_void, context: *mut c_void) -> Result<u64, SiftError> {
    pg_leaf::exec_qual(expr, context, core::ptr::null_mut())
}
