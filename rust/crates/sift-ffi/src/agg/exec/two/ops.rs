//! Direct Rust-to-Rust and `c_try`-guarded PG-exported implementations of
//! `sift_tgv_two_op` plan & light exec sub-ops, reducing `src/host_pg/agg_exec_pg_e.c`.

use crate::agg::exec::abi::entry::{
    sift_two_fold_cell, sift_two_fold_finish, sift_two_hash_new, sift_two_hash_next,
    sift_two_hash_probe, sift_two_hash_put_cell,
};
use crate::agg::plan::pb::exports::part2::sift_agg_two_dim_cost;
use crate::agg::plan::pb::exports::part2::sift_agg_two_shared_savings;
use crate::agg_core::plan::pb::exports::sift_agg_plan_base_relids;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::exec::abi::pg_leaves::c_try;
use crate::agg::exec::abi::pg_sys::{
    ExecDropSingleTupleTableSlot, add_path, copyObjectImpl, exprCollation, exprType, exprTypmod,
    get_commutator, get_opcode, get_ordering_op_properties, getBaseType, lappend_int, list_member,
    make_pathkeys_for_sortclauses, pull_var_clause,
};
use crate::agg::exec::abi::spec::CSiftAggSpec;
use crate::agg::exec::two::abi::CTwoPlan;
use crate::agg::exec::two::compile::AGG_REFUSE_TWO_ARMS;
use crate::agg_core::plan::consts::OUTER_VAR;
use crate::agg_plan_pl_rest_ffi::host::{
    sift_agg_group_exprs_of, sift_agg_group_spill_cost, sift_agg_kind_takes,
};
use crate::bm25::pg_b::pg_syms::{
    add_column_to_pathtarget, create_empty_pathtarget, get_opfamily_proc, lappend_oid,
    makeTargetEntry, set_pathtarget_cost_width,
};
use crate::f2::preagg::api::spec_build::bms_del_member;
use crate::table::f2::leaf::list_free;
use crate::tgv_host::CTgvIo;
use crate::unnest_pg::abi::{
    PVC_INCLUDE_AGGREGATES, PVC_RECURSE_AGGREGATES, PVC_RECURSE_PLACEHOLDERS,
    PVC_RECURSE_WINDOWFUNCS,
};
use crate::{
    agg::exec::{
        abi::externs::{sift_agg_arm_priced, sift_agg_arm_refused_by, sift_agg_refuse},
        vexpr::host::sift_agg_col_order_ok,
    },
    ile::util::sift_agg_force_price,
    r3_apv_ffi::core_a::{
        group_node::{sift_agg_group_finish, sift_agg_group_free},
        ht_pg::sift_genkey_supported,
    },
    sys::crt::host::store_host::sift_store_ops_for_oid,
};

unsafe extern "C" {
    pub(crate) fn ExecStoreAllNullTuple(slot: *mut c_void) -> *mut c_void;
    pub(crate) fn get_collation_isdeterministic(collid: u32) -> bool;
    pub(crate) fn func_parallel(funcid: u32) -> core::ffi::c_char;
    fn get_op_hash_functions(opno: u32, lhs: *mut u32, rhs: *mut u32) -> bool;
    fn create_subqueryscan_path(
        root: *mut c_void,
        rel: *mut c_void,
        subpath: *mut c_void,
        trivial_pathtarget: bool,
        pathkeys: *mut c_void,
        req_outer: *mut c_void,
    ) -> *mut c_void;
    fn makeInteger(i: c_int) -> *mut c_void;
    fn list_make5_impl(
        t: c_int,
        d1: *mut c_void,
        d2: *mut c_void,
        d3: *mut c_void,
        d4: *mut c_void,
        d5: *mut c_void,
    ) -> *mut c_void;
    static sift_agg_two_path_methods: c_void;
}

#[repr(C)]
struct CPathCostHead {
    _tag: c_int,
    _pathtype: c_int,
    _parent: *mut c_void,
    _pathtarget: *mut c_void,
    _param_info: *mut c_void,
    _parallel_aware: bool,
    _parallel_safe: bool,
    _parallel_workers: c_int,
    rows: f64,
    _disabled_nodes: c_int,
    startup_cost: f64,
    total_cost: f64,
}

const ARM_NAME_TWO_LEVEL: *const c_char = c"two-level".as_ptr();
const SIFT_AGG_FUNC_SIZE: u64 = 132;
const PROPARALLEL_SAFE: c_char = b's' as c_char;

#[inline]
unsafe fn preagg_read_cost(
    is: &CSiftAggSpec,
    rows: f64,
    share: f64,
    oid: &mut u32,
) -> Result<f64, SiftError> {
    unsafe {
        let ops = c_try(|| sift_store_ops_for_oid(is.relid, is.is_table))?
            .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
        if !ops.is_null() && !(*ops).preagg.is_null() {
            let fp = (*(*ops).preagg).stored_read_cost;
            if !fp.is_null() {
                let f: unsafe extern "C" fn(*const CSiftAggSpec, f64, f64, *mut u32) -> f64 =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(fp);
                return c_try(|| f(is, rows, share, oid));
            }
        }
        Ok(0.0)
    }
}

#[inline]
unsafe fn preagg_share(is: &CSiftAggSpec) -> Result<f64, SiftError> {
    unsafe {
        let ops = c_try(|| sift_store_ops_for_oid(is.relid, is.is_table))?
            .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
        if !ops.is_null() && !(*ops).preagg.is_null() {
            let fp = (*(*ops).preagg).stored_share;
            if !fp.is_null() {
                let f: unsafe extern "C" fn(*const CSiftAggSpec) -> f64 =
                    crate::agg::exec::abi::pg_leaves::fn_ptr(fp);
                return c_try(|| f(is));
            }
        }
        Ok(0.0)
    }
}

pub(crate) unsafe fn try_two_direct(
    op: u32,
    io: &mut CTgvIo,
    eb: *mut SiftErrBuf,
) -> Option<Result<(), SiftStatus>> {
    let s = io.i[0];
    let is_exec_split = matches!(
        (op, s),
        (6, 9)
            | (6, 18)
            | (6, 19)
            | (6, 20)
            | (6, 21)
            | (6, 23)
            | (6, 24)
            | (6, 25)
            | (6, 26)
            | (6, 27)
            | (6, 28)
            | (6, 29)
            | (6, 30)
            | (6, 31)
            | (7, 0)
            | (7, 1)
            | (9, 7)
            | (9, 14)
            | (9, 15)
            | (10, 9)
            | (11, 0)
            | (11, 1)
            | (11, 2)
            | (11, 3)
            | (11, 4)
            | (12, 2)
            | (12, 3)
            | (12, 5)
            | (12, 7)
            | (12, 8)
            | (12, 9)
    );
    let is_local = matches!(
        (op, s),
        (1, 5)
            | (1, 6)
            | (1, 10)
            | (2, 2)
            | (3, 1)
            | (3, 2)
            | (3, 5)
            | (3, 8)
            | (3, 11)
            | (3, 14)
            | (4, 0)
            | (4, 1)
            | (4, 2)
            | (4, 4)
            | (4, 5)
            | (4, 6)
            | (5, 4)
            | (5, 5)
            | (5, 17)
            | (5, 21)
            | (5, 27)
            | (5, 33)
            | (6, 1)
            | (6, 3)
            | (6, 5)
            | (6, 7)
            | (6, 8)
            | (6, 11)
            | (6, 12)
            | (6, 13)
            | (6, 14)
            | (6, 15)
            | (6, 16)
            | (8, 0)
            | (8, 1)
            | (8, 2)
            | (8, 3)
            | (8, 4)
            | (10, 0)
            | (10, 4)
            | (10, 6)
            | (10, 7)
            | (10, 8)
            | (10, 10)
            | (10, 11)
            | (10, 12)
            | (10, 13)
            | (10, 14)
            | (10, 15)
            | (10, 16)
            | (10, 17)
    );
    if !is_exec_split && !is_local {
        return None;
    }
    let res = if is_exec_split {
        unsafe { crate::agg::exec::two::ops_exec::run_two_exec_direct(op, s, io, eb) }
    } else {
        unsafe { run_two_plan_direct(op, s, io) }
    };
    match res {
        Ok(()) => Some(Ok(())),
        Err(e) => Some(Err(unsafe { crate::guard::run_ffi(eb, || Err(e)) })),
    }
}

unsafe fn run_two_plan_direct(op: u32, s: i64, io: &mut CTgvIo) -> Result<(), SiftError> {
    unsafe {
        match (op, s) {
            (1, 5) => io.p[0] = c_try(|| lappend_int(io.p[0], io.i[1] as c_int))?,
            (1, 6) => io.p[0] = c_try(|| lappend_oid(io.p[0], io.u[0] as u32))?,
            (1, 10) => io.b[0] = c_try(|| list_member(io.p[0], io.p[1]))?,
            (2, 2) => io.p[0] = c_try(|| bms_del_member(io.p[0], io.i[1] as c_int))?,
            (3, 1) => io.p[1] = c_try(|| copyObjectImpl(io.p[0]))?,
            (3, 2) => {
                let et = c_try(|| exprType(io.p[0]))?;
                let bt = c_try(|| getBaseType(et))?;
                let co = c_try(|| exprCollation(io.p[0]))?;
                let tm = c_try(|| exprTypmod(io.p[0]))?;
                io.u[0] = u64::from(et);
                io.u[1] = u64::from(bt);
                io.u[2] = u64::from(co);
                io.i[1] = i64::from(tm);
            }
            (3, 5) => {
                io.p[1] = c_try(|| {
                    pull_var_clause(
                        io.p[0],
                        PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS,
                    )
                })?;
            }
            (3, 8) => {
                io.b[0] = !c_try(|| pull_var_clause(io.p[0], PVC_RECURSE_PLACEHOLDERS))?.is_null();
            }
            (3, 11) => {
                io.p[1] = c_try(|| {
                    pull_var_clause(io.p[0], PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS)
                })?;
            }
            (3, 14) => {
                use crate::agg::exec::abi::pg_leaves::{list_len, list_nth_ptr, node_fields};
                unsafe extern "C" {
                    fn contain_agg_clause(clause: *mut c_void) -> bool;
                    fn contain_window_function(clause: *mut c_void) -> bool;
                }
                let e = io.p[1];
                let sp = &*io.p[0].cast::<CSiftAggSpec>();
                let k = io.i[1] as c_int;
                let has_bin = (0..(sp.nbins as usize)).any(|b| sp.bin[b].key == k);
                let mut ok = !e.is_null() && !has_bin;
                if ok {
                    let vars = c_try(|| {
                        pull_var_clause(
                            e,
                            PVC_RECURSE_AGGREGATES
                                | PVC_RECURSE_WINDOWFUNCS
                                | PVC_RECURSE_PLACEHOLDERS,
                        )
                    })?;
                    ok = !vars.is_null();
                    for i in 0..list_len(vars) {
                        let f = node_fields(0, list_nth_ptr(vars, i))?;
                        if f[0] != u64::from(OUTER_VAR) || f[2] != 0 || (f[1] as i64) < 1 {
                            ok = false;
                        }
                    }
                    c_try(|| list_free(vars))?;
                    ok = ok
                        && !c_try(|| contain_agg_clause(e))?
                        && !c_try(|| contain_window_function(e))?
                        && c_try(|| crate::ile_ffi::safety_pred::agg_node_quiet(e))?;
                }
                io.b[0] = ok;
            }
            (4, 0) => io.u[0] = u64::from(c_try(|| get_commutator(io.u[0] as u32))?),
            (4, 1) => {
                let opno = io.u[0] as u32;
                let fn_oid = c_try(|| get_opcode(opno))?;
                let mut l = 0u32;
                let mut r = 0u32;
                io.b[0] = fn_oid != 0
                    && c_try(|| func_parallel(fn_oid))? == PROPARALLEL_SAFE
                    && c_try(|| get_op_hash_functions(opno, &raw mut l, &raw mut r))?
                    && c_try(|| func_parallel(l))? == PROPARALLEL_SAFE
                    && c_try(|| func_parallel(r))? == PROPARALLEL_SAFE;
            }
            (4, 2) => {
                let opno = io.u[0] as u32;
                let fn_oid = c_try(|| get_opcode(opno))?;
                let (mut opf, mut opc, mut ct) = (0u32, 0u32, 0i16);
                let mut ok = fn_oid != 0
                    && c_try(|| func_parallel(fn_oid))? == PROPARALLEL_SAFE
                    && c_try(|| {
                        get_ordering_op_properties(opno, &raw mut opf, &raw mut opc, &raw mut ct)
                    })?;
                if ok {
                    let cmp = c_try(|| get_opfamily_proc(opf, opc, opc, 1))?;
                    let sup = c_try(|| get_opfamily_proc(opf, opc, opc, 2))?;
                    ok = cmp != 0
                        && c_try(|| func_parallel(cmp))? == PROPARALLEL_SAFE
                        && (sup == 0 || c_try(|| func_parallel(sup))? == PROPARALLEL_SAFE);
                }
                io.b[0] = ok;
            }
            (4, 4) => io.b[0] = c_try(|| get_collation_isdeterministic(io.u[0] as u32))?,
            (4, 5) => {
                io.b[0] = crate::agg::exec::vexpr::host::sift_text_bytes_equal(io.u[0] as u32);
            }
            (4, 6) => {
                io.b[0] = crate::r3_apv_ffi::core_a::datum::sift_agg_type_native(io.u[0] as u32);
            }
            (5, 4) => {
                use crate::agg::exec::abi::pg_leaves::{list_len, node_fields, u64_p};
                let dr = io.p[1];
                let mut ca = crate::r3_apv_ffi::core_a::CoreAArgs::default();
                ca.p[0] = io.p[0];
                ca.p[4] = dr;
                crate::r3_apv_ffi::core_a::ca_op(32, &mut ca)?;
                let dp = ca.p[2];
                let lat = node_fields(18, dr)?[3];
                io.p[2] = c_try(|| sift_agg_plan_base_relids(io.p[0], dr))?;
                io.p[3] = dp;
                let ok = !dp.is_null() && lat == 0 && node_fields(15, dp)?[3] == 0;
                io.b[0] = ok;
                if ok {
                    let f15 = node_fields(15, dp)?;
                    let f16 = node_fields(16, dp)?;
                    io.f[0] = f64::from_bits(f15[5]);
                    io.i[1] = f16[1] as i64;
                    io.i[2] = i64::from(list_len(u64_p(f16[2])));
                }
            }
            (5, 5) => io.f[0] = crate::plan_pg_ffi::sift_hash_budget() as f64,
            (5, 17) => {
                let p0 = &*io.p[0].cast::<CPathCostHead>();
                io.f[0] = p0.rows;
                io.f[1] = p0.total_cost;
                let (t, r) = if !io.p[1].is_null() {
                    let cp = &*io.p[1].cast::<CPathCostHead>();
                    (cp.total_cost, cp.rows)
                } else {
                    (0.0, 0.0)
                };
                io.u[0] = t.to_bits();
                io.u[1] = r.to_bits();
            }
            (5, 21) => {
                use crate::agg::exec::abi::pg_leaves::{
                    list_len, list_nth_ptr, node_fields, u64_p,
                };
                let ptl = u64_p::<c_void>(node_fields(21, io.p[3])?[1]);
                let trivial = list_len(ptl) == io.i[1] as c_int;
                let sp = c_try(|| {
                    create_subqueryscan_path(
                        io.p[0],
                        io.p[1],
                        io.p[2],
                        trivial,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                })?;
                let pt = c_try(|| create_empty_pathtarget())?;
                for i in 0..list_len(io.p[4]) {
                    let v = list_nth_ptr(io.p[4], i);
                    c_try(|| add_column_to_pathtarget(pt, v, 0))?;
                }
                c_try(|| set_pathtarget_cost_width(io.p[0], pt))?;
                let sp_h = &mut *sp.cast::<CPathCostHead>();
                sp_h._pathtarget = pt;
                sp_h.rows = (*io.p[2].cast::<CPathCostHead>()).rows;
                io.p[5] = sp;
            }
            (5, 27) => {
                use crate::agg::exec::abi::pg_leaves::{
                    list_len, list_nth_ptr, node_fields, u64_p,
                };
                let pgc = u64_p::<c_void>(node_fields(21, io.p[0])?[0]);
                io.i[1] = -1;
                for idx in 0..list_len(pgc) {
                    let sgc = list_nth_ptr(pgc, idx);
                    let mut ca = crate::r3_apv_ffi::core_a::CoreAArgs::default();
                    ca.w[0] = 3;
                    ca.p[1] = sgc;
                    crate::r3_apv_ffi::core_a::ca_op(32, &mut ca)?;
                    if u64::from(ca.w[2]) == io.u[0] {
                        io.i[1] = i64::from(idx);
                        break;
                    }
                }
            }
            (5, 33) => {
                use crate::agg::exec::abi::pg_leaves::{
                    list_len, list_nth_ptr, node_fields, u64_p,
                };
                c_try(|| {
                    crate::agg_plan_pl_rest_ffi::path_build::sift_agg_price_distinct_sorts(
                        io.p[0], io.p[1],
                    );
                })?;
                let pl = u64_p::<c_void>(node_fields(18, io.p[1])?[2]);
                let mut c = -1.0f64;
                let mut g = 1.0f64;
                for idx in 0..list_len(pl) {
                    let p = &*list_nth_ptr(pl, idx).cast::<CPathCostHead>();
                    if c < 0.0 || p.total_cost < c {
                        c = p.total_cost;
                        g = p.rows;
                    }
                }
                io.f[0] = c;
                io.f[1] = g;
            }
            (6, 1) => {
                c_try(|| sift_two_fold_cell(io.p[0].cast(), io.p[1], io.p[2]))?;
            }
            (6, 3) => c_try(|| ExecDropSingleTupleTableSlot(io.p[0]))?,
            (6, 5) => c_try(|| sift_two_hash_put_cell(io.p[0].cast(), io.p[1]))?,
            (6, 7) => c_try(|| sift_two_hash_probe(io.p[0].cast(), io.p[1]))?,
            (6, 8) => io.p[1] = c_try(|| sift_two_hash_next(io.p[0].cast()))?,
            (6, 11) => {
                io.p[4] = c_try(|| {
                    sift_two_hash_new(io.p[0], io.p[1], io.p[2], io.p[3].cast(), io.b[0])
                })?
                .cast();
            }
            (6, 12) => {
                io.p[5] = c_try(|| {
                    crate::agg::exec::two::direct::sift_two_fold_new(
                        io.p[0].cast(),
                        io.p[1],
                        io.p[2],
                        io.p[3].cast(),
                        io.p[4],
                    )
                })?
                .cast();
            }
            (6, 13) => {
                let _ = c_try(|| ExecStoreAllNullTuple(io.p[0]))?;
            }
            (6, 14) => io.p[1] = c_try(|| sift_two_fold_finish(io.p[0].cast()))?,
            (6, 15) => c_try(|| sift_agg_group_free(io.p[0].cast()))?,
            (6, 16) => c_try(|| sift_agg_group_finish(io.p[0].cast()))?,
            (8, 0) => {
                use crate::agg::exec::abi::pg_leaves::{
                    fast, list_nth_ptr, node_fields, p_u64, u64_p,
                };
                use crate::{
                    agg_plan_pl_rest_ffi::plan_core::sift_agg_group_methods,
                    ile::host_spec::sift_agg_spec_unpack,
                };
                let mut p = io.p[0];
                if !p.is_null() && fast(10, p_u64(p), 0, 0) == 16 {
                    p = u64_p(node_fields(16, p)?[3]);
                }
                if !p.is_null() && fast(10, p_u64(p), 0, 0) == 17 {
                    p = u64_p(node_fields(16, p)?[3]);
                }
                let is_cp = !p.is_null() && fast(10, p_u64(p), 0, 0) == 15;
                let (methods, cpriv) = if is_cp {
                    let f = node_fields(16, p)?;
                    (u64_p::<c_void>(f[3]), u64_p::<c_void>(f[5]))
                } else {
                    (ptr::null_mut(), ptr::null_mut())
                };
                if !is_cp || methods.cast_const() != sift_agg_group_methods() || cpriv.is_null() {
                    io.u[0] = 0; // TWO_ARM_PG
                } else {
                    io.p[1] = p;
                    if !io.b[0] {
                        io.u[0] = 3; // TWO_ARM_RAW
                    } else {
                        let is = c_try(|| {
                            sift_agg_spec_unpack(list_nth_ptr(cpriv, 0), ptr::null_mut())
                        })?;
                        let is_r = &*is;
                        let ops = c_try(|| sift_store_ops_for_oid(is_r.relid, is_r.is_table))?
                            .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
                        io.p[2] = is.cast();
                        let scope_ok = !is_r.route.is_null()
                            && !is_r.ext.is_null()
                            && (*is_r.ext).unnest
                            && !ops.is_null()
                            && !(*ops).jsonb.is_null()
                            && !(*(*ops).jsonb).two_scope_level.is_null()
                            && !(*(*ops).jsonb).two_scope_eligible.is_null()
                            && {
                                let rt = &*is_r
                                    .route
                                    .cast::<crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute>(
                                );
                                if !rt.keys.is_null() && rt.summary_oid != 0 {
                                    let f: unsafe extern "C" fn(*const CSiftAggSpec) -> bool =
                                        crate::agg::exec::abi::pg_leaves::fn_ptr(
                                            (*(*ops).jsonb).two_scope_eligible,
                                        );
                                    c_try(|| f(is))?
                                } else {
                                    false
                                }
                            };
                        let stored_ok = if scope_ok {
                            false
                        } else if is_r.derived_list_preagg != 0 || is_r.derived_preagg != 0 {
                            true
                        } else if !is_r.ext.is_null()
                            && (*is_r.ext).unnest
                            && !ops.is_null()
                            && !(*ops).preagg.is_null()
                            && !(*(*ops).preagg).keeps_cubes.is_null()
                        {
                            let f: unsafe extern "C" fn(u32, bool) -> bool =
                                crate::agg::exec::abi::pg_leaves::fn_ptr(
                                    (*(*ops).preagg).keeps_cubes,
                                );
                            c_try(|| f(is_r.relid, is_r.is_table))?
                        } else {
                            false
                        };
                        io.u[0] = if scope_ok {
                            1 // TWO_ARM_SCOPE
                        } else if stored_ok {
                            2 // TWO_ARM_STORED
                        } else {
                            3 // TWO_ARM_RAW
                        };
                    }
                }
            }
            (8, 1) => {
                let is = &*io.p[0].cast::<CSiftAggSpec>();
                let ops = c_try(|| sift_store_ops_for_oid(is.relid, is.is_table))?
                    .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
                let mut oid = 0u32;
                let sh = if !ops.is_null() && !(*ops).preagg.is_null() {
                    let fp = (*(*ops).preagg).stored_share;
                    if !fp.is_null() {
                        let f: unsafe extern "C" fn(*const CSiftAggSpec) -> f64 =
                            crate::agg::exec::abi::pg_leaves::fn_ptr(fp);
                        c_try(|| f(is))?
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                let rc = if sh > 0.0 && !ops.is_null() && !(*ops).preagg.is_null() {
                    let fp = (*(*ops).preagg).stored_read_cost;
                    if !fp.is_null() {
                        let f: unsafe extern "C" fn(
                            *const CSiftAggSpec,
                            f64,
                            f64,
                            *mut u32,
                        ) -> f64 = crate::agg::exec::abi::pg_leaves::fn_ptr(fp);
                        c_try(|| f(is, io.f[0], sh, &raw mut oid))?
                    } else {
                        0.0
                    }
                } else {
                    0.0
                };
                io.f[0] = sh;
                io.f[1] = rc;
                io.u[0] = u64::from(oid);
            }
            (8, 2) => {
                let is = &*io.p[0].cast::<CSiftAggSpec>();
                let elig = is.derived_list_preagg != 0
                    || is.derived_preagg != 0
                    || (!is.ext.is_null() && (*is.ext).unnest);
                io.f[0] = if elig { preagg_share(is)? } else { 0.0 };
                let mut out = [0u64; 8];
                let inp = [0u64; 8];
                crate::guard::host_try(|err| {
                    crate::ile::pg_leaf::sift_ile_pg_op(202, inp.as_ptr(), out.as_mut_ptr(), err)
                })?;
                io.f[1] = f64::from_bits(out[3]);
            }
            (8, 3) => {
                let is = &*io.p[0].cast::<CSiftAggSpec>();
                let mut oid = 0u32;
                io.f[0] = preagg_read_cost(is, io.f[0], io.f[1], &mut oid)?;
                io.u[0] = u64::from(oid);
            }
            (8, 4) => {
                let sp = io.p[0].cast::<*const CSiftAggSpec>();
                let s0 = &**sp;
                let ops = c_try(|| sift_store_ops_for_oid(s0.relid, s0.is_table))?
                    .cast::<crate::agg::exec::abi::win_topn::CSiftStoreOps>();
                io.b[0] = if !ops.is_null() && !(*ops).jsonb.is_null() {
                    let fp = (*(*ops).jsonb).two_stream_specs;
                    if !fp.is_null() {
                        let f: unsafe extern "C" fn(*const *const CSiftAggSpec, c_int) -> bool =
                            crate::agg::exec::abi::pg_leaves::fn_ptr(fp);
                        c_try(|| f(sp, io.i[1] as c_int))?
                    } else {
                        false
                    }
                } else {
                    false
                };
            }
            (10, 0) => {
                let tl_ptr = io.p[0].cast::<*mut c_void>();
                let resno = (crate::agg::exec::abi::pg_leaves::list_len(*tl_ptr) + 1) as i16;
                let te = c_try(|| makeTargetEntry(io.p[1], resno, ptr::null_mut(), false))?;
                *tl_ptr = c_try(|| crate::agg::exec::abi::pg_sys::lappend(*tl_ptr, te))?;
            }
            (10, 4) => {
                let (u0, u1, u2) = (io.u[0] as u32, io.u[1] as u32, io.u[2] as u32);
                let (b0, b1) = (io.b[0], io.b[1]);
                io.b[0] = b0 && c_try(|| sift_agg_kind_takes(u0, u1))?;
                io.b[1] = c_try(|| sift_agg_col_order_ok(u1, u2, b1))?;
                io.b[2] = crate::r3_apv_ffi::core_a::datum::sift_agg_type_native(u1);
            }
            (10, 6) => {
                io.i[1] = i64::from(c_try(|| {
                    crate::agg::exec::two::labels::sift_two_dist_fuse_key(
                        io.p[0].cast(),
                        io.p[1],
                        io.u[0] as u32,
                    )
                })?);
            }
            (10, 7) => {
                let typid = io.u[0] as u32;
                let collid = io.u[1] as u32;
                let scale = io.i[1] as i16 as c_int;
                io.b[0] = if crate::agg::exec::common::agg_col_class(typid, scale)
                    == sift_abi::agg::SAGG_C_DATUM
                {
                    sift_genkey_supported(typid)
                } else {
                    c_try(|| sift_agg_col_order_ok(typid, collid, false))?
                };
            }
            (10, 8) => io.u[0] = SIFT_AGG_FUNC_SIZE,
            (10, 10) => {
                c_try(|| crate::agg::exec::two::labels::sift_two_plan_sort(io.p[0].cast()))?;
            }
            (10, 11) => {
                io.b[0] = c_try(|| {
                    crate::agg::exec::two::stored_cost::sift_two_cohort_worth_stored(
                        io.p[0].cast(),
                        io.p[1],
                    )
                })?;
            }
            (10, 12) => {
                let r = crate::agg::exec::abi::pg_leaves::node_fields(17, io.p[1])?;
                io.f[0] = c_try(|| sift_agg_two_shared_savings(io.p[0]))?;
                io.f[1] = c_try(|| sift_agg_two_dim_cost(io.p[0]))?;
                io.u[0] = r[5];
            }
            (10, 13) => {
                let t = &*io.p[0].cast::<CTwoPlan>();
                io.b[0] = crate::agg::exec::generic::exports::sift_agg_spec_has_gen(t.spec.cast())
                    && !c_try(|| {
                        crate::agg::exec::two::stored_cost::sift_two_gen_fits(
                            io.p[0].cast(),
                            io.f[0],
                            io.f[1],
                        )
                    })?;
            }
            (10, 14) => {
                #[repr(C)]
                struct CQualCost {
                    startup: f64,
                    per_tuple: f64,
                }
                unsafe extern "C" {
                    fn cost_qual_eval(cost: *mut CQualCost, quals: *mut c_void, root: *mut c_void);
                }
                let t = &*io.p[0].cast::<CTwoPlan>();
                let hsel = if io.p[2].is_null() {
                    1.0
                } else {
                    c_try(|| {
                        crate::agg::plan::pb::exports::part2::sift_agg_quals_sel(t.root, io.p[2], 0)
                    })?
                };
                let denom = if io.p[2].is_null() {
                    1.0
                } else {
                    hsel.max(1.0 / io.f[0].max(1.0))
                };
                let adj = (io.f[1] / denom).min(io.f[0].max(1.0));
                let mut j = CQualCost {
                    startup: 0.0,
                    per_tuple: 0.0,
                };
                let mut te = CQualCost {
                    startup: 0.0,
                    per_tuple: 0.0,
                };
                c_try(|| {
                    cost_qual_eval(&raw mut j, io.p[1], t.root);
                    cost_qual_eval(&raw mut te, io.p[2], t.root);
                })?;
                let mut need = 0.0f64;
                let sc = c_try(|| {
                    sift_agg_group_spill_cost(t.spec.cast(), adj, io.f[0], &raw mut need)
                })?;
                io.u[0] = j.startup.to_bits();
                io.u[1] = j.per_tuple.to_bits();
                io.u[2] = te.startup.to_bits();
                io.u[3] = te.per_tuple.to_bits();
                io.f[0] = hsel;
                io.f[1] = sc;
            }
            (10, 15) => {
                use crate::agg::exec::abi::pg_leaves::{node_fields, u64_p};
                use crate::agg::exec::abi::pg_sys::lappend;
                use crate::ile::host_spec::sift_agg_spec_pack;
                let t = &*io.p[0].cast::<CTwoPlan>();
                let labels =
                    c_try(|| crate::agg::exec::two::labels::sift_two_labels(io.p[0].cast()))?;
                let sort_l = if io.b[0] { t.sort } else { ptr::null_mut() };
                let mi = c_try(|| makeInteger(io.i[1] as c_int))?;
                let mut rest = c_try(|| list_make5_impl(1, labels, sort_l, io.p[4], mi, io.p[5]))?;
                rest = c_try(|| lappend(rest, io.u[0] as usize as *mut c_void))?;
                rest = c_try(|| lappend(rest, io.u[1] as usize as *mut c_void))?;
                let su = f64::from_bits(io.u[2]);
                let tot = f64::from_bits(io.u[3]);
                let pk = if io.b[0] {
                    let ptl = u64_p::<c_void>(node_fields(21, t.root)?[1]);
                    c_try(|| make_pathkeys_for_sortclauses(t.root, t.sort_clauses, ptl))?
                } else {
                    ptr::null_mut()
                };
                let packed = c_try(|| sift_agg_spec_pack(t.spec))?;
                let priv_l =
                    c_try(|| list_make5_impl(1, packed, t.scan_tlist, io.p[2], t.inputs, rest))?;
                let cp = c_try(|| {
                    crate::agg_plan_pl_rest_ffi::path_build::sift_agg_make_path(
                        io.p[1],
                        &raw const sift_agg_two_path_methods,
                        su,
                        tot,
                        io.f[0],
                        pk,
                        priv_l,
                        io.p[3],
                    )
                })?;
                (*cp.cast::<CPathCostHead>())._parallel_safe = io.b[1];
                io.p[0] = cp;
            }
            (10, 16) => {
                use crate::agg::exec::abi::pg_leaves::{node_fields, u64_p};
                let exprs = u64_p::<c_void>(node_fields(18, io.p[1])?[1]);
                io.p[3] = c_try(|| sift_agg_group_exprs_of(io.p[0]))?;
                io.p[4] =
                    c_try(|| crate::agg::exec::abi::pg_sys::list_concat_copy(exprs, io.p[2]))?;
            }
            (10, 17) => {
                if !io.p[1].is_null() {
                    let cost = (*io.p[1].cast::<CPathCostHead>()).total_cost;
                    c_try(|| {
                        sift_agg_arm_priced(ARM_NAME_TWO_LEVEL, cost, io.f[0]);
                        sift_agg_force_price(io.p[1]);
                        add_path(io.p[0], io.p[1]);
                    })?;
                } else if !io.p[2].is_null() {
                    c_try(|| {
                        let code = io.u[0] as u32;
                        if code == AGG_REFUSE_TWO_ARMS {
                            sift_agg_refuse(
                                ARM_NAME_TWO_LEVEL,
                                code as i32,
                                io.p[2].cast(),
                                0.0,
                                -1.0,
                            );
                        } else {
                            sift_agg_arm_refused_by(ARM_NAME_TWO_LEVEL, code, io.p[2].cast());
                        }
                    })?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
