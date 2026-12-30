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
pub fn init_child(flag0: bool, estate: Ptr, plan: Ptr, eflags: i32) -> Result<Ptr, SiftError> {
    let mut ps = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_child(
            flag0,
            estate.cast(),
            plan.cast(),
            (&raw mut ps).cast(),
            eflags
        ))?;
    }
    Ok(ps)
}
pub fn runtime(
    f0: bool,
    f1: bool,
    f3: bool,
    st: Ptr,
    estate: Ptr,
    idx: i32,
) -> Result<bool, SiftError> {
    let mut f2 = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_runtime(
            f0,
            f1,
            &raw mut f2,
            f3,
            st.cast(),
            estate.cast(),
            idx
        ))?;
    }
    Ok(f2)
}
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
pub fn scan_arms(st: Ptr, estate: Ptr, cohort: Ptr, arms: Ptr, idx: i32) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_scan_arms(
            st.cast(),
            estate.cast(),
            cohort.cast(),
            arms.cast(),
            idx
        ))
    }
}
pub fn fetch_source(close: bool, st: Ptr, idx: i32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_fetch(close, st.cast(), idx)) }
}
pub fn close_source(st: Ptr, idx: i32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_close(st.cast(), idx)) }
}
pub fn unnest_arms(
    st: Ptr,
    estate: Ptr,
    cohort: Ptr,
    arms: Ptr,
    alone: Ptr,
    idx: i32,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_unnest(
            st.cast(),
            estate.cast(),
            cohort.cast(),
            arms.cast(),
            alone.cast(),
            idx
        ))
    }
}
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
pub fn star_init(empty_first: bool, st: Ptr, estate: Ptr, children: Ptr) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_star(
            empty_first,
            st.cast(),
            estate.cast(),
            children.cast()
        ))
    }
}
pub fn batch_init(par: bool, st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_batch(par, st.cast(), estate.cast())) }
}
pub fn allowed(state: Ptr) -> Result<(bool, u32), SiftError> {
    let (mut valid, mut mask) = (false, 0u32);
    unsafe {
        sift_pg_base::host_result!(sift_ca_allowed(&raw mut valid, state.cast(), &raw mut mask))?
    };
    Ok((valid, mask))
}
pub fn describe_scan(st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_describe(st.cast(), estate.cast())) }
}
pub fn retain(flag1: bool, state: Ptr, estate: Ptr, keep: Ptr) -> Result<bool, SiftError> {
    let mut valid = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_retain(
            &raw mut valid,
            flag1,
            state.cast(),
            estate.cast(),
            keep.cast()
        ))?;
    }
    Ok(valid)
}
pub fn fuse_lead(state: Ptr, estate: Ptr) -> Result<Ptr, SiftError> {
    let mut lead = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_lead(
            state.cast(),
            estate.cast(),
            (&raw mut lead).cast()
        ))?;
    }
    Ok(lead)
}
pub fn bounds(state: Ptr) -> Result<(i64, u32), SiftError> {
    let (mut offset, mut count) = (0i64, 0u32);
    unsafe {
        sift_pg_base::host_result!(sift_ca_bounds(
            &raw mut offset,
            state.cast(),
            &raw mut count
        ))?;
    }
    Ok((offset, count))
}
pub fn rows_op(f0: bool, f1: bool, st: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_rows(f0, f1, st.cast())) }
}
pub fn row_batch(st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_row_batch(st.cast(), estate.cast())) }
}
pub fn star_open(st: Ptr, pass: u32) -> Result<i32, SiftError> {
    let mut idx = 0i32;
    unsafe { sift_pg_base::host_result!(sift_ca_star_open(st.cast(), &raw mut idx, pass))? };
    Ok(idx)
}
pub fn bind_star(one_pass: bool, st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_bind_star(one_pass, st.cast(), estate.cast())) }
}
pub fn finish_scan(flag0: bool, st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_finish(flag0, st.cast(), estate.cast())) }
}
pub fn topk_op(f0: bool, st: Ptr, estate: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_topk(f0, st.cast(), estate.cast())) }
}
pub fn estimate(state: Ptr, context: Ptr) -> Result<u64, SiftError> {
    let mut bytes = 0u64;
    unsafe {
        sift_pg_base::host_result!(sift_ca_estimate(
            state.cast(),
            context.cast(),
            &raw mut bytes
        ))?;
    }
    Ok(bytes)
}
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
pub fn fallback_slot(state: Ptr) -> Result<Ptr, SiftError> {
    let (mut slot, mut a3) = (NULL, NULL);
    unsafe {
        sift_pg_base::host_result!(sift_ca_fallback(
            state.cast(),
            (&raw mut slot).cast(),
            (&raw mut a3).cast()
        ))?;
    }
    Ok(slot)
}
pub fn rescan_node(
    f0: bool,
    f1: bool,
    f2: bool,
    a0: Ptr,
    a1: Ptr,
    mut a2: Ptr,
) -> Result<Ptr, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_rescan_node(
            f0,
            f1,
            f2,
            a0.cast(),
            a1.cast(),
            (&raw mut a2).cast()
        ))?;
    }
    Ok(a2)
}
pub fn end_scan(f0: bool, f1: bool, st: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_end(f0, f1, st.cast())) }
}
pub fn fuse_params(st: Ptr, estate: Ptr) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_fuse_params(&raw mut ok, st.cast(), estate.cast()))?
    };
    Ok(ok)
}
pub fn explain_info(
    mut idx0: i32,
    mut st: Ptr,
) -> Result<(bool, bool, bool, bool, Ptr, i32), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut a1, mut idx1) =
        (false, false, false, false, NULL, 0i32);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_explain_info(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            (&raw mut st).cast(),
            (&raw mut a1).cast(),
            &raw mut idx0,
            &raw mut idx1,
        )
    })?;
    Ok((f0, f1, f2, f3, a1, idx1))
}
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
pub fn release_contexts(state: Ptr) -> Result<(Ptr, Ptr), SiftError> {
    let (mut group, mut run) = (NULL, NULL);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_release(state.cast(), (&raw mut group).cast(), (&raw mut run).cast())
    })?;
    Ok((group, run))
}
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
pub fn source_info(mut state: Ptr, mut idx: i32) -> Result<(Ptr, i32), SiftError> {
    let (mut spec, mut i0, mut count) = (NULL, 4i32, 0i32);
    let in_idx = idx;
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_source_info(
            (&raw mut state).cast(),
            (&raw mut spec).cast(),
            &raw mut i0,
            &raw mut idx,
            &raw mut count,
            in_idx,
        )
    })?;
    Ok((spec, count))
}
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
pub fn scan_route(enabled: bool, st: Ptr) -> Result<bool, SiftError> {
    let mut deferred = false;
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_scan_route(enabled, &raw mut deferred, st.cast())
    })?;
    Ok(deferred)
}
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
pub fn run_done(mut state: Ptr) -> Result<(bool, Ptr), SiftError> {
    let (mut ran, mut stats) = (false, NULL);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_done(
            &raw mut ran,
            (&raw mut state).cast(),
            (&raw mut stats).cast(),
        )
    })?;
    Ok((ran, stats))
}
pub fn weighted(isnull: bool, count: i64, ga: Ptr, val: u64, sid: u32) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_weighted(
            [val, 0, 0, 0, 0, 0].as_ptr(),
            [isnull, false, false, false, false, false].as_ptr(),
            count,
            ga.cast(),
            sid
        ))
    }
}
