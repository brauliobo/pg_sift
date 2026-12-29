pub(crate) mod scan;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
pub use sift_pg_f2_storage::host::ScanRelationFields;
pub(crate) mod expr;
unsafe extern "C" {
    pub(crate) fn sift_f2as_make_const(
        typ: u32,
        coll: u32,
        len: c_int,
        value: u64,
        byval: bool,
        err: *mut SiftErrBuf,
    ) -> *mut sift_abi::handles::Const;
    pub(crate) fn sift_f2as_set_param(pli: *mut sift_abi::handles::ParamListInfoData, value: u64);
    pub(crate) fn sift_f2as_pg_phase(which: c_int);
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_f2as_tuple_desc(r: *mut expr::F2AsTupleDesc);
    pub(crate) fn sift_f2as_tuple_entry(r: *mut expr::F2AsTupleEntry);
    pub(crate) fn sift_f2as_tuple_finalize(r: *mut expr::F2AsTupleFinalize);
    pub(crate) fn sift_f2as_slot_create(r: *mut expr::F2AsSlotCreate);
    pub(crate) fn sift_f2as_slot_drop(r: *mut expr::F2AsSlotDrop);
    pub(crate) fn sift_f2as_slot_action(r: *mut expr::F2AsSlotAction);
    pub(crate) fn sift_f2as_slot_copy(r: *mut expr::F2AsSlotCopy);
    pub(crate) fn sift_f2as_slot_attr(r: *mut expr::F2AsSlotAttr);
    pub(crate) fn sift_f2as_tuple_form(r: *mut expr::F2AsTupleForm);
    pub(crate) fn sift_f2as_tuple_free(r: *mut expr::F2AsTupleFree);
    pub(crate) fn sift_f2as_slot_info(r: *mut expr::F2AsSlotInfo);
    pub(crate) fn sift_f2as_attr_info(r: *mut expr::F2AsAttrInfo);
    pub(crate) fn sift_f2as_sort_begin(r: *mut expr::F2AsSortBegin);
    pub(crate) fn sift_f2as_sort_put(r: *mut expr::F2AsSortPut);
    pub(crate) fn sift_f2as_sort_get(r: *mut expr::F2AsSortGet);
    pub(crate) fn sift_f2as_sort_action(r: *mut expr::F2AsSortAction);
    pub(crate) fn sift_f2as_index_scan(r: *mut expr::F2AsIndexScan);
    pub(crate) fn sift_f2as_ioss_take(r: *mut expr::F2AsIossTake);
    pub(crate) fn sift_f2as_snapshot(r: *mut expr::F2AsSnapshot);
    pub(crate) fn sift_f2as_interrupts();
    pub(crate) fn sift_f2as_visibility(r: *mut expr::F2AsVisibility);
    pub(crate) fn sift_f2as_stat_add(r: *mut expr::F2AsStatAdd);
    pub(crate) fn sift_f2as_scan_stat(r: *mut expr::F2AsScanStat);
    pub(crate) fn sift_f2as_scan_gate();
    pub(crate) fn sift_f2as_costs(r: *mut expr::F2AsCosts);
    pub(crate) fn sift_f2as_index_cost(r: *mut expr::F2AsIndexCost);
    pub(crate) fn sift_f2as_scan_count(r: *mut expr::F2AsScanCount);
    pub(crate) fn sift_f2as_scan_collect(r: *mut expr::F2AsScanCollect);
    pub(crate) fn sift_f2as_emit_tid(r: *mut expr::F2AsEmitTid);
    pub(crate) fn sift_f2as_scan_append(r: *mut expr::F2AsScanAppend);
    pub(crate) fn sift_f2as_scan_plan(r: *mut expr::F2AsScanPlan);
    pub(crate) fn sift_f2as_scan_bound(r: *mut expr::F2AsScanBound);
    pub(crate) fn sift_f2as_select_entry(r: *mut expr::F2AsSelectEntry);
    pub(crate) fn sift_f2as_entry_time(r: *mut expr::F2AsEntryTime);
    pub(crate) fn sift_f2as_part_time(r: *mut expr::F2AsPartTime);
    pub(crate) fn sift_f2as_part_overlap(r: *mut expr::F2AsPartOverlap);
    pub(crate) fn sift_f2as_part_wanted(r: *mut expr::F2AsPartWanted);
    pub(crate) fn sift_f2as_slab_wanted(r: *mut expr::F2AsSlabWanted);
    pub(crate) fn sift_f2as_bounds_wanted(r: *mut expr::F2AsBoundsWanted);
    pub(crate) fn sift_f2as_key_set(r: *mut expr::F2AsKeySet);
    pub(crate) fn sift_f2as_key_union(r: *mut expr::F2AsKeyUnion);
    pub(crate) fn sift_f2as_time_window(r: *mut expr::F2AsTimeWindow);
    pub(crate) fn sift_f2as_key_plan(r: *mut expr::F2AsKeyPlan);
    pub(crate) fn sift_f2as_rel_key_spec(r: *mut expr::F2AsRelKeySpec);
    pub(crate) fn sift_f2as_row_bound(r: *mut expr::F2AsRowBound);
    pub(crate) fn sift_f2as_build_keys(r: *mut expr::F2AsBuildKeys);
    pub(crate) fn sift_f2as_order_matches(r: *mut expr::F2AsOrderMatches);
    pub(crate) fn sift_f2as_drain(r: *mut expr::F2AsDrain);
    pub(crate) fn sift_f2as_compile_preds(r: *mut expr::F2AsCompilePreds);
    pub(crate) fn sift_f2as_scan_slab(r: *mut expr::F2AsScanSlab);
    pub(crate) fn sift_f2as_scan_span(r: *mut expr::F2AsScanSpan);
    pub(crate) fn sift_f2as_open_slot(r: *mut expr::F2AsOpenSlot);
    pub(crate) fn sift_f2as_note_parts(r: *mut expr::F2AsNoteParts);
    pub(crate) fn sift_f2as_invalidate(r: *mut expr::F2AsInvalidate);
    pub(crate) fn sift_f2as_scan_preds(r: *mut expr::F2AsScanPreds);
    pub(crate) fn sift_f2as_values_datum(r: *mut expr::F2AsValuesDatum);
    pub(crate) fn sift_f2as_numeric_exception(r: *mut expr::F2AsNumericException);
    pub(crate) fn sift_f2as_key_numeric(r: *mut expr::F2AsKeyNumeric);
    pub(crate) fn sift_f2as_numeric_leaf(r: *mut expr::F2AsNumericLeaf);
    pub(crate) fn sift_f2as_numeric_bounds(r: *mut expr::F2AsNumericBounds);
    pub(crate) fn sift_f2as_bare_datum(r: *mut expr::F2AsBareDatum);
    pub(crate) fn sift_f2as_jsonb_datum(r: *mut expr::F2AsJsonbDatum);
    pub(crate) fn sift_f2as_text_datum(r: *mut expr::F2AsTextDatum);
    pub(crate) fn sift_f2as_detoast(r: *mut expr::F2AsDetoast);
    pub(crate) fn sift_f2as_copy_datum(r: *mut expr::F2AsCopyDatum);
    pub(crate) fn sift_f2as_fetch_attr(r: *mut expr::F2AsFetchAttr);
    pub(crate) fn sift_f2as_scalar_datum(r: *mut expr::F2AsScalarDatum);
    pub(crate) fn sift_f2as_array_info(r: *mut expr::F2AsArrayInfo);
    pub(crate) fn sift_f2as_array_make(r: *mut expr::F2AsArrayMake);
    pub(crate) fn sift_f2as_key_value(r: *mut expr::F2AsKeyValue);
    pub(crate) fn sift_f2as_numeric_datum(r: *mut expr::F2AsNumericDatum);
    pub(crate) fn sift_f2as_type_oid(r: *mut expr::F2AsTypeOid);
    pub(crate) fn sift_f2as_strategy(r: *mut expr::F2AsStrategy);
    pub(crate) fn sift_f2as_op_properties(r: *mut expr::F2AsOpProperties);
    pub(crate) fn sift_f2as_family_member(r: *mut expr::F2AsFamilyMember);
    pub(crate) fn sift_f2as_type_cache(r: *mut expr::F2AsTypeCache);
    pub(crate) fn sift_f2as_type_layout(r: *mut expr::F2AsTypeLayout);
    pub(crate) fn sift_f2as_private_strategy(r: *mut expr::F2AsPrivateStrategy);
    pub(crate) fn sift_f2as_comparable(r: *mut expr::F2AsComparable);
    pub(crate) fn sift_f2as_attr_type(r: *mut expr::F2AsAttrType);
    pub(crate) fn sift_f2as_attr_number(r: *mut expr::F2AsAttrNumber);
    pub(crate) fn sift_f2as_catalog_name(r: *mut expr::F2AsCatalogName);
    pub(crate) fn sift_f2as_col_type(r: *mut expr::F2AsColType);
    pub(crate) fn sift_f2as_node_info(r: *mut expr::F2AsNodeInfo);
    pub(crate) fn sift_f2as_rel_info(r: *mut expr::F2AsRelInfo);
    pub(crate) fn sift_f2as_index_info(r: *mut expr::F2AsIndexInfo);
    pub(crate) fn sift_f2as_planner_keys(r: *mut expr::F2AsPlannerKeys);
    pub(crate) fn sift_f2as_path_key(r: *mut expr::F2AsPathKey);
    pub(crate) fn sift_f2as_restriction(r: *mut expr::F2AsRestriction);
    pub(crate) fn sift_f2as_string_value(r: *mut expr::F2AsStringValue);
    pub(crate) fn sift_f2as_limits(r: *mut expr::F2AsLimits);
    pub(crate) fn sift_f2as_make_var(r: *mut expr::F2AsMakeVar);
    pub(crate) fn sift_f2as_null_test(r: *mut expr::F2AsNullTest);
    pub(crate) fn sift_f2as_relabel(r: *mut expr::F2AsRelabel);
    pub(crate) fn sift_f2as_op_clause(r: *mut expr::F2AsOpClause);
    pub(crate) fn sift_f2as_bool_not(r: *mut expr::F2AsBoolNot);
    pub(crate) fn sift_f2as_scalar_array(r: *mut expr::F2AsScalarArray);
    pub(crate) fn sift_f2as_implied(r: *mut expr::F2AsImplied);
    pub(crate) fn sift_f2as_immutable(r: *mut expr::F2AsImmutable);
    pub(crate) fn sift_f2as_estimate(r: *mut expr::F2AsEstimate);
    pub(crate) fn sift_f2as_varattnos(r: *mut expr::F2AsVarattnos);
    pub(crate) fn sift_f2as_mutate(r: *mut expr::F2AsMutate);
    pub(crate) fn sift_f2as_init_expr(r: *mut expr::F2AsInitExpr);
    pub(crate) fn sift_f2as_eval_expr(r: *mut expr::F2AsEvalExpr);
    pub(crate) fn sift_f2as_create_context(r: *mut expr::F2AsCreateContext);
    pub(crate) fn sift_f2as_reset_context(r: *mut expr::F2AsResetContext);
    pub(crate) fn sift_f2as_shape_test(r: *mut expr::F2AsShapeTest);
    pub(crate) fn sift_f2as_zone_empty(r: *mut expr::F2AsZoneEmpty);
    pub(crate) fn sift_f2as_card_view(r: *mut expr::F2AsCardView);
    pub(crate) fn sift_f2as_init_input(r: *mut expr::F2AsInitInput);
    pub(crate) fn sift_f2as_time_bound(r: *mut expr::F2AsTimeBound);
    pub(crate) fn sift_f2as_eval_const(r: *mut expr::F2AsEvalConst);
    pub(crate) fn sift_f2as_json_member(r: *mut expr::F2AsJsonMember);
    pub(crate) fn sift_f2as_member_col(r: *mut expr::F2AsMemberCol);
    pub(crate) fn sift_f2as_json_keys(r: *mut expr::F2AsJsonKeys);
    pub(crate) fn sift_f2as_col_preds(r: *mut expr::F2AsColPreds);
    pub(crate) fn sift_f2as_or_consts(r: *mut expr::F2AsOrConsts);
    pub(crate) fn sift_f2as_parse_scope(r: *mut expr::F2AsParseScope);
    pub(crate) fn sift_f2as_schema_create(r: *mut expr::F2AsSchemaCreate);
    pub(crate) fn sift_f2as_policy(r: *mut expr::F2AsPolicy);
    pub(crate) fn sift_f2as_kll(r: *mut expr::F2AsKll);
    pub(crate) fn sift_f2as_skip_decl(r: *mut expr::F2AsSkipDecl);
    pub(crate) fn sift_f2as_proj_columns(r: *mut expr::F2AsProjColumns);
    pub(crate) fn sift_f2as_part_spec(r: *mut expr::F2AsPartSpec);
    pub(crate) fn sift_f2as_row_dead(r: *mut expr::F2AsRowDead);
    pub(crate) fn sift_f2as_read_open(r: *mut expr::F2AsReadOpen);
    pub(crate) fn sift_f2as_cursor_open(r: *mut expr::F2AsCursorOpen);
    pub(crate) fn sift_f2as_cursor_next(r: *mut expr::F2AsCursorNext);
    pub(crate) fn sift_f2as_cursor_seek(r: *mut expr::F2AsCursorSeek);
    pub(crate) fn sift_f2as_cursor_close(r: *mut expr::F2AsCursorClose);
    pub(crate) fn sift_f2as_seek_prepare(r: *mut expr::F2AsSeekPrepare);
    pub(crate) fn sift_f2as_proj_choose(r: *mut expr::F2AsProjChoose);
    pub(crate) fn sift_f2as_served_gens(r: *mut expr::F2AsServedGens);
    pub(crate) fn sift_f2as_derived_spec(r: *mut expr::F2AsDerivedSpec);
    pub(crate) fn sift_f2as_derived_ready(r: *mut expr::F2AsDerivedReady);
    pub(crate) fn sift_f2as_note_unusable(r: *mut expr::F2AsNoteUnusable);
    pub(crate) fn sift_f2as_quarantine_guard(r: *mut expr::F2AsQuarantineGuard);
    pub(crate) fn sift_f2as_derived_base(r: *mut expr::F2AsDerivedBase);
    pub(crate) fn sift_f2as_horizon_guard(r: *mut expr::F2AsHorizonGuard);
    pub(crate) fn sift_f2as_refuse_candidate(r: *mut expr::F2AsRefuseCandidate);
    pub(crate) fn sift_f2as_quarantine_planned(r: *mut expr::F2AsQuarantinePlanned);
    pub(crate) fn sift_f2as_quarantined(r: *mut expr::F2AsQuarantined);
    pub(crate) fn sift_f2as_explain(r: *mut expr::F2AsExplain);
    pub(crate) fn sift_f2as_advice(r: *mut expr::F2AsAdvice);
    pub(crate) fn sift_f2as_prune(r: *mut expr::F2AsPrune);
    pub(crate) fn sift_f2as_answered(r: *mut expr::F2AsAnswered);
    pub(crate) fn sift_f2as_raise_error(r: *mut expr::F2AsRaiseError);
    pub(crate) fn sift_f2as_corrupt(r: *mut expr::F2AsCorrupt);
    pub(crate) fn sift_f2as_invariant(r: *mut expr::F2AsInvariant);
    pub(crate) fn sift_f2as_filter_action(r: *mut expr::F2AsFilterAction);
    pub(crate) fn sift_f2as_invoke(r: *mut expr::F2AsInvoke);
    pub(crate) fn sift_f2as_recheck(r: *mut expr::F2AsRecheck);
    pub(crate) fn sift_f2as_vet(r: *mut expr::F2AsVet);
    pub(crate) fn sift_f2as_consume(r: *mut expr::F2AsConsume);
    pub(crate) fn sift_f2as_sink(r: *mut expr::F2AsSink);
    pub(crate) fn sift_f2as_compare(r: *mut expr::F2AsCompare);
    pub(crate) fn sift_f2as_lookup(r: *mut expr::F2AsLookup);
    pub(crate) fn sift_f2as_unit(r: *mut expr::F2AsUnit);
    pub(crate) fn sift_f2as_row(r: *mut expr::F2AsRow);
}
#[inline]
pub(crate) fn cbs_main() -> [*mut c_void; 12] {
    let mut callbacks = [ptr::null_mut(); 12];
    let _ = unsafe {
        crate::leaf::pg_req::scan::sift_pg_f2scan_agg_preagg_try_granule(
            &raw mut callbacks[0],
            &raw mut callbacks[1],
            &raw mut callbacks[2],
            &raw mut callbacks[3],
            &raw mut callbacks[4],
            &raw mut callbacks[5],
            &raw mut callbacks[6],
            &raw mut callbacks[7],
            &raw mut callbacks[8],
            &raw mut callbacks[9],
            &raw mut callbacks[10],
            &raw mut callbacks[11],
            &mut SiftErrBuf::default(),
        )
    };
    callbacks
}
pub(crate) fn cbs_main2() -> [*mut c_void; 12] {
    let mut callbacks = [ptr::null_mut(); 12];
    let _ = unsafe {
        crate::leaf::pg_req::scan::sift_pg_f2scan_value(
            &raw mut callbacks[0],
            &raw mut callbacks[1],
            &raw mut callbacks[2],
            &mut SiftErrBuf::default(),
        )
    };
    callbacks
}
pub(crate) fn cbs_ext() -> expr::F2AsCosts {
    let mut r = expr::F2AsCosts {
        ..Default::default()
    };
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_f2as_costs(&mut r, &mut eb) };
    r
}
#[inline]
pub(crate) unsafe fn try_pg_err<T, F: FnOnce() -> T>(
    err: *mut SiftErrBuf,
    f: F,
) -> (SiftStatus, core::mem::MaybeUninit<T>) {
    struct F2TryState<T, F> {
        func: Option<F>,
        out: core::mem::MaybeUninit<T>,
    }
    unsafe extern "C" fn tramp<T, F: FnOnce() -> T>(arg: *mut c_void) {
        // SAFETY: `arg` addresses the live stack `F2TryState<T, F>` during `sift_host_try_thunk`.
        let st = unsafe { &mut *arg.cast::<F2TryState<T, F>>() };
        if let Some(func) = st.func.take() {
            st.out.write(func());
        }
    }
    let mut st = F2TryState {
        func: Some(f),
        out: core::mem::MaybeUninit::uninit(),
    };
    // SAFETY: `tramp` invokes `st.func` at most once inside `PG_TRY` and writes `st.out`.
    let status = unsafe {
        sift_pg_base::pg::externs::sift_host_try_thunk(tramp::<T, F>, (&raw mut st).cast(), err)
    };
    (status, st.out)
}
#[inline]
pub(crate) unsafe fn try_pg_or<T, F: FnOnce() -> T>(err: *mut SiftErrBuf, default: T, f: F) -> T {
    let (st, out) = unsafe { try_pg_err(err, f) };
    if st == SiftStatus::Ok {
        // SAFETY: `try_pg_err` initialized `out` on `SiftStatus::Ok`.
        unsafe { out.assume_init() }
    } else {
        default
    }
}
#[inline]
pub(crate) unsafe fn try_pg_in_mcxt<T, F: FnOnce() -> T>(
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
    f: F,
) -> (SiftStatus, core::mem::MaybeUninit<T>) {
    let old = if cx.is_null() {
        ptr::null_mut()
    } else {
        // SAFETY: Caller guarantees `cx` is a live `MemoryContext`.
        unsafe { sift_pg_base::pg::mcxt_switch(cx) }
    };
    // SAFETY: Caller upholds `PG_TRY` non-Drop contract for `f`.
    let res = unsafe { try_pg_err(err, f) };
    if !cx.is_null() {
        // SAFETY: Restores prior `CurrentMemoryContext` even if `f` raised `ereport(ERROR)`.
        unsafe { sift_pg_base::pg::mcxt_switch(old) };
    }
    res
}
pub(crate) unsafe fn f2_palloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let sz = bytes.max(1);
    let (st, out) = unsafe {
        try_pg_err(err, || {
            let target = if cx.is_null() {
                sift_pg_base::pg::mcxt_current()
            } else {
                cx
            };
            if zero {
                sift_pg_base::pg::server::MemoryContextAllocZero(target, sz)
            } else {
                sift_pg_base::pg::server::MemoryContextAlloc(target, sz)
            }
        })
    };
    if st == SiftStatus::Ok {
        // SAFETY: `try_pg_err` initialized `out` on `SiftStatus::Ok`.
        unsafe { out.assume_init() }.cast()
    } else {
        ptr::null_mut()
    }
}
pub(crate) unsafe fn f2_palloc_aligned(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    flags: u32,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let sz = bytes.max(1);
    let (st, out) = unsafe {
        try_pg_err(err, || {
            let target = if cx.is_null() {
                sift_pg_base::pg::mcxt_current()
            } else {
                cx
            };
            sift_pg_base::pg::server::MemoryContextAllocAligned(target, sz, align, flags as c_int)
        })
    };
    if st == SiftStatus::Ok {
        // SAFETY: `try_pg_err` initialized `out` on `SiftStatus::Ok`.
        unsafe { out.assume_init() }.cast()
    } else {
        ptr::null_mut()
    }
}
pub(crate) unsafe fn f2_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    // SAFETY: Caller guarantees `cx` is a live `MemoryContext`.
    unsafe { sift_pg_base::pg::mcxt_switch(cx) }
}
pub(crate) fn f2_cur_mcxt() -> *mut HostMemCtx {
    // SAFETY: Called on a PostgreSQL backend thread.
    unsafe { sift_pg_base::pg::mcxt_current() }
}
pub(crate) unsafe fn f2_mcxt_create(
    kind: i32,
    parent: *mut HostMemCtx,
    name: &'static core::ffi::CStr,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    let mut context = ptr::null_mut();
    let _ = unsafe {
        match kind {
            0 => crate::leaf::pg_req::scan::sift_pg_f2scan_mem_allocset_create(
                parent.cast(),
                name.as_ptr().cast_mut().cast(),
                &mut context,
                err,
            ),
            1 => crate::leaf::pg_req::scan::sift_pg_f2scan_mem_allocset_exact_create(
                parent.cast(),
                name.as_ptr().cast_mut().cast(),
                &mut context,
                err,
            ),
            _ => {
                let cx = if parent.is_null() {
                    sift_pg_base::pg::mcxt_current()
                } else {
                    parent
                };
                sift_pg_base::pg::externs::sift_host_pg_mcxt_create_small(
                    cx,
                    name.as_ptr(),
                    &mut context,
                    err,
                )
            }
        }
    };
    context.cast()
}
#[inline]
pub(crate) unsafe fn f2_rel_open(
    kind: i32,
    oid: u32,
    lock: i32,
    err: *mut SiftErrBuf,
) -> *mut HostRel {
    let (st, out) = unsafe {
        try_pg_err(err, || match kind {
            0 => sift_pg_base::pg::server::relation_open(oid, lock as c_int),
            1 => sift_pg_base::pg::server::index_open(oid, lock as c_int),
            _ => sift_pg_base::pg::server::table_open(oid, lock as c_int),
        })
    };
    if st == SiftStatus::Ok {
        // SAFETY: `try_pg_err` initialized `out` on `SiftStatus::Ok`.
        unsafe { out.assume_init() }
    } else {
        ptr::null_mut()
    }
}
#[inline]
pub(crate) unsafe fn f2_rel_close(
    kind: i32,
    rel: *mut HostRel,
    lock: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        try_pg_err(err, || match kind {
            0 => sift_pg_base::pg::externs::relation_close(rel, lock as c_int),
            1 => sift_pg_base::pg::externs::index_close(rel, lock as c_int),
            _ => sift_pg_base::pg::externs::table_close(rel, lock as c_int),
        })
        .0
    }
}
#[inline]
pub unsafe fn f2_rel_fields(
    rel: *mut HostRel,
    with_blks: bool,
    err: *mut SiftErrBuf,
) -> (SiftStatus, ScanRelationFields) {
    let mut fields = ScanRelationFields::default();
    let st = unsafe {
        crate::leaf::pg_req::scan::sift_pg_f2scan_relation_get_descr(
            rel.cast(),
            &mut fields.descriptor,
            (&raw mut fields.predicate).cast(),
            &mut fields.name,
            &mut fields.options,
            (&raw mut fields.keys).cast(),
            with_blks,
            &mut fields.oid,
            &mut fields.heap_oid,
            &mut fields.pages,
            &mut fields.visible_pages,
            &mut fields.blocks,
            &mut fields.kind,
            err,
        )
    };
    (st, fields)
}
#[inline]
pub(crate) unsafe fn f2_attr_info(
    td: *mut sift_abi::PgTupleDesc,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> (SiftStatus, expr::F2AsAttrInfo) {
    let mut r = expr::F2AsAttrInfo {
        ..Default::default()
    };
    r.index = idx;
    r.descriptor = td.cast();
    let st = unsafe { sift_f2as_attr_info(&mut r, err) };
    (st, r)
}
#[inline]
pub(crate) unsafe fn f2_slot_op(
    slot: *mut sift_abi::HostSlot,
    sub: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = expr::F2AsSlotAction {
        ..Default::default()
    };
    r.action = sub;
    r.slot = slot.cast();
    unsafe { sift_f2as_slot_action(&mut r, err) }
}
#[inline]
pub(crate) unsafe fn f2_type_oid(sub: i32, u0: u32, p0: *mut c_void, err: *mut SiftErrBuf) -> u32 {
    let mut r = expr::F2AsTypeOid {
        ..Default::default()
    };
    r.kind = sub;
    r.oid = u0;
    r.node = p0.cast();
    let _ = unsafe { sift_f2as_type_oid(&mut r, err) };
    r.result
}
#[inline]
pub(crate) unsafe fn f2_op_strat(opno: u32, opf: u32, err: *mut SiftErrBuf) -> c_int {
    let mut r = expr::F2AsStrategy {
        ..Default::default()
    };
    r.operator = opno;
    r.family = opf;
    let _ = unsafe { sift_f2as_strategy(&mut r, err) };
    r.strategy
}
#[inline]
pub(crate) unsafe fn f2_cat_name(
    sub: i32,
    u0: u32,
    i2: c_int,
    p0: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut r = expr::F2AsCatalogName {
        ..Default::default()
    };
    r.kind = sub;
    r.oid = u0;
    r.number = i2;
    r.input = p0.cast();
    let _ = unsafe { sift_f2as_catalog_name(&mut r, err) };
    r.result.cast()
}
#[inline]
pub(crate) unsafe fn f2_open_relation_with<T>(
    oid: u32,
    open: unsafe extern "C" fn(*mut sift_abi::HostRel, *mut *mut T, *mut SiftErrBuf) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> Option<(*mut c_void, *mut c_void)> {
    let rel = unsafe { f2_rel_open(0, oid, 1, err) };
    if rel.is_null() {
        return None;
    }
    let mut result = ptr::null_mut();
    let st = unsafe { open(rel.cast(), &mut result, err) };
    if st != SiftStatus::Ok {
        return None;
    }
    Some((rel.cast(), result.cast()))
}
#[inline]
pub(crate) unsafe fn f2_err_msg(
    code: i32,
    msg: &std::ffi::CStr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut er = expr::F2AsRaiseError {
        code: code,
        message: (msg.as_ptr().cast_mut()).cast(),
        ..Default::default()
    };
    unsafe { sift_f2as_raise_error(&mut er, err) }
}
pub(crate) unsafe fn f2_pstrdup(
    cx: *mut sift_abi::HostMemCtx,
    s: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let (st, out) = unsafe {
        try_pg_err(err, || {
            let target = if cx.is_null() {
                sift_pg_base::pg::mcxt_current()
            } else {
                cx
            };
            sift_pg_base::pg::externs::MemoryContextStrdup(target, s.cast())
        })
    };
    if st == SiftStatus::Ok {
        // SAFETY: `try_pg_err` initialized `out` on `SiftStatus::Ok`.
        unsafe { out.assume_init() }.cast()
    } else {
        ptr::null_mut()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_cb_dispatch(
    id: u32,
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
    d: *mut c_void,
    u: u64,
) {
    unsafe {
        match id {
            0 => crate::proj::host::f2as_excl_rest_sink_rs(a.cast(), b.cast()),
            1 => crate::preagg::ord::f2as_hybrid_sink_rs(a, b.cast()),
            2 => crate::proj::host::f2as_excl_store_unit_rs(
                a,
                b,
                c,
                d,
                core::ptr::with_exposed_provenance(u as usize),
            ),
            3 => crate::preagg::ord::f2as_ord_release_rs(a),
            4 => crate::preagg::ord::f2as_pin_slot_release_rs(a),
            5 => crate::preagg::ord::f2as_table_par_done_rs(a),
            6 => crate::preagg::ord::f2as_sort_put_key_rs(a, u),
            7 => crate::proj::qual_store::f2as_proj_pick_cb_rs(a),
            8 => crate::proj::qual_store::f2as_proj_src_cb_rs(a),
            _ => {}
        }
    }
}
pub(crate) unsafe fn staged_deletions(
    rel: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) -> Option<(i32, *mut c_void)> {
    let mut rows = ptr::null_mut();
    let mut count = 0;
    let status = unsafe {
        crate::leaf::pg_req::scan::sift_pg_f2scan_stage_dead(rel, &mut rows, snap, &mut count, err)
    };
    (status == SiftStatus::Ok).then_some((count, rows.cast()))
}
