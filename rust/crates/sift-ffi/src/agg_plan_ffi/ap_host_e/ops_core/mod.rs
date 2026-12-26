//! Rust handlers for slimmed `agg_plan_pg_e.c` ops `400..=406`
//! (`recfn`, `unnest_exec`, `pg_exec`, `scope_exec`, `join_exec`).
#![cfg(feature = "host-pg")]

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op_raw, ap_q, fd_addr, fd_batch, fd_get, fd_set, list_q, mem_op, struct_size,
    tfn,
};

#[repr(C)]
pub(super) struct ScopeShow {
    a: *const c_void,
    b: *const c_void,
    c: *const c_void,
    d: i64,
    e: *const c_void,
}

use crate::agg_core::plan::pb::exports::sift_agg_json_exception_read;
use crate::agg_core::plan::pg_shells::sift_star_probe;
use crate::agg_core::plan::plan_fuse_show::sift_agg_scope_show;
use crate::agg_core::plan::plan_fuse_show::sift_agg_scope_show_scan;
use crate::agg_core::plan::qual_exports::sift_agg_qual_scankeys;
use crate::agg_core::plan::star_run_exports::sift_agg_star_attach;
use crate::agg_core::plan::star_run_exports::sift_agg_star_dim;
use crate::agg_core_b_ffi::pipe_exec::sift_agg_pipe_new;
use crate::agg_core_b_ffi::pipe_exec::sift_agg_pipe_run;
use crate::agg_core_b_ffi::pipe_exec::sift_agg_pipe_semi;
use crate::agg_plan_ffi::scope_route_host_rt::sift_agg_scope_router;
use crate::agg_pwt_ffi::par_scope::sift_agg_par_run;
use crate::agg_pwt_ffi::par_scope::sift_agg_scope_member_key;
use crate::agg1_exec_ffi::group_filter_derive::group_filter_invalidate;
use crate::r3_aex_ffi::group_cells::sift_agg_group_takes_cells;
use crate::r3_apv_ffi::core_a::datum::sift_agg_vec_datum;
use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_finish;
use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_free;
use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_new;
use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_next;
use crate::r3_apv_ffi::core_a::group_node::sift_agg_group_update;
use crate::r3_apv_ffi::core_a::misc::sift_agg_exec_begin;
use crate::r3_apv_ffi::core_a::misc::sift_agg_exec_reset;
use crate::r3_apv_ffi::s1_exports::sift_agg_clause_bind;
use crate::r3_apv_ffi::s1_exports::sift_agg_clause_make_exec;
use crate::r3_apv_ffi::s1_exports::sift_agg_clause_make_params;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_derive;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_eval;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_exec;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_item;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_of;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_open;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_plan_ok;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_renumber;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_vars;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_vec_type;
use crate::sys::crt::cachebudget_evict::sift_cache_tick;
use crate::sys::crt::host::runtime_ext::sift_mem_allocset_exact_create;

use crate::agg_plan_ffi::ap_pg_externs::CreateExecutorState;
use crate::agg_plan_ffi::ap_pg_externs::CreateStandaloneExprContext;
use crate::agg_plan_ffi::ap_pg_externs::ExecIndexEvalRuntimeKeys;
use crate::agg_plan_ffi::ap_pg_externs::ExecInitQual;
use crate::agg_plan_ffi::ap_pg_externs::ExecPrepareExpr;
use crate::agg_plan_ffi::ap_pg_externs::ScanKeyInit;
use crate::agg_plan_ffi::ap_pg_externs::getTypeInputInfo;
use crate::agg_plan_ffi::ap_pg_externs::index_endscan;
use crate::agg_plan_ffi::ap_pg_externs::index_getnext_slot;
use crate::agg_plan_ffi::ap_pg_externs::index_rescan;
use crate::agg_plan_ffi::ap_pg_externs::tuplestore_end;
use crate::agg_plan_ffi::ap_pg_externs::tuplestore_gettupleslot;
use crate::agg_plan_ffi::ap_pg_externs::tuplestore_tuple_count;
use crate::agg_pwt_ffi::pg_sys::CreateExprContext;
use crate::agg_pwt_ffi::pg_sys::CreateTemplateTupleDesc;
use crate::agg_pwt_ffi::pg_sys::ExecDropSingleTupleTableSlot;
use crate::agg_pwt_ffi::pg_sys::ExecInitExpr;
use crate::agg_pwt_ffi::pg_sys::ExecStoreMinimalTuple;
use crate::agg_pwt_ffi::pg_sys::ExplainPropertyBool;
use crate::agg_pwt_ffi::pg_sys::ExplainPropertyInteger;
use crate::agg_pwt_ffi::pg_sys::FreeExprContext;
use crate::agg_pwt_ffi::pg_sys::TupleDescInitEntry;
use crate::agg_pwt_ffi::pg_sys::TupleDescInitEntryCollation;
use crate::agg_pwt_ffi::pg_sys::fmgr_info;
use crate::agg_pwt_ffi::pg_sys::table_slot_create;

use crate::bm25::pg_b::pg_syms::ExecEndNode;
use crate::bm25::pg_b::pg_syms::tuplesort_begin_heap;
use crate::bm25::pg_b::pg_syms::tuplesort_end;
use crate::bm25::pg_b::pg_syms::tuplesort_gettupleslot;
use crate::bm25::pg_b::pg_syms::tuplesort_performsort;
use crate::bm25::pg_b::pg_syms::tuplesort_puttupleslot;
use crate::pg::externs::FreeExecutorState;

use crate::agg_pwt_ffi::pg_sys::ExplainPropertyUInteger;
use crate::r3_aex_ffi::two_ops::ExecStoreAllNullTuple;
use crate::r3_aex_ffi::two_ops_exec::ExecGetResultType;

unsafe extern "C" {
    fn sift_agg_pipe_cells(p: *mut c_void, vs: *const c_void, bs: *mut c_void, acc: *const c_void);
    fn sift_agg_pipe_gated(p: *mut c_void, gt: *const c_void, cb: *mut c_void, arg: *mut c_void);
    fn ExecPrepareQual(qs: *mut c_void, es: *mut c_void) -> *mut c_void;
    fn ExecInitNode(p: *mut c_void, es: *mut c_void, fl: c_int) -> *mut c_void;
    fn ExecReScan(ps: *mut c_void);
    fn ExecStoreVirtualTuple(sl: *mut c_void) -> *mut c_void;
    fn ExecFetchSlotMinimalTuple(sl: *mut c_void, sf: *mut bool) -> *mut c_void;
    fn sift_scope_changed(
        a: *mut c_void,
        n: c_int,
        st: *mut c_void,
        b: *mut c_void,
        cap: u32,
        c: *mut c_void,
        m: u32,
        d: *mut c_void,
        e: *mut c_void,
    ) -> u32;
    fn sift_scope_members(
        rel: *mut c_void,
        a: *mut c_void,
        b: *mut c_void,
        c: *mut c_void,
        d: *mut c_void,
        e: *mut c_void,
        m: c_int,
        n: *mut u32,
    ) -> *mut c_void;
    fn sift_scope_take(rel: *mut c_void, n: c_int, a: *mut c_void, b: *mut c_void) -> u32;
    fn sift_agg_group_update_cells(
        g: *mut c_void,
        a: *const c_void,
        b: *const c_void,
        c: *const c_void,
        d: *const c_void,
    );
    fn InstrEndLoop(ins: *mut c_void);
    fn planstate_tree_walker_impl(ps: *mut c_void, cb: *mut c_void, ctx: *mut c_void) -> bool;
    fn BlessTupleDesc(td: *mut c_void) -> *mut c_void;
    fn get_func_rettype(fnid: u32) -> u32;
    fn construct_empty_array(ty: u32) -> *mut c_void;
    fn pg_detoast_datum(d: *mut c_void) -> *mut c_void;
}

mod scope_join;
use scope_join::{op_405, op_406};

pub(super) fn op_400(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let f = a.p[0];
    match a.i[0] {
        0 => {
            let nf = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                struct_size(SZ_SIFTAGGRECFN),
                0,
                0,
            )?;
            let desc = u2p(tfn(
                311,
                CreateTemplateTupleDesc as *mut c_void,
                &[a.i[1] as u64],
            )?);
            fd_set(nf, FD_SIFTAGGRECFN_DESC, p2u(desc));
            a.p[0] = nf;
            a.p[1] = desc;
        }
        1 => {
            let desc = fd_get(f, FD_SIFTAGGRECFN_DESC);
            tfn(
                305,
                TupleDescInitEntry as *mut c_void,
                &[desc, a.i[1] as u64, p2u(a.p[1]), a.u[0], (-1i64) as u64, 0],
            )?;
            if a.u[1] != 0 {
                tfn(
                    306,
                    TupleDescInitEntryCollation as *mut c_void,
                    &[desc, a.i[1] as u64, a.u[1]],
                )?;
            }
        }
        2 => {
            let mut ti: u32 = 0;
            let vio = crate::agg_plan_ffi::ap_host::fd_addr(f, FD_SIFTAGGRECFN_VIO).cast::<u32>();
            let vin = unsafe {
                crate::agg_plan_ffi::ap_host::fd_addr(f, FD_SIFTAGGRECFN_VIN)
                    .cast::<u8>()
                    .add(a.i[1] as usize * struct_size(SZ_FMGRINFO) as usize)
            };
            tfn(
                343,
                getTypeInputInfo as *mut c_void,
                &[
                    a.u[0],
                    p2u((&mut ti as *mut u32).cast()),
                    p2u(unsafe { vio.add(a.i[1] as usize) }.cast()),
                ],
            )?;
            tfn(
                386,
                fmgr_info as *mut c_void,
                &[u64::from(ti), p2u(vin.cast())],
            )?;
        }
        3 => {
            let desc = fd_get(f, FD_SIFTAGGRECFN_DESC);
            crate::agg_plan_ffi::ap_inlines::sift_tupdesc_finalize(u2p(desc))?;
            tfn(21, BlessTupleDesc as *mut c_void, &[desc])?;
            if a.u[0] != 0 {
                let vfn = crate::agg_plan_ffi::ap_host::fd_addr(f, FD_SIFTAGGRECFN_VFN);
                tfn(386, fmgr_info as *mut c_void, &[a.u[0], p2u(vfn)])?;
                let rt = tfn(60, get_func_rettype as *mut c_void, &[a.u[0]])?;
                fd_set(f, FD_SIFTAGGRECFN_VTYPE, rt);
            }
            if a.i[1] != 0 {
                let ea = tfn(67, construct_empty_array as *mut c_void, &[25])?;
                fd_set(f, FD_SIFTAGGRECFN_EMPTY_PATH, ea);
            }
            let fl = crate::agg_plan_ffi::ap_host::fd_addr(f, FD_SIFTAGGRECFN_FLINFO);
            tfn(386, fmgr_info as *mut c_void, &[a.u[1], p2u(fl)])?;
            let ec = tfn(69, CreateStandaloneExprContext as *mut c_void, &[])?;
            let mut sa = SiftApArgs::default();
            sa.u[0] = 19;
            sa.p[0] = u2p(desc);
            sa.i[0] = 1;
            ap_op_raw(404, &mut sa)?;
            fd_set(f, FD_SIFTAGGRECFN_ECONTEXT, ec);
            fd_set(f, FD_SIFTAGGRECFN_SLOT, p2u(sa.p[0]));
        }
        13 => {
            let fa = crate::agg_plan_ffi::ap_host::fd_addr;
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
            unsafe { ptr::copy_nonoverlapping(ptrs.as_ptr(), a.p[1].cast::<*mut c_void>(), 23) };
        }
        12 => {
            let doc = u2p(tfn(21, pg_detoast_datum as *mut c_void, &[a.u[0]])?);
            let vsz = u32::from_ne_bytes(unsafe {
                [
                    *doc.cast::<u8>(),
                    *doc.cast::<u8>().add(1),
                    *doc.cast::<u8>().add(2),
                    *doc.cast::<u8>().add(3),
                ]
            }) >> 2;
            let mut val = [0u64; 3]; // SiftAggJsonValue: { text: *const, tlen: u32, value: u64 } -> value at [2]
            let vt = fd_get(f, FD_SIFTAGGRECFN_VTYPE);
            let ex = tfn(
                391,
                sift_agg_json_exception_read as *mut c_void,
                &[
                    vt,
                    1,
                    p2u(doc),
                    u64::from(vsz),
                    p2u(a.p[1]),
                    p2u(val.as_mut_ptr().cast()),
                ],
            )?;
            *a = SiftApArgs {
                u: [ex, val[2], 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        5 => {
            let sr = fd_get(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT);
            let cnt = if sr != 0 {
                tfn(62, tuplestore_tuple_count as *mut c_void, &[sr])?
            } else {
                0
            };
            *a = SiftApArgs {
                p: [
                    u2p(sr),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [cnt, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        6 => {
            let [sr, sl] = fd_batch(f, [FD_SIFTAGGRECFN_RSINFO_SETRESULT, FD_SIFTAGGRECFN_SLOT]);
            let ok =
                sr != 0 && tfn(307, tuplestore_gettupleslot as *mut c_void, &[sr, 1, 0, sl])? != 0;
            a.u[0] = u64::from(ok);
            if ok {
                let mut sa = SiftApArgs::default();
                sa.u[0] = 14;
                sa.p[0] = u2p(sl);
                sa.i[0] = 1;
                ap_op_raw(404, &mut sa)?;
                a.p[0] = sa.p[0];
                a.p[1] = sa.p[1];
            }
        }
        7 => {
            let [sr, ec] = fd_batch(
                f,
                [FD_SIFTAGGRECFN_RSINFO_SETRESULT, FD_SIFTAGGRECFN_ECONTEXT],
            );
            if sr != 0 {
                tfn(31, tuplestore_end as *mut c_void, &[sr])?;
            }
            fd_set(f, FD_SIFTAGGRECFN_RSINFO_SETRESULT, 0);
            crate::agg_plan_ffi::ap_inlines::reset_expr_context(u2p(ec))?;
        }
        8 => {
            let [ec, sl] = fd_batch(f, [FD_SIFTAGGRECFN_ECONTEXT, FD_SIFTAGGRECFN_SLOT]);
            tfn(260, FreeExprContext as *mut c_void, &[ec, 1])?;
            tfn(31, ExecDropSingleTupleTableSlot as *mut c_void, &[sl])?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn op_401_403(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let k = a.i[0];
    let [p0, p1, p2, p3, p4] = [
        p2u(a.p[0]),
        p2u(a.p[1]),
        p2u(a.p[2]),
        p2u(a.p[3]),
        p2u(a.p[4]),
    ];
    if op == 401 {
        match k {
            0 => a.u[0] = tfn(222, sift_agg_pgexpr_vec_type as *mut c_void, &[p0, p1])?,
            1 => {
                tfn(33, sift_agg_pgexpr_item as *mut c_void, &[p0, p1, p2])?;
            }
            2 => {
                a.p[0] = u2p(tfn(
                    178,
                    sift_agg_pgexpr_of as *mut c_void,
                    &[p0, p1, p2, p3, p4],
                )?)
            }
            3 => {
                a.p[0] = u2p(tfn(
                    301,
                    sift_agg_pgexpr_open as *mut c_void,
                    &[p0, p1, p2, a.i[1] as u64, p3],
                )?)
            }
            4 => {
                tfn(33, sift_agg_pgexpr_eval as *mut c_void, &[p0, p1, p2])?;
            }
            5 => {
                tfn(34, sift_agg_pgexpr_derive as *mut c_void, &[p0, p1, p2, p3])?;
            }
            6 => a.u[0] = tfn(1, sift_agg_pgexpr_plan_ok as *mut c_void, &[p0, p1])?,
            7 => a.u[0] = tfn(0, sift_agg_pgexpr_exec as *mut c_void, &[p0])?,
            8 => {
                a.u[0] = tfn(
                    303,
                    sift_agg_pgexpr_vars as *mut c_void,
                    &[p0, a.u[0], a.i[1] as u64, p1],
                )?
            }
            9 => {
                a.p[0] = u2p(tfn(
                    302,
                    sift_agg_pgexpr_renumber as *mut c_void,
                    &[p0, a.u[0], a.i[1] as u64, p1],
                )?)
            }
            _ => {
                if !a.p[2].is_null() {
                    let ec = u2p(fd_get(a.p[0], FD_SIFTAGGPGEXPR_ECONTEXT));
                    fd_set(ec, FD_EXPRCONTEXT_ECXT_PARAM_LIST_INFO, p2);
                }
                if a.u[0] != 0 {
                    fd_set(a.p[0], FD_SIFTAGGPGEXPR_RESTYPE, a.u[0]);
                }
                let nl = fd_addr(a.p[0], FD_SIFTAGGPGEXPR_ISNULL);
                let vl = fd_addr(a.p[0], FD_SIFTAGGPGEXPR_VALS);
                let nin = fd_get(a.p[0], FD_SIFTAGGPGEXPR_NIN);
                *a = SiftApArgs {
                    p: [
                        nl,
                        vl,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    i: [nin as i64, 0, 0, 0],
                    ..Default::default()
                };
            }
        }
        return Ok(true);
    }
    if op == 402 {
        match k {
            0 => {
                a.p[0] = u2p(tfn(
                    300,
                    sift_agg_pipe_new as *mut c_void,
                    &[p0, p1, p2, p3, a.i[1] as u64, p4],
                )?)
            }
            1 => {
                tfn(40, sift_agg_pipe_semi as *mut c_void, &[p0, a.i[1] as u64])?;
            }
            2 => {
                tfn(32, sift_agg_star_attach as *mut c_void, &[p0, p1])?;
            }
            3 => {
                tfn(33, sift_agg_pipe_run as *mut c_void, &[p0, p1, p2])?;
            }
            4 => {
                tfn(34, sift_agg_pipe_cells as *mut c_void, &[p0, p1, p2, p3])?;
            }
            5 => {
                tfn(34, sift_agg_pipe_gated as *mut c_void, &[p0, p1, p2, p3])?;
            }
            7 => {
                tfn(34, sift_agg_group_update as *mut c_void, &[p0, p1, p2, p3])?;
            }
            8 => {
                tfn(34, a.p[0], &[p1, p2, p3, p4])?;
            }
            9 => {
                a.p[0] = u2p(tfn(
                    26,
                    sift_agg_star_dim as *mut c_void,
                    &[p0, a.i[1] as u64],
                )?)
            }
            10 => {
                tfn(33, sift_star_probe as *mut c_void, &[p0, p1, p2])?;
            }
            _ => return Ok(false),
        }
        return Ok(true);
    }
    match k {
        0 => a.u[0] = tfn(149, sift_agg_clause_bind as *mut c_void, &[p0, p1, p2, p3])?,
        1 => {
            a.u[0] = tfn(
                304,
                sift_agg_clause_make_exec as *mut c_void,
                &[p0, p1, p2, p3, p4, u64::from(a.i[1] != 0), p2u(a.p[5])],
            )?
        }
        2 => {
            a.u[0] = tfn(
                151,
                sift_agg_clause_make_params as *mut c_void,
                &[p0, p1, p2, p3, 0],
            )?
        }
        3 | 4 => {
            let es = if k == 3 {
                a.p[0]
            } else {
                let ex = fd_get(a.p[0], FD_SIFTAGGSPEC_EXEC);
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
            *a = SiftApArgs {
                p: [
                    qc,
                    pl,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
        }
        6 => a.p[0] = u2p(tfn(22, ExecPrepareQual as *mut c_void, &[p0, p1])?),
        7 => a.p[0] = u2p(tfn(22, ExecPrepareExpr as *mut c_void, &[p0, p1])?),
        8 => {
            let mut ea = SiftApArgs::default();
            ea.u[0] = 7;
            ea.p[0] = a.p[0];
            ea.p[1] = a.p[1];
            ea.p[2] = u2p(fd_get(a.p[1], FD_EXPRCONTEXT_ECXT_SCANTUPLE));
            ap_op_raw(404, &mut ea)?;
            a.u[0] = ea.u[0];
        }
        9 => {
            let mut ea = SiftApArgs::default();
            ea.u[0] = 6;
            ea.p[0] = a.p[0];
            ea.p[1] = a.p[1];
            ap_op_raw(404, &mut ea)?;
        }
        10 => {
            let sl = a.p[0];
            let mut ca = SiftApArgs::default();
            ca.u[0] = 10;
            ca.p[0] = sl;
            ap_op_raw(404, &mut ca)?;
            let [vals, nulls] = fd_batch(
                sl,
                [FD_TUPLETABLESLOT_TTS_VALUES, FD_TUPLETABLESLOT_TTS_ISNULL],
            );
            if a.i[1] == 1 {
                unsafe {
                    *u2p(vals).cast::<u64>() = a.u[0];
                    *u2p(nulls).cast::<bool>() = false;
                }
            }
            unsafe {
                *u2p(vals).cast::<u64>().add(a.i[1] as usize) = a.u[1];
                *u2p(nulls).cast::<bool>().add(a.i[1] as usize) = a.i[2] != 0;
            }
            let vs = tfn(21, ExecStoreVirtualTuple as *mut c_void, &[p0])?;
            fd_set(a.p[1], FD_EXPRCONTEXT_ECXT_INNERTUPLE, vs);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn op_404(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let [p0, p1] = [p2u(a.p[0]), p2u(a.p[1])];
    match a.u[0] {
        0 => {
            a.p[0] = u2p(tfn(
                138,
                ExecInitNode as *mut c_void,
                &[p0, p1, a.i[0] as u64],
            )?)
        }
        1 => {
            tfn(31, ExecEndNode as *mut c_void, &[p0])?;
        }
        2 => {
            tfn(31, ExecReScan as *mut c_void, &[p0])?;
        }
        4 => a.p[0] = u2p(tfn(22, ExecInitExpr as *mut c_void, &[p0, p1])?),
        5 => a.p[0] = u2p(tfn(22, ExecInitQual as *mut c_void, &[p0, p1])?),
        8 => {
            tfn(
                309,
                ExecIndexEvalRuntimeKeys as *mut c_void,
                &[p0, p1, a.i[0] as u64],
            )?;
        }
        11 => a.p[0] = u2p(tfn(21, ExecStoreVirtualTuple as *mut c_void, &[p0])?),
        16 => crate::agg_plan_ffi::ap_inlines::pgstat_count_index_scan(a.p[0])?,
        18 => {
            let mut sf = false;
            let mt = u2p(tfn(
                22,
                ExecFetchSlotMinimalTuple as *mut c_void,
                &[p0, p2u((&mut sf as *mut bool).cast())],
            )?);
            a.p[0] = mt;
            // MinimalTupleData.t_len is first u32 field
            a.u[0] = u64::from(unsafe { *mt.cast::<u32>() });
        }
        20 => {
            tfn(31, ExecDropSingleTupleTableSlot as *mut c_void, &[p0])?;
        }
        21 => a.p[0] = u2p(tfn(21, ExecStoreAllNullTuple as *mut c_void, &[p0])?),
        22 => {
            tfn(24, ExecStoreMinimalTuple as *mut c_void, &[p0, p1, 0])?;
        }
        23 => {
            a.p[0] = u2p(tfn(
                311,
                CreateTemplateTupleDesc as *mut c_void,
                &[a.i[0] as u64],
            )?)
        }
        24 => {
            tfn(
                305,
                TupleDescInitEntry as *mut c_void,
                &[p0, a.i[0] as u64, 0, a.u[1], (-1i64) as u64, 0],
            )?;
        }
        25 => crate::agg_plan_ffi::ap_inlines::sift_tupdesc_finalize(a.p[0])?,
        26 => a.p[0] = u2p(tfn(69, CreateExecutorState as *mut c_void, &[])?),
        27 => {
            tfn(31, FreeExecutorState as *mut c_void, &[p0])?;
        }
        28 => a.p[0] = u2p(tfn(21, CreateExprContext as *mut c_void, &[p0])?),
        29 => crate::agg_plan_ffi::ap_inlines::reset_expr_context(a.p[0])?,
        30 => {
            let td = u2p(tfn(21, ExecGetResultType as *mut c_void, &[p0])?);
            a.u[0] = fd_get(td, FD_TUPLEDESCDATA_NATTS);
        }
        31 => a.p[0] = u2p(tfn(21, ExecGetResultType as *mut c_void, &[p0])?),
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        400 => op_400(a),
        401..=403 => op_401_403(op, a),
        404 => op_404(a),
        405 => op_405(a),
        406 => op_406(a),
        _ => Ok(false),
    }
}
