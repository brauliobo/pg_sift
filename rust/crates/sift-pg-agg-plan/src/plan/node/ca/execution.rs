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
request!(
    Init {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        arg3: Ptr,
        index0: i32,
        value0: u64,
        value1: u64,
        value2: u64
    } | a,
    err | sift_ca_init(
        a.arg0.cast(),
        a.arg1.cast(),
        (&raw mut a.arg2).cast(),
        (&raw mut a.arg3).cast(),
        a.index0,
        a.value0,
        a.value1,
        a.value2,
        err
    )
);
request!(
    Source {
        flag0: bool,
        arg0: Ptr,
        index0: i32,
        oid1: u32
    } | a,
    err | sift_ca_source(a.flag0, a.arg0.cast(), a.index0, a.oid1, err)
);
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
request!(
    ScanRows {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        index0: i32
    } | a,
    err | sift_ca_scan_rows(a.arg0.cast(), a.arg1.cast(), a.arg2.cast(), a.index0, err)
);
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
request!(
    Fetch {
        flag0: bool,
        arg0: Ptr,
        index0: i32
    } | a,
    err | sift_ca_fetch(a.flag0, a.arg0.cast(), a.index0, err)
);
request!(
    Close {
        arg0: Ptr,
        index0: i32
    } | a,
    err | sift_ca_close(a.arg0.cast(), a.index0, err)
);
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
request!(
    Exact {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32
    } | a,
    err | sift_ca_exact(
        &raw mut a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.index0,
        err
    )
);
request!(
    Enter {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_enter(a.flag0, a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    Route {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        index1: i32
    } | a,
    err | sift_ca_route(a.flag0, a.arg0.cast(), a.arg1.cast(), a.index1, err)
);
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
request!(
    Rows {
        flag0: bool,
        flag1: bool,
        arg0: Ptr
    } | a,
    err | sift_ca_rows(a.flag0, a.flag1, a.arg0.cast(), err)
);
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
request!(
    Topk {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr
    } | a,
    err | sift_ca_topk(a.flag0, a.arg0.cast(), a.arg1.cast(), err)
);
request!(
    Estimate {
        state: Ptr,
        context: Ptr,
        bytes: u64
    } | a,
    err | sift_ca_estimate(a.state.cast(), a.context.cast(), &raw mut a.bytes, err)
);
request!(
    Next {
        found: bool,
        flag1: bool,
        flag2: bool,
        state: Ptr,
        slot: Ptr
    } | a,
    err | sift_ca_next(
        &raw mut a.found,
        a.flag1,
        a.flag2,
        a.state.cast(),
        a.slot.cast(),
        err
    )
);
request!(
    Order {
        found: bool,
        flag1: bool,
        flag2: bool,
        state: Ptr,
        slot: Ptr
    } | a,
    err | sift_ca_order(
        &raw mut a.found,
        a.flag1,
        a.flag2,
        a.state.cast(),
        a.slot.cast(),
        err
    )
);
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
request!(
    End {
        flag0: bool,
        flag1: bool,
        arg0: Ptr
    } | a,
    err | sift_ca_end(a.flag0, a.flag1, a.arg0.cast(), err)
);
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
request!(
    ExplainOnly {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        index1: i32,
        value0: u64,
        value1: u64,
        oid1: u32
    } | a,
    _err | sift_ca_explain_only(
        a.flag0,
        a.arg0.cast(),
        a.arg1.cast(),
        a.index1,
        a.value0,
        a.value1,
        a.oid1
    )
);
request!(Clear { arg0: Ptr } | a, _err | sift_ca_clear(a.arg0.cast()));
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
request!(
    SetKeys {
        arg0: Ptr,
        arg1: Ptr
    } | a,
    _err | sift_ca_set_keys(a.arg0.cast(), a.arg1.cast())
);
request!(
    Sources {
        arg0: Ptr,
        arg1: Ptr,
        index1: i32
    } | a,
    err | sift_ca_sources(a.arg0.cast(), (&raw mut a.arg1).cast(), a.index1, err)
);
request!(
    Entered { arg0: Ptr } | a,
    _err | sift_ca_entered(a.arg0.cast())
);
request!(
    ScanRoute {
        flag0: bool,
        flag1: bool,
        arg0: Ptr
    } | a,
    _err | sift_ca_scan_route(a.flag0, &raw mut a.flag1, a.arg0.cast())
);
request!(
    Avgs {
        arg0: Ptr,
        index1: i32
    } | a,
    _err | sift_ca_avgs(a.arg0.cast(), a.index1)
);
request!(
    Ran {
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr
    } | a,
    _err | sift_ca_ran(a.arg0.cast(), a.arg1.cast(), a.arg2.cast())
);
request!(
    KeepCtx {
        flag0: bool,
        arg0: Ptr,
        arg1: Ptr,
        index1: i32
    } | a,
    _err | sift_ca_keep_ctx(&raw mut a.flag0, a.arg0.cast(), a.arg1.cast(), a.index1)
);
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
request!(
    Totals {
        arg0: Ptr,
        arg1: *mut usize,
        arg2: *mut bool
    } | a,
    _err | sift_ca_totals(a.arg0.cast(), a.arg1.cast(), a.arg2)
);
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
request!(
    Deferred { arg0: Ptr } | a,
    _err | sift_ca_deferred(a.arg0.cast())
);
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
