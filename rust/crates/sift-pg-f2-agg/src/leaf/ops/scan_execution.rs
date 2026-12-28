use crate::consts::{F_LOWER_TEXT, NOT_EXPR, SAGG_STAGE_UNCAST_WHERE, SAGG_STAGE_WHERE};
use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan::CF2ZoneClauseInfo;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::scope::unnest::run::abi;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
use sift_pg_f2_storage::storage::leaf::{A_NODE_UNPACK, A_TYPE_OP, F2AggLeafArgs, call_b, call_c};
pub(crate) struct SiftPgScanSetupOpArgs {
    pub(crate) n: c_int,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_scan_setup_op(
    op: c_int,
    a0: *const c_void,
    b0: *const c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    e0: *mut c_void,
    SiftPgScanSetupOpArgs { n, err }: SiftPgScanSetupOpArgs,
) -> *mut c_void {
    match op {
        5 => {
            let mut a = leaf::custom_scan::IndexBeginscan::new(n, a0.cast_mut(), b0.cast_mut(), c0);
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.arg0
        }
        7 => {
            let mut a = leaf::custom_scan::AggSpecVattCol::new(
                n,
                e0 as usize as i32,
                d0 as usize as u32,
                a0.cast_mut(),
                c0,
            );
            unsafe { a.call(err) };
            ptr::null_mut()
        }
        8 => {
            let sr = unsafe { &mut *a0.cast_mut().cast::<CAggScan>() };
            let mut inp = [0u64; 1400];
            let mut ii = leaf::custom_scan::AggInputInitRel::new(
                !sr.is_table,
                inp.as_mut_ptr().cast(),
                sr.host,
            );
            if unsafe { ii.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let sp = unsafe { &*sr.spec };
            unsafe { *e0.cast::<u8>() = SAGG_STAGE_WHERE };
            let mut b1 = F2AggLeafArgs::ws(1, 6)
                .ptrs((sp.vqual, inp.as_mut_ptr(), c0, d0, sp.exec))
                .bs_arr([sp.vqual_ordered]);
            if unsafe { call_b(108, &mut b1, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            sr.bq = b1.p[0];
            unsafe { *e0.cast::<u8>() = SAGG_STAGE_UNCAST_WHERE };
            b1.p[0] = sp.vqual;
            b1.s[0] = 7;
            if unsafe { call_b(108, &mut b1, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            sr.bq_uncast = b1.p[0];
            ptr::null_mut()
        }
        9 => {
            let mut a = leaf::preaggregate::AggTidMask::new(a0.cast_mut());
            unsafe {
                let u = b0.cast::<u64>();
                a.value0 = *u;
                a.value1 = *u.add(1);
            }
            a.arg1 = c0;
            a.index1 = d0 as usize as i32;
            a.index2 = n;
            a.arg2 = e0;
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.value0 as usize as *mut c_void
        }
        10..=14 => {
            let mut a = F2AggLeafArgs::ws(1, op - 1)
                .ptrs((a0.cast_mut(), b0.cast_mut(), c0))
                .bs_arr([n != 0]);
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
                return ptr::null_mut();
            }
            if op == 14 {
                unsafe { *d0.cast::<u64>() = a.u[0] };
            }
            1usize as *mut c_void
        }
        _ => {
            let mut a = F2AggLeafArgs::default()
                .ws_arr([1])
                .ss_arr([if op == 6 { 5 } else { op }, n])
                .ptrs((a0.cast_mut(), b0.cast_mut(), c0, d0, e0));
            if op == 1 {
                a.p[1] = c0;
            } else if op == 4 {
                a.p[1] = c0;
                a.p[2] = d0;
                a.u[0] = (e0) as usize as u64;
            }
            if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
    }
}
pub(crate) struct SiftPgScanExecOpArgs<'a0> {
    pub(crate) op: c_int,
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) e0: *mut c_void,
    pub(crate) n: c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_scan_exec_op(
    SiftPgScanExecOpArgs {
        op,
        a0,
        b0,
        c0,
        d0,
        e0,
        n,
        err,
    }: SiftPgScanExecOpArgs<'_>,
) {
    unsafe {
        let mut a = F2AggLeafArgs::default();
        if op == 1 {
            a.s[0] = 2;
            a.p[0] = a0;
            a.p[1] = b0;
            a.p[2] = c0;
            a.p[3] = d0;
            call_c(203, &mut a, err);
            return;
        }
        if op == 14 {
            a.w[0] = 5;
            a.s[0] = 18;
            a.p[0] = a0;
            call_c(201, &mut a, err);
            return;
        }
        a.w[0] = 1;
        a.s[0] = match op {
            0 => 14,
            2..=13 => 13 + op,
            15 => 27,
            16 => 28,
            _ => 29,
        };
        a.s[1] = n;
        a.p[0] = a0;
        a.p[1] = b0;
        a.p[2] = c0;
        a.p[3] = d0;
        a.p[4] = e0;
        if op == 16 {
            a.u[0] = (c0) as usize as u64;
        }
        call_b(108, &mut a, err);
    }
}
pub(crate) struct SiftPgScanPreaggParOpenArgs<'a0> {
    pub(crate) which: c_int,
    pub(crate) spec: *const c_void,
    pub(crate) g: *mut c_void,
    pub(crate) rows: *mut c_void,
    pub(crate) stats: *mut c_void,
    pub(crate) first: *const c_int,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut HostSnap,
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) n: c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_scan_preagg_par_open(
    SiftPgScanPreaggParOpenArgs {
        which,
        spec,
        g,
        rows,
        stats,
        first,
        heap,
        index,
        snap,
        a0,
        b0,
        c0,
        n,
        err,
    }: SiftPgScanPreaggParOpenArgs<'_>,
) -> *mut c_void {
    unsafe {
        if which == 7 {
            let mut run: abi::CUnRun = FromZeros::new_zeroed();
            let _ = sift_pg_f2_scope::scope::unnest::run::sift_rs_agg_unnest_scan_rows(
                sift_pg_f2_scope::scope::unnest::run::SiftRsAggUnnestScanRowsArgs {
                    u_ptr: (&raw mut run).cast(),
                    spec,
                    rows,
                    totals: g,
                    star: a0,
                    heap,
                    index,
                    keys: b0,
                    nkeys: n,
                    snap,
                    router: c0,
                    stats,
                    err,
                },
            );
            return ptr::null_mut();
        }
        let mut a = F2AggLeafArgs::default().ws_arr([1]).ss_arr([30 + which, n]);
        match which {
            0 => {
                a = a.ptrs((spec.cast_mut(), g, first.cast_mut(), a0, b0, stats, c0));
            }
            1 => {
                a = a.ptrs((a0, heap, index, snap, b0, c0, g, rows));
            }
            5 | 6 => {
                a.p[0] = a0;
            }
            _ => {
                let source = if which == 4 {
                    heap.cast()
                } else {
                    spec.cast_mut()
                };
                a = a
                    .ptrs((source, g, rows, stats, first.cast_mut(), index, snap))
                    .p(7, a0)
                    .p(8, b0)
                    .p(9, c0);
            }
        }
        if call_b(108, &mut a, err) != SiftStatus::Ok {
            return ptr::null_mut();
        }
        a.p[0]
    }
}
pub(crate) struct SiftPgScanPrefetchOpenArgs<'a0, 'a1, 'a2> {
    pub(crate) s: *mut CAggScan,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut HostSnap,
    pub(crate) nkeys: c_int,
    pub(crate) plan_out: &'a0 mut *const c_void,
    pub(crate) scan_out: &'a1 mut *mut c_void,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_scan_prefetch_open(
    SiftPgScanPrefetchOpenArgs {
        s,
        heap,
        index,
        snap,
        nkeys,
        plan_out,
        scan_out,
        err,
    }: SiftPgScanPrefetchOpenArgs<'_, '_, '_>,
) {
    let mut a = leaf::preaggregate::StageHasPending::new(
        nkeys,
        s.cast(),
        heap.cast(),
        index.cast(),
        snap.cast(),
    );
    if unsafe { a.call(err) } == SiftStatus::Ok {
        *plan_out = a.arg4;
        *scan_out = a.arg5;
    }
}
unsafe fn fill_zvar(n: *const c_void, out: &mut CF2ZoneClauseInfo, idx: usize) {
    let a = unsafe { node_view(n.cast_mut(), true) };
    if a.kind == 1 {
        out.v_is[idx] = true;
        out.v_no[idx] = a.varno as u32;
        out.v_att[idx] = a.attno as i16;
        out.v_sup[idx] = a.levels_up as u32;
        out.v_ty[idx] = a.type_id;
    }
}
pub(crate) unsafe fn sift_pg_zones_unpack_clause(
    clause: *const c_void,
    out: &mut CF2ZoneClauseInfo,
    err: *mut SiftErrBuf,
) {
    *out = CF2ZoneClauseInfo::default();
    if clause.is_null() {
        return;
    }
    let ov = &mut *out;
    let a = unsafe { node_view(clause.cast_mut(), false) };
    if a.kind == 3 || a.kind == 7 {
        let arr = a.kind == 7;
        if a.count == 2 {
            let a0 = a.first;
            let a1 = a.second;
            ov.kind = if arr { 2 } else { 1 };
            ov.opno = a.operator_id;
            ov.collid = a.collation;
            ov.use_or = !arr || a.use_or;
            if !arr {
                let mut cm = leaf::primitives::GetCommutator::new(8, ov.opno);
                unsafe { cm.call(err) };
                ov.comm_opno = cm.oid0;
            }
            let strip = |n| unsafe {
                sift_pg_f2_storage::storage::leaf::la(A_NODE_UNPACK, 2, 0, &[n], &mut *err)
                    .1
                    .p[0]
            };
            let etype = |n| unsafe {
                sift_pg_f2_storage::storage::leaf::la(A_NODE_UNPACK, 3, 0, &[n], &mut *err)
                    .1
                    .w[0]
            };
            ov.lhs = strip(a0);
            ov.rhs = strip(a1);
            ov.lhs_type = etype(a0);
            ov.rhs_type = etype(a1);
            if arr {
                ov.rhs_elem_type = unsafe {
                    F2AggLeafArgs::default()
                        .ws_arr([1, ov.rhs_type])
                        .run_a(A_TYPE_OP, err)
                        .1
                        .w[0]
                };
            }
            unsafe {
                fill_zvar(ov.lhs, ov, 0);
                fill_zvar(ov.rhs, ov, 1);
            }
            for s in 0..if arr { 1 } else { 2 } {
                let side = if s == 0 { ov.lhs } else { ov.rhs };
                let fu = unsafe { node_view(side.cast_mut(), false) };
                if fu.kind == 4 && fu.function_id == F_LOWER_TEXT && fu.count == 1 {
                    ov.lower_side = s + 1;
                    ov.lower_collid = fu.collation;
                    unsafe { fill_zvar(fu.first, ov, 0) };
                    break;
                }
            }
        }
    } else if a.kind == 5 && !a.row_test {
        ov.kind = 3;
        ov.is_not_null = a.test_kind == 1;
        unsafe { fill_zvar(a.args, ov, 0) };
    } else if a.kind == 6 && a.bool_op == NOT_EXPR && a.count == 1 {
        ov.kind = 4;
        unsafe { fill_zvar(a.first, ov, 0) };
    } else {
        unsafe { fill_zvar(clause, ov, 0) };
        if ov.v_is[0] {
            ov.kind = 5;
        }
    }
}
