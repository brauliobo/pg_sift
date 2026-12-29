use crate::abi::core_args::SiftCoreBArgs;
use crate::abi::pg_leaves::c_try;
use crate::abi::pg_leaves::{
    fast_scan, fast_tag, list_len, list_nth_ptr, mcxt_switch, node_fields, opaque, u64_p,
};
use crate::abi::pg_sys::FunctionCall2Coll;
use crate::host::{sift_datebin_raise, sift_mem_allocset_create};
pub use crate::scan::direct::{
    next_column_batch as stream_next_batch, open_scan_close as stream_close_source,
};
use crate::shared::externs::InitMaterializedSRF;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
unsafe extern "C" {
    fn sift_sql_pg_share(index: i64, amount: i64);
    fn sift_sql_pg_refusal(index: i64, limit: i64);
    fn sift_sql_pg_reset();
    fn sift_sql_pg_prepare(
        fcinfo: *mut sift_abi::HostCallInfo,
        local: bool,
        allowed: *mut bool,
        stats: *mut *mut c_void,
        reason: *mut *mut c_void,
        count: *mut i64,
        refused: *mut i64,
        limits: *mut u64,
    );
    fn sift_sql_pg_stat(
        t: *mut c_void,
        index: i64,
        local: bool,
        name: *mut *mut c_void,
        value: *mut i64,
    );
    fn sift_sql_pg_refused(t: *mut c_void, index: i64, value: *mut i64);
    fn sift_sql_pg_limit(
        t: *mut c_void,
        index: i64,
        local: bool,
        name: *mut *mut c_void,
        value: *mut i64,
    );
    fn sift_sql_pg_row(fcinfo: *mut sift_abi::HostCallInfo, name: *mut c_void, count: i64);
    fn sift_sql_pg_suggest(
        fcinfo: *mut sift_abi::HostCallInfo,
        name: *mut c_void,
        count: i64,
        index: u64,
        rel: u64,
        bytes: i64,
        ddl: *mut c_void,
    );
    fn sift_sql_pg_miss(
        fcinfo: *mut sift_abi::HostCallInfo,
        name: *mut c_void,
        count: i64,
        rel: u64,
        exact: bool,
        bytes: i64,
    );
    fn sift_sql_pg_context(
        fcinfo: *mut sift_abi::HostCallInfo,
        ctx: *mut *mut c_void,
        aggregate: *mut bool,
    );
    fn sift_sql_pg_hash_init(
        fcinfo: *mut sift_abi::HostCallInfo,
        kind: i64,
        typid: u64,
        collid: u64,
        result: *mut *mut c_void,
        reason: *mut *mut c_void,
        ok: *mut bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_sql_pg_hash_info(
        fcinfo: *mut sift_abi::HostCallInfo,
        result: *mut *mut c_void,
        kind: *mut i64,
        typid: *mut u64,
        collid: *mut u64,
        missing: *mut bool,
        deterministic: *mut bool,
    );
    fn sift_sql_pg_text(value: u64, bytes: *mut *mut c_void, size: *mut u64);
    fn sift_sql_pg_encode(
        fcinfo: *mut sift_abi::HostCallInfo,
        value: *mut u64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_sql_pg_decode(
        fcinfo: *mut sift_abi::HostCallInfo,
        bytes: *mut *mut c_void,
        size: *mut u64,
    );
    fn sift_sql_pg_reference(
        refs: *mut c_void,
        index: i64,
        count: *mut i64,
        flags: *mut u64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
    fn sift_sql_pg_vector(agg: *mut c_void, count: *mut i64, typid: *mut u64, flags: *mut u64);
    fn sift_sql_pg_argument(
        fcinfo: *mut sift_abi::HostCallInfo,
        index: i64,
        isnull: *mut bool,
        value: *mut u64,
    );
    fn sift_sql_pg_owned(rel: *mut c_void, owned: *mut bool);
    fn sift_sql_pg_groups(root: *mut c_void, groups: *mut *mut c_void, enabled: *mut bool);
    fn sift_sql_pg_bin(
        input: *mut c_void,
        f: *mut c_void,
        kind: *mut i64,
        slot: *mut i64,
        time: *mut u64,
        calendar: *mut u64,
        origin: *mut u64,
        stride_null: *mut bool,
        origin_null: *mut bool,
        detail: *mut *mut c_void,
    );
    fn sift_sql_pg_aggregate(
        agg: *mut c_void,
        input: *mut c_void,
        name: *mut *mut c_void,
        filter: *mut *mut c_void,
        valid: *mut bool,
        star: *mut bool,
        typid: *mut u64,
        count: *mut i64,
        slot: *mut i64,
    );
    fn sift_sql_pg_targets(
        rel: *mut c_void,
        out: *mut c_void,
        ex: *mut c_void,
        keys: *mut sift_abi::PgList,
        oid: u64,
        is_tbl: bool,
        valid: *mut bool,
        result: *mut *mut c_void,
        clauses: *mut *mut c_void,
        target: *mut *mut c_void,
    );
    fn sift_sql_pg_cost(
        r: *mut c_void,
        rel: *mut c_void,
        src: *mut c_void,
        sp: *mut c_void,
        input: *mut c_void,
        ql: *mut c_void,
        tl: *mut c_void,
        c: *mut f64,
        view: *mut c_void,
        ex: *mut c_void,
        keys: *mut c_void,
        valid: *mut bool,
        parallel: *mut bool,
        exact: *mut f64,
    );
    fn sift_sql_pg_path(
        root: *mut sift_abi::HostPlannerInfo,
        rel: *mut c_void,
        list: *mut c_void,
        startup: f64,
        total: f64,
        groups: f64,
        parallel: bool,
    );
    fn sift_sql_pg_plan(
        root: *mut sift_abi::HostPlannerInfo,
        best: *mut c_void,
        target: *mut c_void,
        plan: *mut *mut c_void,
    );
    fn sift_sql_pg_fifo(cs: *mut c_void, rs: *mut c_void, fifo: *mut c_void, ctx: *mut c_void);
    fn sift_sql_pg_open(
        cx: *mut c_void,
        estate: *mut sift_abi::PgExecutorState,
        sp: *mut c_void,
        input: *mut c_void,
        quals: *mut sift_abi::PgList,
        old: *mut c_void,
        source: *mut *mut c_void,
        filters: *mut *mut c_void,
    );
    fn sift_sql_pg_init(
        stream: *mut c_void,
        emit: *mut c_void,
        next: *mut c_void,
        arg: *mut c_void,
        source: *mut c_void,
        keys: i64,
        values: i64,
        ctx: *mut c_void,
    );
    fn sift_sql_pg_get(cs: *mut c_void, fifo: *mut c_void, slot: *mut *mut c_void);
    fn sift_sql_pg_rescan(cs: *mut c_void, fifo: *mut c_void);
    fn sift_sql_pg_explain(
        list: *mut c_void,
        es: *mut sift_abi::PgExplainState,
        analyze: bool,
        groups: u64,
    );
    fn sift_sql_pg_put(
        cs: *mut c_void,
        ctx: *mut c_void,
        fifo: *mut c_void,
        values: *mut sift_abi::PgList,
        nulls: *mut c_void,
        emit: bool,
    );
    fn sift_sql_pg_average(lo: u64, hi: i64, scale: i64, count: u64, result: *mut u64);
}
pub fn stats_share(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_share(a.i0, a.i1)) }
}
pub fn put_index_suggestion(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_suggest(a.p0.cast(), a.p1, a.i0, a.u0, a.u1, a.i1, a.p2)) }
}
pub fn put_miss_row(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_miss(a.p0.cast(), a.p1, a.i0, a.u0, a.b0, a.i1)) }
}
pub fn approx_context(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        sift_sql_pg_context(a.p0.cast(), &mut a.p1, &mut a.b0);
        Ok(())
    }
}
pub fn approx_transition_info(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_hash_info(
                a.p0.cast(),
                &mut a.p1,
                &mut a.i0,
                &mut a.u0,
                &mut a.u1,
                &mut a.b0,
                &mut a.b1,
            )
        })
    }
}
pub fn approx_transition_init(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe {
        sift_sql_pg_hash_init(
            a.p0.cast(),
            a.i0,
            a.u0,
            a.u1,
            &mut a.p1,
            &mut a.p2,
            &mut a.b0,
            err,
        )
    })
}
pub fn approx_hash_extended(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        #[repr(C)]
        struct CApproxHashHead {
            _kind: c_int,
            collid: u32,
            fn_off: u8,
        }
        let ah = a.p0.cast::<CApproxHashHead>();
        let collid = (*ah).collid;
        let finfo = (&raw mut (*ah).fn_off).cast::<c_void>();
        a.u0 = c_try(|| FunctionCall2Coll(finfo.cast(), collid, a.u0, 0))?;
        Ok(())
    }
}
pub fn approx_text_bytes(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_text(a.u0, &mut a.p0, &mut a.u0)) }
}
pub fn approx_uuid_bytes(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    a.p0 = a.u0 as usize as *mut c_void;
    Ok(())
}
pub fn approx_serialize(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe { sift_sql_pg_encode(a.p0.cast(), &mut a.u0, err) })
}
pub fn approx_deserialize(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_decode(a.p0.cast(), &mut a.p1, &mut a.u0)) }
}
pub fn stats_refusal(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_refusal(a.i0, a.i1)) }
}
pub fn sketch_reference(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    crate::guard::call_host(|err| unsafe {
        sift_sql_pg_reference(a.p0, a.i0, &mut a.i0, &mut a.u0, err)
    })
}
pub fn approx_vector_info(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_vector(a.p0, &mut a.i0, &mut a.u0, &mut a.u1)) }
}
pub fn call_argument(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        sift_sql_pg_argument(a.p0.cast(), a.i0, &mut a.b0, &mut a.u0);
        Ok(())
    }
}
pub fn stats_reset() -> Result<(), SiftError> {
    unsafe {
        sift_sql_pg_reset();
        Ok(())
    }
}
pub fn stats_prepare(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_prepare(
                a.p0.cast(),
                a.b0,
                &mut a.b0,
                &mut a.p0,
                &mut a.p1,
                &mut a.i0,
                &mut a.i1,
                &mut a.u0,
            )
        })
    }
}
pub fn stats_read_counter(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        sift_sql_pg_stat(a.p0, a.i0, a.b0, &mut a.p1, &mut a.i1);
        Ok(())
    }
}
pub fn stream_sort_expression(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let parse = sift_pg_base::sys::pg_planner_parse(a.p0.cast());
        let tlist = sift_pg_base::sys::pg_query_target_list(parse);
        let sortop = sift_pg_base::sys::pg_sgc_sortop(a.p1.cast());
        let nulls = sift_pg_base::sys::pg_sgc_nulls_first(a.p1.cast());
        let mut desc = false;
        let (expr, eq) = c_try(|| {
            let e = sift_pg_base::pg::server::get_sortgroupclause_expr(a.p1.cast(), tlist.cast());
            let eq_op = crate::abi::pg_sys::get_equality_op_for_ordering_op(sortop, &raw mut desc);
            (e, eq_op)
        })?;
        a.p0 = expr.cast();
        a.u0 = u64::from(eq);
        a.b0 = desc;
        a.b1 = nulls;
        Ok(())
    }
}
pub fn stream_group_clauses(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        sift_sql_pg_groups(a.p0, &mut a.p0, &mut a.b0);
        Ok(())
    }
}
pub fn stream_paths_stageable(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            {
                use crate::host::{
                    sift_agg_group_methods, sift_agg_spec_unpack, sift_agg_stage_target,
                };
                let pl = u64_p::<c_void>(node_fields(18, a.p1.cast_const().cast())?[2]);
                let mut ok = true;
                for i in 0..list_len(pl.cast()) {
                    let path = list_nth_ptr(pl.cast(), i);
                    if fast_tag(opaque(path)) == 15 {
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
        }
    }
}
pub fn stream_relation_sources(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            {
                let mut ns: c_int = 0;
                a.p0 = c_try(|| {
                    crate::host::sift_agg_rel_sources_alloc(a.p0.cast(), a.p1.cast(), &raw mut ns)
                })?
                .cast();
                a.i0 = i64::from(ns);
            }
            Ok(())
        }
    }
}
pub fn stream_relation_owned(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_owned(a.p0, &mut a.b0)) }
}
pub fn stream_bin_fields(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_bin(
                a.p0, a.p1, &mut a.i0, &mut a.i1, &mut a.u0, &mut a.u1, &mut a.u2, &mut a.b0,
                &mut a.b1, &mut a.p2,
            )
        })
    }
}
pub fn stream_variable(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let is_var = fast_tag(opaque(a.p1)) == 1;
        a.b0 = is_var;
        a.i0 = if is_var {
            i64::from(c_try(|| {
                crate::host::sift_agg_input_add_var(a.p0.cast(), a.p1.cast())
            })?)
        } else {
            -1
        };
        Ok(())
    }
}
pub fn stream_aggregate_fields(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_aggregate(
                a.p0, a.p1, &mut a.p0, &mut a.p1, &mut a.b0, &mut a.b1, &mut a.u0, &mut a.i0,
                &mut a.i1,
            )
        })
    }
}
pub fn stream_source_targets(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_targets(
                a.p0,
                a.p1,
                a.p2,
                a.p3.cast(),
                a.u0,
                a.b0,
                &mut a.b0,
                &mut a.p0,
                &mut a.p1,
                &mut a.p2,
            )
        })
    }
}
pub fn stream_source_cost(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_cost(
                a.p0,
                a.p1,
                a.p2,
                a.p3,
                a.p4,
                (a.u0 as *mut u8).cast(),
                (a.u1 as *mut u8).cast(),
                a.u2 as *mut f64,
                (a.i0 as *mut u8).cast(),
                (a.i1 as *mut u8).cast(),
                (a.d0.to_bits() as *mut u8).cast(),
                &mut a.b0,
                &mut a.b1,
                &mut a.d0,
            )
        })
    }
}
pub fn stream_add_path(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_path(
                a.p0.cast(),
                a.p1,
                a.p2,
                a.d0,
                a.d1,
                f64::from_bits(a.u0),
                a.b1,
            )
        })
    }
}
pub fn stream_plan_path(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_plan(a.p0.cast(), a.p1, a.p2, &mut a.p0)) }
}
pub fn stream_state(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    a.p1 = u64_p(crate::abi::pg_leaves::fast_state(opaque(a.p0)));
    Ok(())
}
pub fn stream_private_list(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let plan = sift_pg_base::sys::pg_planstate_plan(a.p0.cast());
        let ctx = sift_pg_base::sys::pg_estate_query_cxt(a.p1.cast());
        let list = sift_pg_base::sys::pg_cscan_custom_private(plan.cast());
        a.p0 = ctx.cast();
        a.p1 = list.cast();
        Ok(())
    }
}
pub fn stream_begin_fifo(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_fifo(a.p0, a.p1, a.p2, a.p3)) }
}
pub fn stream_open_context(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let mut css_i = [0u64; 9];
        let _ = fast_scan(opaque(a.p0), opaque(css_i.as_mut_ptr()));
        let es = u64_p::<c_void>(css_i[2]);
        let qcx = u64_p::<sift_abi::HostMemCtx>(css_i[5]);
        let snap = u64_p::<c_void>(css_i[6]);
        let sr = c_try(|| crate::host::sift_agg_source_open(a.u1 as u32, a.b0, 1, a.p1.cast()))?;
        let cx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg run".as_ptr()))?;
        c_try(|| {
            crate::host::sift_agg_source_enter(sr, a.b0, snap.cast());
            crate::host::sift_agg_source_close(sr, a.b0, 0);
        })?;
        a.p2 = mcxt_switch(cx.cast()).cast();
        a.p0 = cx.cast();
        a.p1 = es;
        Ok(())
    }
}
pub fn stream_open_source(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_open(
                a.p0,
                a.p1.cast(),
                a.p2,
                a.p3,
                a.p4.cast(),
                (a.u1 as *mut u8).cast(),
                &mut a.p0,
                &mut a.p1,
            )
        })
    }
}
pub fn stream_target_entry(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let expr = sift_pg_base::sys::pg_tle_expr(a.p0.cast());
        a.b0 = !expr.is_null()
            && sift_pg_base::sys::pg_node_tag(expr.cast())
                == sift_pg_base::sys::pg_layout().t_aggref;
        a.p0 = expr.cast();
        Ok(())
    }
}
pub fn stream_begin_run(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            sift_sql_pg_init(
                a.p0,
                a.p1,
                a.p2,
                a.p3,
                a.p4,
                a.i0,
                a.i1,
                (a.u1 as *mut u8).cast(),
            )
        })
    }
}
pub fn stats_read_refused(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        sift_sql_pg_refused(a.p0, a.i0, &mut a.i1);
        Ok(())
    }
}
pub fn stream_fifo_next(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_get(a.p0, a.p1, &mut a.p0)) }
}
pub fn stream_advance(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        a.b0 = c_try(|| crate::abi::entry::sift_stream_step(a.p0.cast()))?;
        Ok(())
    }
}
pub fn stream_end_fifo(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| crate::host::sift_agg_fifo_close(a.p1)) }
}
pub fn stream_rescan_fifo(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_rescan(a.p0, a.p1)) }
}
pub fn stream_explain(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_explain(a.p0, a.p1.cast(), a.b0, a.u1)) }
}
pub fn stream_raise_date_bin(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_datebin_raise(a.u1 as u32)) }
}
pub fn stream_filter_batch(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        c_try(|| {
            crate::host::sift_agg_vexpr_filter(
                a.p0.cast(),
                a.p1.cast::<crate::abi::agg::CSiftAggVexpr>()
                    .add(a.i0 as usize),
                a.p2.cast(),
                a.p3.cast(),
            );
        })
    }
}
pub fn stream_enter_context(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    a.p0 = mcxt_switch(a.p0.cast()).cast();
    Ok(())
}
pub fn stream_put_row(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_put(a.p0, a.p1, a.p2, a.p3.cast(), a.p4, a.b0)) }
}
pub fn stream_wide_sum_datum(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let v = sift_abi::ffi::CSiftI128 { lo: a.u1, hi: a.i0 };
        let sc = a.i1 as i32;
        a.u0 = c_try(|| crate::host::sift_agg_numeric_from_i128(v, sc))? as u64;
        Ok(())
    }
}
pub fn stream_numeric_average_datum(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        let p0 = a.p0;
        a.u0 = c_try(|| crate::host::sift_numavg_datum(p0))?;
        Ok(())
    }
}
pub fn stream_average_datum(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_average(a.u1, a.i0, a.i1, a.u2, &mut a.u0)) }
}
pub fn stream_scaled_sum_datum(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        {
            let v = sift_abi::ffi::CSiftI128 {
                lo: a.i0 as u64,
                hi: if a.i0 < 0 { -1 } else { 0 },
            };
            let sc = a.i1 as i32;
            a.u0 = c_try(|| crate::host::sift_agg_numeric_from_i128(v, sc))? as u64;
            Ok(())
        }
    }
}
pub fn stream_key_datum(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        a.u0 = c_try(|| crate::leaf::int_key_datum(a.u1 as usize as *const u8, a.i0))?;
        Ok(())
    }
}
pub fn stats_read_limit(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe {
        sift_sql_pg_limit(a.p0, a.i0, a.b0, &mut a.p1, &mut a.i1);
        Ok(())
    }
}
pub fn stats_put_row(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| sift_sql_pg_row(a.p0.cast(), a.p1, a.i0)) }
}
pub fn materialize_rows(a: &mut SiftCoreBArgs) -> Result<(), SiftError> {
    unsafe { c_try(|| InitMaterializedSRF(a.p0.cast(), 0)) }
}
