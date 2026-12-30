use super::*;
request!(
    State {
        outside_probe: bool,
        state: Ptr,
        plan: Ptr,
        estate: Ptr,
        slot: Ptr,
        context: Ptr,
        children: Ptr,
        arg6: Ptr
    } | a,
    _err | sift_ca_state(
        &raw mut a.outside_probe,
        (&raw mut a.state).cast(),
        (&raw mut a.plan).cast(),
        (&raw mut a.estate).cast(),
        (&raw mut a.slot).cast(),
        (&raw mut a.context).cast(),
        (&raw mut a.children).cast(),
        (&raw mut a.arg6).cast()
    )
);
pub fn init_scan(
    st: Ptr,
    estate: Ptr,
    eflags: i32,
    v0: u64,
    v1: u64,
    v2: u64,
) -> Result<Ptr, SiftError> {
    let (mut spec, mut tmp) = (core::ptr::null_mut(), core::ptr::null_mut());
    unsafe {
        sift_pg_base::host_result!(sift_ca_init(
            st.cast(),
            estate.cast(),
            &raw mut spec,
            &raw mut tmp,
            eflags,
            v0,
            v1,
            v2
        ))?;
    }
    Ok(spec.cast())
}
pub fn open_source(is_tbl: bool, st: Ptr, idx: i32, oid: u32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_source(is_tbl, st.cast(), idx, oid)) }
}
request!(
    Child {
        flag0: bool,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32
    } | a,
    err | sift_ca_child(
        a.flag0,
        a.arg1.cast(),
        a.arg2.cast(),
        (&raw mut a.arg3).cast(),
        a.index0,
        err
    )
);
request!(
    Runtime {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32
    } | a,
    err | sift_ca_runtime(
        a.flag0,
        a.flag1,
        &raw mut a.flag2,
        a.flag3,
        a.arg0.cast(),
        a.arg1.cast(),
        a.index0,
        err
    )
);
pub fn scan_rows(st: Ptr, estate: Ptr, star: Ptr, idx: i32) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_scan_rows(
            st.cast(),
            estate.cast(),
            star.cast(),
            idx
        ))
    }
}
request!(
    ScanArms {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32
    } | a,
    err | sift_ca_scan_arms(
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        a.index0,
        err
    )
);
pub fn fetch_source(close: bool, st: Ptr, idx: i32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_fetch(close, st.cast(), idx)) }
}
pub fn close_source(st: Ptr, idx: i32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_close(st.cast(), idx)) }
}
request!(
    Unnest {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        arg4: Ptr,
        index0: i32
    } | a,
    err | sift_ca_unnest(
        a.arg0.cast(),
        a.arg1.cast(),
        a.arg2.cast(),
        a.arg3.cast(),
        a.arg4.cast(),
        a.index0,
        err
    )
);
pub fn exact_paths(st: Ptr, paths: Ptr, idx: i32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_exact(&raw mut ok, st.cast(), paths.cast(), idx))?
    };
    Ok(ok)
}
pub fn enter_source(fallback: bool, st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_enter(fallback, st.cast(), estate.cast())) }
}
pub fn route_scan(reset: bool, st: Ptr, estate: Ptr, flags: i32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_route(reset, st.cast(), estate.cast(), flags)) }
}
request!(
    Star {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_star(a.flag0, a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), err)
);
request!(
    Batch {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_batch(a.flag0, a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    Allowed {
        valid: bool,
        state: Ptr,
        mask: u32
    } | a,
    err | sift_ca_allowed(&raw mut a.valid, a.state.cast(), &raw mut a.mask, err)
);
request!(
    Describe {
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_describe(a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    Retain {
        valid: bool,
        flag1: bool,
        state: Ptr,
        estate: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_retain(
        &raw mut a.valid,
        a.flag1,
        a.state.cast(),
        a.estate.cast(),
        a.arg2.cast(),
        err
    )
);
request!(
    Lead {
        state: Ptr,
        estate: Ptr,
        lead: Ptr
    } | a,
    err | sift_ca_lead(
        a.state.cast(),
        a.estate.cast(),
        (&raw mut a.lead).cast(),
        err
    )
);
request!(
    Bounds {
        offset: i64,
        state: Ptr,
        count: u32
    } | a,
    err | sift_ca_bounds(&raw mut a.offset, a.state.cast(), &raw mut a.count, err)
);
pub fn rows_op(f0: bool, f1: bool, st: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_rows(f0, f1, st.cast())) }
}
request!(
    RowBatch {
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_row_batch(a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    StarOpen {
        arg0: Ptr,
        index1: i32,
        oid1: u32
    } | a,
    err | sift_ca_star_open(a.arg0.cast(), &raw mut a.index1, a.oid1, err)
);
request!(
    BindStar {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_bind_star(a.flag0, a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    Finish {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_finish(a.flag0, a.arg0.cast(), a.arg1.cast(), err)
);
pub fn topk_op(f0: bool, st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_topk(f0, st.cast(), estate.cast())) }
}
request!(
    Estimate {
        state: Ptr,
        context: Ptr,
        bytes: u64
    } | a,
    err | sift_ca_estimate(a.state.cast(), a.context.cast(), &raw mut a.bytes, err)
);
pub fn next_row_op(f1: bool, f2: bool, state: Ptr, slot: Ptr) -> Result<bool, SiftError> {
    let mut found = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_next(
            &raw mut found,
            f1,
            f2,
            state.cast(),
            slot.cast()
        ))?;
    }
    Ok(found)
}
pub fn order_op(f1: bool, f2: bool, state: Ptr, slot: Ptr) -> Result<bool, SiftError> {
    let mut found = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_order(
            &raw mut found,
            f1,
            f2,
            state.cast(),
            slot.cast()
        ))?;
    }
    Ok(found)
}
request!(
    Fallback {
        state: Ptr,
        slot: Ptr,
        arg3: Ptr
    } | a,
    err | sift_ca_fallback(
        a.state.cast(),
        (&raw mut a.slot).cast(),
        (&raw mut a.arg3).cast(),
        err
    )
);
request!(
    RescanNode {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    err | sift_ca_rescan_node(
        a.flag0,
        a.flag1,
        a.flag2,
        a.arg0.cast(),
        a.arg1.cast(),
        (&raw mut a.arg2).cast(),
        err
    )
);
pub fn end_scan(f0: bool, f1: bool, st: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_end(f0, f1, st.cast())) }
}
request!(
    FuseParams {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_fuse_params(&raw mut a.flag0, a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    ExplainInfo {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32,
        index1: i32
    } | a,
    _err | sift_ca_explain_info(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        &raw mut a.index0,
        &raw mut a.index1
    )
);
pub fn explain_only(
    f0: bool,
    st: Ptr,
    estate: Ptr,
    eflags: i32,
    v0: u64,
    v1: u64,
    oid1: u32,
) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_explain_only(f0, st.cast(), estate.cast(), eflags, v0, v1, oid1)
    })
}
pub fn clear_state(st: Ptr) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_clear(st.cast()) })
}
request!(
    Execution {
        ran: bool,
        deferred: bool,
        detached: bool,
        parallel_aware: bool,
        owned: bool,
        state: Ptr,
        spec: Ptr,
        fallback: Ptr,
        parallel: Ptr,
        budget: Ptr,
        star: Ptr,
        sweep: Ptr,
        pg_fallback: Ptr,
        sources: i32,
        flags: i32,
        path_avgs: i32
    } | a,
    _err | sift_ca_execution(
        &raw mut a.ran,
        &raw mut a.deferred,
        &raw mut a.detached,
        &raw mut a.parallel_aware,
        &raw mut a.owned,
        (&raw mut a.state).cast(),
        (&raw mut a.spec).cast(),
        (&raw mut a.fallback).cast(),
        (&raw mut a.parallel).cast(),
        (&raw mut a.budget).cast(),
        (&raw mut a.star).cast(),
        (&raw mut a.sweep).cast(),
        (&raw mut a.pg_fallback).cast(),
        &raw mut a.sources,
        &raw mut a.flags,
        &raw mut a.path_avgs
    )
);
request!(
    Outputs {
        state: Ptr,
        parallel: Ptr,
        topk: Ptr,
        rows: Ptr,
        order: Ptr,
        batch: Ptr,
        group: Ptr,
        index0: i32,
        sources: i32
    } | a,
    _err | sift_ca_outputs(
        (&raw mut a.state).cast(),
        (&raw mut a.parallel).cast(),
        (&raw mut a.topk).cast(),
        (&raw mut a.rows).cast(),
        (&raw mut a.order).cast(),
        (&raw mut a.batch).cast(),
        (&raw mut a.group).cast(),
        &raw mut a.index0,
        &raw mut a.sources
    )
);
request!(
    Release {
        state: Ptr,
        group: Ptr,
        run: Ptr
    } | a,
    _err | sift_ca_release(
        a.state.cast(),
        (&raw mut a.group).cast(),
        (&raw mut a.run).cast()
    )
);
request!(
    Keys {
        state: Ptr,
        spec: Ptr,
        context: Ptr,
        query_context: Ptr,
        index0: i32,
        sources: i32
    } | a,
    _err | sift_ca_keys(
        (&raw mut a.state).cast(),
        (&raw mut a.spec).cast(),
        (&raw mut a.context).cast(),
        (&raw mut a.query_context).cast(),
        &raw mut a.index0,
        &raw mut a.sources
    )
);
request!(
    SourceInfo {
        state: Ptr,
        spec: Ptr,
        index0: i32,
        index: i32,
        count: i32
    } | a,
    _err | sift_ca_source_info(
        (&raw mut a.state).cast(),
        (&raw mut a.spec).cast(),
        &raw mut a.index0,
        &raw mut a.index,
        &raw mut a.count,
        a.index
    )
);
pub fn set_keys_ctx(st: Ptr, cx: Ptr) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_set_keys(st.cast(), cx.cast()) })
}
pub fn alloc_sources(st: Ptr, n: i32) -> Result<Ptr, SiftError> {
    let mut spec = core::ptr::null_mut();
    unsafe { sift_pg_base::host_result!(sift_ca_sources(st.cast(), &raw mut spec, n))? };
    Ok(spec.cast())
}
pub fn mark_entered(st: Ptr) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_entered(st.cast()) })
}
request!(
    ScanRoute {
        flag0: bool,
        flag1: bool,
        arg0: Ptr
    } | a,
    _err | sift_ca_scan_route(a.flag0, &raw mut a.flag1, a.arg0.cast())
);
pub fn set_avgs(st: Ptr, avgs: i32) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_avgs(st.cast(), avgs) })
}
pub fn mark_ran(st: Ptr, rcx: Ptr, gcx: Ptr) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_ran(st.cast(), rcx.cast(), gcx.cast()) })
}
pub fn keep_ctx(st: Ptr, estate: Ptr, idx: i32) -> Result<bool, SiftError> {
    let mut keep = false;
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_keep_ctx(&raw mut keep, st.cast(), estate.cast(), idx)
    })?;
    Ok(keep)
}
request!(
    Skipped {
        fetch: bool,
        state: Ptr,
        group: Ptr,
        spec: Ptr,
        context: Ptr,
        skipped: u64
    } | a,
    _err | sift_ca_skipped(
        &raw mut a.fetch,
        (&raw mut a.state).cast(),
        (&raw mut a.group).cast(),
        (&raw mut a.spec).cast(),
        (&raw mut a.context).cast(),
        &raw mut a.skipped
    )
);
pub fn set_totals(st: Ptr, totals: *mut usize, tnull: *mut bool) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_totals(st.cast(), totals.cast(), tnull) })
}
request!(
    Values {
        state: Ptr,
        slot: Ptr,
        values: Ptr,
        nulls: Ptr,
        group: Ptr,
        totals: Ptr,
        totals_null: Ptr
    } | a,
    _err | sift_ca_values(
        (&raw mut a.state).cast(),
        &raw mut a.slot,
        (&raw mut a.values).cast(),
        (&raw mut a.nulls).cast(),
        (&raw mut a.group).cast(),
        (&raw mut a.totals).cast(),
        (&raw mut a.totals_null).cast(),
        a.slot.cast()
    )
);
pub fn mark_deferred(st: Ptr) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_deferred(st.cast()) })
}
request!(
    Done {
        ran: bool,
        state: Ptr,
        stats: Ptr
    } | a,
    _err | sift_ca_done(
        &raw mut a.ran,
        (&raw mut a.state).cast(),
        (&raw mut a.stats).cast()
    )
);
request!(
    Weighted {
        flag0: bool,
        number0: i64,
        arg0: Ptr,
        value0: u64,
        oid1: u32
    } | a,
    err | sift_ca_weighted(
        [a.value0, 0, 0, 0, 0, 0].as_ptr(),
        [a.flag0, false, false, false, false, false].as_ptr(),
        a.number0,
        a.arg0.cast(),
        a.oid1,
        err
    )
);
