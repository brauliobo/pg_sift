use crate::consts::{F_LOWER_TEXT, NOT_EXPR, SAGG_STAGE_UNCAST_WHERE, SAGG_STAGE_WHERE};
use crate::scan::fill::CAggScan;
use crate::scan::fill::pg_scan::CF2ZoneClauseInfo;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::node_view;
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
            let mut a = leaf::custom_scan::IndexBeginscan::new(
                n,
                a0.cast_mut().cast(),
                b0.cast_mut().cast(),
                c0.cast(),
            );
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.arg0.cast()
        }
        7 => {
            let mut a = leaf::custom_scan::AggSpecVattCol::new(
                n,
                e0 as usize as c_int,
                d0 as usize as u32,
                a0.cast_mut().cast(),
                c0.cast(),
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
                sr.host.cast(),
            );
            if unsafe { ii.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let sp = unsafe { &*sr.spec };
            use leaf::preaggregate::{agg_bq_open, agg_bq_open_uncast};
            for (stage, open, output) in [
                (
                    SAGG_STAGE_WHERE,
                    agg_bq_open as unsafe extern "C" fn(_, _, _, _, _, _, _) -> _,
                    &mut sr.bq,
                ),
                (
                    SAGG_STAGE_UNCAST_WHERE,
                    agg_bq_open_uncast,
                    &mut sr.bq_uncast,
                ),
            ] {
                unsafe {
                    *e0.cast::<u8>() = stage;
                }
                let mut query = sp.vqual;
                if unsafe {
                    open(
                        (&raw mut query).cast(),
                        inp.as_mut_ptr().cast(),
                        c0,
                        d0,
                        sp.exec.cast(),
                        sp.vqual_ordered,
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return ptr::null_mut();
                }
                *output = query;
            }
            ptr::null_mut()
        }
        9 => {
            let mut a = leaf::preaggregate::AggTidMask::new(a0.cast_mut().cast());
            unsafe {
                let u = b0.cast::<u64>();
                a.value0 = *u;
                a.value1 = *u.add(1);
            }
            a.arg1 = c0.cast();
            a.index1 = d0 as usize as c_int;
            a.index2 = n;
            a.arg2 = e0.cast();
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            core::ptr::with_exposed_provenance_mut(a.value0 as usize)
        }
        10..=14 => {
            let mut matched = n != 0;
            let mut count = 0;
            let status = unsafe {
                match op {
                    10 => leaf::preaggregate::agg_star_joins_none(a0.cast_mut(), &mut matched, err),
                    11 => leaf::preaggregate::agg_preagg_star_ok(a0.cast_mut(), &mut matched, err),
                    12 => leaf::preaggregate::agg_pgexpr_sourceless(
                        a0.cast_mut(),
                        b0.cast_mut(),
                        &mut matched,
                        err,
                    ),
                    13 => leaf::preaggregate::agg_preagg_try_part(
                        a0.cast_mut(),
                        b0.cast_mut(),
                        c0,
                        &mut matched,
                        err,
                    ),
                    _ => leaf::preaggregate::ntids(
                        a0.cast_mut(),
                        b0.cast_mut(),
                        c0.cast(),
                        &mut count,
                        &mut matched,
                        err,
                    ),
                }
            };
            if status != SiftStatus::Ok || !matched {
                return ptr::null_mut();
            }
            if op == 14 {
                unsafe { *d0.cast::<u64>() = count };
            }
            (1usize as *mut u8).cast()
        }
        _ => {
            let mut result = a0.cast_mut();
            let mut date = c0;
            let status = unsafe {
                match op {
                    0 => leaf::preaggregate::agg_pgexpr_bind(
                        &mut result,
                        b0.cast_mut(),
                        c0,
                        d0,
                        e0.cast(),
                        err,
                    ),
                    1 => leaf::preaggregate::agg_datebin(result, &mut date, err),
                    2 => leaf::preaggregate::datebin_raise(n, err),
                    3 => leaf::preaggregate::agg_pipe_new(
                        &mut result,
                        b0.cast_mut(),
                        c0,
                        d0,
                        e0,
                        n,
                        err,
                    ),
                    4 => leaf::preaggregate::agg_preagg_finish(
                        result,
                        c0,
                        d0.cast(),
                        e0 as usize as u64,
                        n,
                        err,
                    ),
                    _ => leaf::preaggregate::agg_preagg_try_granule(&mut result, n, err),
                }
            };
            if status != SiftStatus::Ok {
                return ptr::null_mut();
            }
            result
        }
    }
}
pub(crate) struct SiftPgScanExecOpArgs {
    pub(crate) op: c_int,
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) e0: *mut c_void,
    pub(crate) n: c_int,
    pub(crate) err: *mut SiftErrBuf,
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
    }: SiftPgScanExecOpArgs,
) {
    unsafe {
        match op {
            0 => leaf::preaggregate::agg_derive_batch(a0, b0, c0, d0.cast(), n, err),
            1 => leaf::custom_scan::agg_vet_begin(a0, b0.cast(), c0.cast(), d0, err),
            2 => leaf::preaggregate::agg_vet_end(a0, err),
            3 => leaf::preaggregate::agg_group_update(a0, b0, c0.cast(), d0.cast(), err),
            4 => leaf::preaggregate::agg_pipe_run(a0, b0.cast(), c0, err),
            5 => leaf::preaggregate::sift_agg_batch_fn(a0, b0, c0, d0.cast(), e0.cast(), err),
            6 => leaf::preaggregate::agg_star_scan_end(a0, b0, err),
            7 => leaf::preaggregate::agg_test_wait(err),
            8 => leaf::preaggregate::agg_preagg_attach(a0, b0.cast(), c0.cast(), err),
            9 => leaf::preaggregate::agg_preagg_set_group(a0, b0, err),
            10 => leaf::preaggregate::agg_par_end(a0, err),
            11 => leaf::preaggregate::agg_pinrun_end(a0, err),
            12 => leaf::preaggregate::pin_win_drain(a0, b0.cast(), c0.cast(), d0.cast(), err),
            13 => leaf::preaggregate::index_rescan(a0, b0, n, err),
            14 => leaf::custom_scan::index_endscan(a0, err),
            15 => leaf::preaggregate::f2_scan_sink(a0, b0, c0, n, err),
            16 => leaf::preaggregate::f2_scan_morsel(a0, b0, c0 as usize as u64, n, err),
            _ => leaf::preaggregate::vx_affine_check(a0, b0, c0, err),
        }
    };
}
pub(crate) struct SiftPgScanPreaggParOpenArgs {
    pub(crate) which: c_int,
    pub(crate) spec: *const sift_abi::handles::SiftAggSpec,
    pub(crate) g: *mut c_void,
    pub(crate) rows: *mut c_void,
    pub(crate) stats: *mut sift_abi::handles::SiftAggScanStats,
    pub(crate) first: *const c_int,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut HostSnap,
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) n: c_int,
    pub(crate) err: *mut SiftErrBuf,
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
    }: SiftPgScanPreaggParOpenArgs,
) -> *mut c_void {
    if which == 7 {
        let mut run: sift_pg_f2_scope::scope::unnest::run::abi::CUnRun =
            unsafe { core::mem::zeroed() };
        let _ = unsafe {
            sift_pg_f2_scope::scope::unnest::run::sift_rs_agg_unnest_scan_rows(
                sift_pg_f2_scope::scope::unnest::run::SiftRsAggUnnestScanRowsArgs {
                    u_ptr: (&raw mut run).cast(),
                    spec,
                    rows,
                    totals: g,
                    star: a0,
                    heap,
                    index,
                    keys: b0.cast(),
                    nkeys: n,
                    snap,
                    router: c0,
                    stats,
                    err: &mut *err,
                },
            )
        };
        return ptr::null_mut();
    }
    let mut result = match which {
        1 | 5 | 6 => a0,
        4 => heap.cast(),
        _ => spec.cast_mut().cast(),
    };
    let status = unsafe {
        match which {
            0 => leaf::preaggregate::agg_preagg_begin(
                &mut result,
                g,
                first.cast_mut().cast(),
                a0,
                b0,
                stats.cast(),
                c0,
                err,
            ),
            1 => leaf::preaggregate::agg_preagg_index_cover(
                &mut result,
                heap.cast(),
                index.cast(),
                snap.cast(),
                b0,
                c0,
                g.cast(),
                rows,
                n,
                err,
            ),
            2 => leaf::preaggregate::agg_par_begin(
                &mut result,
                g.cast(),
                rows.cast(),
                stats.cast(),
                first,
                index,
                snap,
                a0,
                b0,
                err,
            ),
            3 => leaf::preaggregate::agg_pin_begin(
                &mut result,
                g.cast(),
                rows.cast(),
                stats.cast(),
                first,
                index,
                snap,
                a0,
                b0,
                c0.cast(),
                n,
                err,
            ),
            4 => leaf::preaggregate::pin_win_json(
                &mut result,
                index.cast(),
                snap.cast(),
                a0,
                b0,
                c0,
                n,
                err,
            ),
            5 => leaf::preaggregate::agg_par_window(&mut result, err),
            _ => leaf::preaggregate::agg_pinrun_window(&mut result, err),
        }
    };
    if status != SiftStatus::Ok {
        return ptr::null_mut();
    }
    result
}
pub(crate) struct SiftPgScanPrefetchOpenArgs<'a0, 'a1> {
    pub(crate) s: *mut CAggScan,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut HostSnap,
    pub(crate) nkeys: c_int,
    pub(crate) plan_out: &'a0 mut *const c_void,
    pub(crate) scan_out: &'a1 mut *mut c_void,
    pub(crate) err: *mut SiftErrBuf,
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
    }: SiftPgScanPrefetchOpenArgs<'_, '_>,
) {
    let mut a = leaf::preaggregate::StageHasPending::new(
        nkeys,
        s.cast(),
        heap.cast(),
        index.cast(),
        snap.cast(),
    );
    if unsafe { a.call(err) } == SiftStatus::Ok {
        *plan_out = a.arg4.cast();
        *scan_out = a.arg5.cast();
    }
}
unsafe fn fill_zvar(n: *const c_void, out: &mut CF2ZoneClauseInfo, idx: usize) {
    let a = unsafe { node_view(n.cast_mut().cast(), true) };
    if a.kind == 1 {
        out.v_is[idx] = true;
        out.v_no[idx] = a.varno as u32;
        out.v_att[idx] = a.attno as i16;
        out.v_sup[idx] = a.levels_up as u32;
        out.v_ty[idx] = a.type_id;
    }
}
pub(crate) unsafe fn sift_pg_zones_unpack_clause(
    clause: *const sift_abi::PgNode,
    out: &mut CF2ZoneClauseInfo,
    err: *mut SiftErrBuf,
) {
    *out = CF2ZoneClauseInfo::default();
    if clause.is_null() {
        return;
    }
    let ov = &mut *out;
    let a = unsafe { node_view(clause.cast_mut().cast(), false) };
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
                leaf::primitives::LeafAStripRelabel::new(n)
                    .with_status(err)
                    .1
                    .arg0
            };
            let etype = |n| unsafe {
                leaf::primitives::ExprType::new(3, n)
                    .with_status(err)
                    .1
                    .oid0
            };
            ov.lhs = strip(a0.cast()).cast();
            ov.rhs = strip(a1.cast()).cast();
            ov.lhs_type = etype(a0.cast());
            ov.rhs_type = etype(a1.cast());
            if arr {
                ov.rhs_elem_type = unsafe {
                    leaf::primitives::GetElementType::new(1, ov.rhs_type)
                        .with_status(err)
                        .1
                        .oid0
                };
            }
            unsafe {
                fill_zvar(ov.lhs, ov, 0);
                fill_zvar(ov.rhs, ov, 1);
            }
            for s in 0..if arr { 1 } else { 2 } {
                let side = if s == 0 { ov.lhs } else { ov.rhs };
                let fu = unsafe { node_view(side.cast_mut().cast(), false) };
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
        unsafe { fill_zvar(clause.cast(), ov, 0) };
        if ov.v_is[0] {
            ov.kind = 5;
        }
    }
}
