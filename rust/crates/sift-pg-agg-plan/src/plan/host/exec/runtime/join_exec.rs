#![cfg(feature = "host-pg")]
use super::scope_join::{scope_in_p, scope_in_u};
use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, field_pointer, list_node, read};
use crate::plan::host::invoke;
use crate::plan::host::snapshot;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
pub fn join_exec(a: &mut crate::plan::host::operations::ApJoinExec) -> Result<bool, SiftError> {
    let [p0, p1] = [a.join, a.context.cast()];
    let ctx = a.input.cast_const().cast::<sift_abi::HostMemCtx>();
    let in_u = |i: usize| scope_in_u(ctx, i);
    match a.action {
        0 => {
            let cols = [in_u(0) as i16, in_u(1) as i16];
            let ops = [in_u(2) as u32, in_u(3) as u32];
            let colls = [0u32, 0u32];
            let nf = [false, false];
            let g0 = snapshot::planner_settings();
            a.join = unsafe {
                pg_try_call(|| {
                    tuplesort_begin_heap(
                        p0.cast(),
                        2,
                        cols.as_ptr().cast_mut().cast(),
                        ops.as_ptr().cast_mut().cast(),
                        colls.as_ptr().cast_mut().cast(),
                        nf.as_ptr().cast_mut().cast(),
                        g0.work_mem as i32,
                        ptr::null_mut(),
                        0,
                    )
                    .cast()
                })
            }?;
        }
        1 => {
            unsafe { pg_try_call(|| tuplesort_puttupleslot(p0.cast(), p1.cast())) }?;
        }
        2 => {
            unsafe { pg_try_call(|| tuplesort_performsort(p0.cast())) }?;
        }
        3 => {
            a.action = unsafe {
                pg_try_call(|| {
                    u64::from(tuplesort_gettupleslot(
                        p0.cast(),
                        true,
                        false,
                        p1.cast(),
                        ptr::null_mut(),
                    ))
                })
            }?
        }
        4 => {
            unsafe { pg_try_call(|| tuplesort_end(p0.cast())) }?;
        }
        5 => {
            unsafe { pg_try_call(|| InstrEndLoop(p0.cast())) }?;
            let base = a.join;
            let nt = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NTUPLES);
            let nf1 = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NFILTERED1);
            let nf2 = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NFILTERED2);
            let nl = fd_get(base.cast_const().cast(), FD_INSTRUMENTATION_NLOOPS);
            *a = crate::plan::host::operations::ApJoinExec::default().with_d(&[
                f64::from_bits(nt),
                f64::from_bits(nf1),
                f64::from_bits(nf2),
                f64::from_bits(nl),
            ]);
        }
        6 => {
            a.action = unsafe {
                pg_try_call(|| {
                    u64::from(planstate_tree_walker_impl(
                        p0.cast(),
                        p1.cast(),
                        a.input.cast(),
                    ))
                })
            }?
        }
        7 => match a.kind {
            1 => {
                unsafe { pg_try_call(|| ExplainPropertyBool(p1.cast(), in_u(0) != 0, p0.cast())) }?;
            }
            2 => {
                unsafe {
                    pg_try_call(|| {
                        ExplainPropertyInteger(
                            p1.cast(),
                            scope_in_p(ctx, 0).cast(),
                            (in_u(1)) as i64,
                            p0.cast(),
                        )
                    })
                }?;
            }
            _ => {
                unsafe {
                    pg_try_call(|| {
                        ExplainPropertyUInteger(
                            p1.cast(),
                            scope_in_p(ctx, 0).cast(),
                            in_u(1),
                            p0.cast(),
                        )
                    })
                }?;
            }
        },
        8 => {
            a.join = unsafe {
                pg_try_call(|| sift_mem_allocset_exact_create(p0.cast(), p1.cast()).cast())
            }?
        }
        9 => {
            let rt = field_pointer(a.join, FD_ESTATE_ES_RANGE_TABLE);
            let rte = list_node(rt.cast(), a.tag as i64 - 1);
            a.action = read::rte_relid(rte);
        }
        12 => {
            let ops = a.join;
            if a.kind == 0 {
                let mut pidx = 0u32;
                let fp = fd_ptr(
                    field_pointer(ops, FD_SIFTSTOREOPS_CONN).cast_const().cast(),
                    FD_SIFTCONNOPS_CONN,
                );
                let [a2, a3, a4] = [in_u(2), in_u(3), in_u(4)];
                a.kind = invoke::int_ptr_ptr_i16_u32_i16_ptr(
                    fp,
                    scope_in_p(ctx, 0),
                    scope_in_p(ctx, 1),
                    a2,
                    a3,
                    a4,
                    (&raw mut pidx).cast(),
                )? as i64;
                a.action = u64::from(pidx);
            } else if a.kind == 1 {
                let mut bf = false;
                let fp = fd_ptr(
                    field_pointer(ops, FD_SIFTSTOREOPS_CONN).cast_const().cast(),
                    FD_SIFTCONNOPS_PROOF,
                );
                a.join = (invoke::ptr_ptr_int_ptr_ptr(
                    fp,
                    scope_in_p(ctx, 0),
                    in_u(1),
                    scope_in_p(ctx, 2),
                    (&raw mut bf).cast(),
                )?)
                .cast();
                a.action = u64::from(bf);
            } else if a.kind == 2 {
                let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
                let base = scope_in_p(ctx, 0);
                let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                let g0 = snapshot::planner_settings();
                let sq = invoke::ptr_ptr_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_COMPILE_QUALS),
                    scope_in_p(ctx, 1),
                    iq,
                    jq,
                    g0.current_context.cast(),
                )?;
                invoke::void_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_BIND_QUALS),
                    scope_in_p(ctx, 1),
                    sq,
                    scope_in_p(ctx, 2),
                )?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_SCAN_TABLE),
                    scope_in_p(ctx, 0),
                    scope_in_p(ctx, 3),
                    scope_in_p(ctx, 1),
                    sq,
                    scope_in_p(ctx, 4),
                    ptr::null_mut(),
                    0,
                    scope_in_p(ctx, 5),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
            } else {
                let zn = field_pointer(ops, FD_SIFTSTOREOPS_ZONE);
                let base = scope_in_p(ctx, 0);
                let iq = fd_ptr(base, FD_SIFTAGGSPEC_INDEXQUAL);
                let jq = fd_ptr(base, FD_SIFTAGGSPEC_JSONQUAL);
                let (mut keys, mut rtkeys) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
                let (mut nkeys, mut nrt): (c_int, c_int) = (0, 0);
                unsafe {
                    pg_try_call(|| {
                        sift_agg_qual_scankeys(
                            scope_in_p(ctx, 1).cast(),
                            jq.cast(),
                            scope_in_p(ctx, 3).cast(),
                            iq.cast(),
                            0,
                            (&raw mut keys).cast(),
                            (&raw mut nkeys).cast(),
                            (&raw mut rtkeys).cast(),
                            (&raw mut nrt).cast(),
                        )
                    })
                }?;
                if nrt > 0 {
                    unsafe {
                        pg_try_call(|| {
                            ExecIndexEvalRuntimeKeys(
                                scope_in_p(ctx, 2).cast(),
                                rtkeys.cast(),
                                (nrt as u64) as i32,
                            )
                        })
                    }?;
                }
                let rtr = unsafe {
                    pg_try_call(|| {
                        sift_agg_scope_router(scope_in_p(ctx, 0).cast())
                            .cast_mut()
                            .cast::<PgNode>()
                    })
                }?;
                invoke::void_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr_int_ptr_ptr_ptr_ptr_ptr(
                    field_pointer(zn.cast_const().cast(), FD_SIFTZONEOPS_SCAN_RUN),
                    scope_in_p(ctx, 0),
                    scope_in_p(ctx, 4),
                    scope_in_p(ctx, 5),
                    scope_in_p(ctx, 3),
                    keys.cast(),
                    nkeys as u64,
                    scope_in_p(ctx, 6),
                    ptr::null_mut(),
                    0,
                    rtr,
                    scope_in_p(ctx, 7),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?;
            }
        }
        13 => a.action = u64::from(inlines::is_parallel_worker()?),
        14 => {
            a.action = invoke::bool_ptr_ptr(
                field_pointer(a.join.cast_const().cast(), FD_SIFTAGGSOURCE_NEXT),
                p0.cast(),
                p1.cast(),
            )?
        }
        15 => {
            if a.kind == 1 {
                invoke::void_ptr_int_u64(
                    field_pointer(a.join.cast_const().cast(), FD_SIFTAGGSOURCE_RAISE),
                    p0.cast(),
                    a.tag,
                    a.timestamp,
                )?;
            } else {
                invoke::void_ptr(
                    field_pointer(a.join.cast_const().cast(), FD_SIFTAGGSOURCE_CLOSE),
                    p0.cast(),
                )?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
